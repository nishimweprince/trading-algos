"""Shared types for venue adapters."""

from __future__ import annotations

import time
from dataclasses import dataclass, field

from ..guarantee import FEE_PM, FEE_PROFIT, REFUND, Contract

SPORTS = ("basketball", "football", "hockey", "soccer")


@dataclass(frozen=True)
class VenueMarket:
    """One buyable outcome on one venue.

    `contract.side` is relative to the venue's own team order: "home" = team1, "away" = team2.
    The catalog re-orients it to the canonical game.
    """

    venue: str
    sport: str
    team1: str
    team2: str
    start: float  # unix seconds (Kalshi: occurrence time, see START_TOL_S)
    contract: Contract
    key: str  # unique per venue: what quotes are keyed by
    ref: str  # what the adapter polls (ticker, slug, market id, token)
    label: str
    fee_kind: str = FEE_PROFIT
    fee_rate: float = 0.0
    cancel_pay: float | str | None = REFUND
    tradable: bool = True
    delay_s: float = 0.0


@dataclass
class Quote:
    ask: float | None
    ask_size: float | None  # shares
    bid: float | None = None
    bid_size: float | None = None
    ts: float = field(default_factory=time.time)


@dataclass
class Health:
    enabled: bool = True
    note: str = ""
    markets: int = 0
    requests: int = 0
    errors: int = 0
    last_ok: float = 0.0
    last_error: str = ""
    started: float = field(default_factory=time.time)

    def per_month(self) -> float:
        up = max(60.0, time.time() - self.started)
        return self.requests / up * 30 * 86400


def half_line(x: float | None) -> bool:
    return x is not None and abs((abs(x) % 1.0) - 0.5) < 1e-9


__all__ = [
    "FEE_PM",
    "FEE_PROFIT",
    "REFUND",
    "SPORTS",
    "Health",
    "Quote",
    "VenueMarket",
    "half_line",
]
