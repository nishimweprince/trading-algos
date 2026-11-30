"""Guaranteed profit of a set of legs: the worst case over every final score.

  G = min_s  sum_i q_i * pay_i(s)  -  sum_i q_i * cost_i

States are final scores (home, away). Payoffs per share:
- Polymarket leg: cost a + r_pm * a * (1 - a); pays 1 when it wins.
- SX leg: cost a; pays 1 - r_sx * (1 - a) when it wins (fee on profit only);
  a void (refund) state pays a back.
A leg that cannot be expressed as a function of the final score is not a Leg.

Sports with overtime (basketball, hockey) have no tied final states. Soccer
scores are 90-minute scores. NFL keeps ties; SX "12" lines void on a tie.
"""

from __future__ import annotations

from dataclasses import dataclass

import numpy as np

from .units import PM_SPORTS_TAKER_RATE, pm_taker_fee


@dataclass(frozen=True)
class Contract:
    """kind: ml | win | draw | spread | total. side: 'home' | 'away' (team contracts)."""

    kind: str
    side: str | None = None
    line: float | None = None
    over: bool | None = None
    neg: bool = False  # "Not Team" / "Not Tie"
    void_on_tie: bool = False  # SX 12 markets on sports that can tie

    def payoff(self, h: np.ndarray, a: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
        """(win, void) boolean vectors over states."""
        me, them = (h, a) if self.side == "home" else (a, h)
        void = np.zeros(h.shape, bool)
        if self.kind == "ml":
            win = me > them
            if self.void_on_tie:
                void = me == them
        elif self.kind == "win":
            win = me > them
        elif self.kind == "draw":
            win = h == a
        elif self.kind == "spread":
            win = me + self.line > them
        elif self.kind == "total":
            win = (h + a > self.line) if self.over else (h + a < self.line)
        else:
            raise ValueError(self.kind)
        if self.neg:
            win = ~win & ~void
        return win, void


FEE_PM = "pm"  # taker fee r * p * (1 - p) per share (Polymarket, Polymarket US, Kalshi)
FEE_PROFIT = "profit"  # rate on the profit of a winning leg (SX, Matchbook, Smarkets)
REFUND = "refund"  # cancelled game: the stake comes back


@dataclass(frozen=True)
class Leg:
    venue: str  # "sx" | "pm" | "kalshi" | "pmus" | "matchbook" | "smarkets"
    contract: Contract
    price: float
    qty: float = 1.0
    fee_rate: float = 0.0  # profit-fee rate, or PM-style taker rate (0 on "pm" -> sports default)
    fee_kind: str | None = None  # FEE_PM | FEE_PROFIT; None -> "pm" for venue "pm", else profit
    # Payout per share if the game is cancelled: REFUND (price back), a number (e.g. 0.5 for
    # a 50-50 resolution), or None when the venue rule is unknown (counted as 0: conservative).
    cancel_pay: float | str | None = REFUND

    @property
    def kind(self) -> str:
        return self.fee_kind or (FEE_PM if self.venue == "pm" else FEE_PROFIT)

    def cost(self) -> float:
        if self.kind == FEE_PM:
            return self.price + pm_taker_fee(self.price, self.fee_rate or PM_SPORTS_TAKER_RATE)
        return self.price

    def win_pay(self) -> float:
        return 1.0 - self.fee_rate * (1.0 - self.price) if self.kind == FEE_PROFIT else 1.0

    def cancel_value(self) -> float:
        if self.cancel_pay == REFUND:
            return self.price
        return float(self.cancel_pay) if self.cancel_pay is not None else 0.0


def states(sport: str) -> tuple[np.ndarray, np.ndarray]:
    """Final-score grid (home, away) for a sport class."""
    if sport == "soccer":
        r = np.arange(0, 11)
        ties = True
    elif sport == "basketball":
        r = np.arange(40, 201)
        ties = False
    elif sport == "hockey":
        r = np.arange(0, 13)
        ties = False
    elif sport == "football":
        r = np.arange(0, 81)
        ties = True
    else:
        raise ValueError(sport)
    h, a = np.meshgrid(r, r, indexing="ij")
    h, a = h.ravel(), a.ravel()
    if not ties:
        keep = h != a
        h, a = h[keep], a[keep]
    return h, a


CANCELLED = (-1, -1)  # the worst "score" when the cancelled-game state is the minimum


def guaranteed_profit(
    legs: list[Leg], sport: str, include_cancel: bool = False
) -> tuple[float, tuple[int, int]]:
    """(G in $, worst final score) for the legs as sized.

    include_cancel adds the cancelled-game state, where each leg pays its venue's rule.
    """
    h, a = states(sport)
    cost = sum(leg.qty * leg.cost() for leg in legs)
    pnl = np.full(h.shape, -cost, float)
    for leg in legs:
        win, void = leg.contract.payoff(h, a)
        pnl += leg.qty * (win * leg.win_pay() + void * leg.price)
    i = int(np.argmin(pnl))
    g, worst = float(pnl[i]), (int(h[i]), int(a[i]))
    if include_cancel:
        gc = sum(leg.qty * leg.cancel_value() for leg in legs) - cost
        if gc < g:
            return gc, CANCELLED
    return g, worst
