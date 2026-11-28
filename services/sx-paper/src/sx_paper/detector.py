"""Guaranteed-at-entry detector over one game's outcomes, on one venue or several.

Every relation in the spec's library is a set of bought outcomes whose payoffs
cover every final score: complement (X vs not-X, same or cross venue), ladders
(Over L1 + Under L2), spread-implies-win, middles under $1, and partitions. So
the detector does not special-case relations: it scores every pair (and soccer
1X2 triples) with the worst-case G over final scores plus a cancelled-game
state, and keeps those above the threshold.

Pairs are scored as one matrix operation per outcome (row i + rows i+1..n), so a
basketball game with ~60 outcomes costs ~1.8k vector adds over ~25k states.
"""

from __future__ import annotations

from dataclasses import dataclass
from itertools import combinations

import numpy as np

from .guarantee import CANCELLED, REFUND, Contract, Leg, states


COMPRESSED = {"basketball", "football"}  # big grids worth compressing per scan


_FULL: dict[str, tuple[np.ndarray, np.ndarray]] = {}


def compressed_states(outcomes: list["Outcome"], sport: str) -> tuple[np.ndarray, np.ndarray]:
    """The full score grid reduced to one state per distinct payoff signature.

    Every contract here pays according to margin vs its spread lines (and 0 for winner and
    tie rules) and total vs its total lines, so two scores with the same comparisons against
    all of the game's lines pay identically on every leg. Keeping one score per signature
    gives exactly the same worst case over a few hundred states instead of ~25k.
    """
    if sport not in _FULL:
        _FULL[sport] = states(sport)
    h, a = _FULL[sport]
    mth, tth = {0.0}, set()
    for o in outcomes:
        c = o.contract
        if c.kind == "spread" and c.line is not None:
            mth.update((c.line, -c.line))
        elif c.kind == "total" and c.line is not None:
            tth.add(c.line)
    m, t = h - a, h + a
    cols = [m > x for x in sorted(mth)] + [m == 0] + [t > x for x in sorted(tth)]
    sig = np.packbits(np.stack(cols, axis=1), axis=1)
    _, idx = np.unique(sig, axis=0, return_index=True)
    return h[idx], a[idx]


@dataclass(frozen=True)
class Outcome:
    key: str  # venue-scoped id, e.g. "pm:<token>", "kalshi:<ticker>:yes", "matchbook:<runner>"
    venue: str
    contract: Contract
    ask: float
    ask_size: float  # shares at the ask
    fee_rate: float = 0.0
    taker_delay_s: float = 0.0
    fee_kind: str | None = None
    cancel_pay: float | str | None = REFUND
    tradable: bool = True  # False for reference venues we cannot trade (Kalshi, Polymarket US)

    def leg(self, qty: float = 1.0) -> Leg:
        return Leg(
            self.venue, self.contract, self.ask, qty, self.fee_rate, self.fee_kind, self.cancel_pay
        )


@dataclass(frozen=True)
class Candidate:
    legs: tuple[Outcome, ...]
    g_per_share: float  # worst case including the cancelled-game state
    qty: float  # shares per leg at top-of-book depth
    worst: tuple[int, int]  # (-1, -1) when the cancelled game is the worst state
    g_play: float = 0.0  # worst case over played games only

    @property
    def cost(self) -> float:
        return sum(o.leg().cost() for o in self.legs)

    @property
    def capital(self) -> float:
        return self.qty * self.cost

    @property
    def tradable(self) -> bool:
        return all(o.tradable for o in self.legs)

    @property
    def venues(self) -> tuple[str, ...]:
        return tuple(sorted({o.venue for o in self.legs}))


class Detector:
    def __init__(
        self,
        sport: str,
        min_g_on_capital: float = 0.005,
        max_legs: int = 3,
        include_cancel: bool = True,
        cross_only: bool = False,
        compress: bool = True,
    ) -> None:
        self.sport = sport
        self.h, self.a = states(sport)
        self.min_g = min_g_on_capital
        self.max_legs = max_legs
        self.include_cancel = include_cancel
        self.cross_only = cross_only  # only sets spanning two or more venues
        # Basketball/football: score cells between the game's own lines (exact, far smaller).
        self.compress = compress and sport in COMPRESSED
        self._vec: dict[tuple, np.ndarray] = {}

    def _net(
        self, o: Outcome, h: np.ndarray | None = None, a: np.ndarray | None = None
    ) -> np.ndarray:
        """Per-share P&L over all final states, plus the cancelled state as the last element."""
        if h is not None:  # a per-scan compressed grid: no cache
            leg = o.leg()
            win, void = o.contract.payoff(h, a)
            played = win * leg.win_pay() + void * leg.price - leg.cost()
            return np.append(played, leg.cancel_value() - leg.cost())
        k = (o.contract, o.venue, o.ask, o.fee_rate, o.fee_kind, o.cancel_pay)
        v = self._vec.get(k)
        if v is None:
            leg = o.leg()
            win, void = o.contract.payoff(self.h, self.a)
            played = win * leg.win_pay() + void * leg.price - leg.cost()
            v = np.append(played, leg.cancel_value() - leg.cost())
            if len(self._vec) > 50_000:
                self._vec.clear()
            self._vec[k] = v
        return v

    def _worst(self, i: int) -> tuple[int, int]:
        return CANCELLED if i >= len(self.h) else (int(self.h[i]), int(self.a[i]))

    def scan(self, outcomes: list[Outcome]) -> list[Candidate]:
        outs = [o for o in outcomes if 0.0 < o.ask < 1.0 and o.ask_size > 0]
        if len(outs) < 2:
            return []
        if self.compress:
            ch, ca = compressed_states(outs, self.sport)
            self.h, self.a = ch, ca  # _worst reads the grid of this scan
            M = np.vstack([self._net(o, ch, ca) for o in outs])
        else:
            M = np.vstack([self._net(o) for o in outs])
        costs = np.array([o.leg().cost() for o in outs])
        venue = np.array([o.venue for o in outs])
        cut = None if self.include_cancel else -1
        found = []
        for i in range(len(outs) - 1):
            # Some state pays at most $1 unless both legs always pay, so G > 0 needs cost < $1:
            # this drops most pairs before the state-grid check.
            keep = costs[i] + costs[i + 1 :] < 1.0
            if self.cross_only:
                keep &= venue[i + 1 :] != venue[i]
            js = np.nonzero(keep)[0]
            if not len(js):
                continue
            S = M[i] + M[i + 1 + js]
            g = S[:, :cut].min(axis=1)
            for jj in np.nonzero((g > 0) & (g / (costs[i] + costs[i + 1 + js]) >= self.min_g))[0]:
                j = int(js[jj])
                row = S[jj]
                w = int(np.argmin(row[:cut]))
                pair = (outs[i], outs[i + 1 + j])
                found.append(
                    Candidate(
                        pair,
                        float(g[jj]),
                        min(o.ask_size for o in pair),
                        self._worst(w),
                        float(row[:-1].min()),
                    )
                )
        if self.max_legs >= 3 and self.sport == "soccer":
            tri = [k for k, o in enumerate(outs) if o.contract.kind in ("win", "draw")]
            for a, b, c in combinations(tri, 3):
                if costs[a] + costs[b] + costs[c] >= 1.0:
                    continue
                if self.cross_only and venue[a] == venue[b] == venue[c]:
                    continue
                row = M[a] + M[b] + M[c]
                g = float(row[:cut].min())
                if g > 0 and g / (costs[a] + costs[b] + costs[c]) >= self.min_g:
                    legs = (outs[a], outs[b], outs[c])
                    w = int(np.argmin(row[:cut]))
                    found.append(
                        Candidate(
                            legs,
                            g,
                            min(o.ask_size for o in legs),
                            self._worst(w),
                            float(row[:-1].min()),
                        )
                    )
        return sorted(found, key=lambda c: -c.g_per_share * c.qty)

    @staticmethod
    def leg_order(c: Candidate) -> list[Outcome]:
        """Slowest venue first (SX in-play delay), then thinnest: the uncertain leg goes first."""
        return sorted(c.legs, key=lambda o: (-o.taker_delay_s, o.ask_size))
