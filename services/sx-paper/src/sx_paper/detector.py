"""Guaranteed-at-entry detector over one game's tradable outcomes.

Every relation in the spec's library is a set of bought outcomes whose payoffs
cover every final score: complement (X vs not-X, same or cross venue), ladders
(Over L1 + Under L2), spread-implies-win, middles under $1, and partitions. So
the detector does not special-case relations: it scores every pair (and soccer
1X2 triples) with the worst-case G over final scores, using cached payoff
vectors, and keeps those above the threshold.
"""

from __future__ import annotations

from dataclasses import dataclass
from itertools import combinations

import numpy as np

from .guarantee import Contract, Leg, states


@dataclass(frozen=True)
class Outcome:
    key: str  # venue-scoped id: "sx:<marketHash>:<1|2>" or "pm:<token>"
    venue: str  # "sx" | "pm"
    contract: Contract
    ask: float
    ask_size: float  # shares at the ask
    fee_rate: float = 0.0
    taker_delay_s: float = 0.0


@dataclass(frozen=True)
class Candidate:
    legs: tuple[Outcome, ...]
    g_per_share: float
    qty: float  # shares per leg at top-of-book depth
    worst: tuple[int, int]

    @property
    def capital(self) -> float:
        return self.qty * sum(
            Leg(o.venue, o.contract, o.ask, 1, o.fee_rate).cost() for o in self.legs
        )


class Detector:
    def __init__(self, sport: str, min_g_on_capital: float = 0.005, max_legs: int = 3) -> None:
        self.sport = sport
        self.h, self.a = states(sport)
        self.min_g = min_g_on_capital
        self.max_legs = max_legs
        self._vec: dict[tuple, np.ndarray] = {}

    def _net(self, o: Outcome) -> np.ndarray:
        """Per-share P&L vector of one bought outcome over all final states."""
        k = (o.contract, o.venue, o.ask, o.fee_rate)
        v = self._vec.get(k)
        if v is None:
            leg = Leg(o.venue, o.contract, o.ask, 1.0, o.fee_rate)
            win, void = o.contract.payoff(self.h, self.a)
            v = win * leg.win_pay() + void * leg.price - leg.cost()
            if len(self._vec) > 50_000:
                self._vec.clear()
            self._vec[k] = v
        return v

    def scan(self, outcomes: list[Outcome]) -> list[Candidate]:
        outs = [o for o in outcomes if 0.0 < o.ask < 1.0 and o.ask_size > 0]
        found = []
        sizes = [2] + ([3] if self.max_legs >= 3 and self.sport == "soccer" else [])
        for n in sizes:
            for combo in combinations(outs, n):
                if n == 3 and not all(o.contract.kind in ("win", "draw") for o in combo):
                    continue
                pnl = sum(self._net(o) for o in combo)
                i = int(np.argmin(pnl))
                g = float(pnl[i])
                cost = sum(Leg(o.venue, o.contract, o.ask, 1, o.fee_rate).cost() for o in combo)
                if g > 0 and g / cost >= self.min_g:
                    found.append(
                        Candidate(
                            combo,
                            g,
                            min(o.ask_size for o in combo),
                            (int(self.h[i]), int(self.a[i])),
                        )
                    )
        return sorted(found, key=lambda c: -c.g_per_share * c.qty)

    @staticmethod
    def leg_order(c: Candidate) -> list[Outcome]:
        """Slowest venue first (SX in-play delay), then thinnest: the uncertain leg goes first."""
        return sorted(c.legs, key=lambda o: (-o.taker_delay_s, o.ask_size))
