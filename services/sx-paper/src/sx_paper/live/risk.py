"""Hard caps for the live account (owner, 2026-11-30: $100 account, $10 per order).

Worst case is assumed throughout: every resting order counts as if fully filled.

  total       open capital (resting SX stakes + unsettled SX stakes + Polymarket hedge cost)
  per_event   the same, within one SX event
  per_order   an SX order's totalBetSize (our maker stake = our maximum SX loss on it)
  unhedged    B shares not yet hedged, valued at what the SX leg loses if X wins
  c_liability C's resting + unsettled SX stakes (C is never hedged)
  day_loss    realized + marked P&L since 00:00 UTC; at or below -day_loss -> KILL
"""

from __future__ import annotations

from dataclasses import dataclass, field


@dataclass
class Caps:
    total: float = 100.0
    per_order: float = 10.0
    per_event: float = 25.0
    unhedged: float = 10.0
    c_liability: float = 40.0
    day_loss: float = 20.0


@dataclass
class Exposure:
    total: float = 0.0
    per_event: dict[str, float] = field(default_factory=dict)
    unhedged: float = 0.0
    c_liability: float = 0.0
    day_pnl: float = 0.0


def exposure(orders, positions, day_pnl: float) -> Exposure:
    """orders: objects with .event .strat .remaining (USDC); positions: .event .strat .stake
    .hedge_cost .settled .unhedged_risk()."""
    e = Exposure(day_pnl=day_pnl)
    for o in orders:
        e.total += o.remaining
        e.per_event[o.event] = e.per_event.get(o.event, 0.0) + o.remaining
        if o.strat == "C":
            e.c_liability += o.remaining
    for p in positions:
        if p.settled or p.failed:
            continue
        cap = p.stake + p.hedge_cost
        e.total += cap
        e.per_event[p.event] = e.per_event.get(p.event, 0.0) + cap
        if p.strat == "C":
            e.c_liability += p.stake
        else:
            e.unhedged += p.unhedged_risk()
    return e


def allow(caps: Caps, e: Exposure, strat: str, event: str, stake: float) -> str | None:
    """None if a new order of `stake` fits every cap, else the name of the cap it breaks."""
    if stake > caps.per_order + 1e-9:
        return "per_order"
    if e.day_pnl <= -caps.day_loss:
        return "day_loss"
    if e.total + stake > caps.total + 1e-9:
        return "total"
    if e.per_event.get(event, 0.0) + stake > caps.per_event + 1e-9:
        return "per_event"
    if strat == "B" and e.unhedged >= caps.unhedged - 1e-9:
        return "unhedged"
    if strat == "C" and e.c_liability + stake > caps.c_liability + 1e-9:
        return "c_liability"
    return None


def fit_stake(caps: Caps, e: Exposure, strat: str, event: str, want: float) -> float:
    """The largest stake <= want that fits every cap (0 if none)."""
    room = min(
        want,
        caps.per_order,
        caps.total - e.total,
        caps.per_event - e.per_event.get(event, 0.0),
    )
    if strat == "C":
        room = min(room, caps.c_liability - e.c_liability)
    if e.day_pnl <= -caps.day_loss or (strat == "B" and e.unhedged >= caps.unhedged - 1e-9):
        return 0.0
    return max(0.0, room)
