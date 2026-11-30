"""Execution behind one interface: SimExecutor now, LiveExecutor later.

Spec: "two modes, one code path".

Fill model (spec, "Fill simulation"):
1. arrival = send time + compute + measured RTT + the venue's taker delay
   (SX: league delay in-play, 0 pregame; Polymarket: secondsDelay, 0 on NBA, 1 s soccer).
2. walk the recorded book at arrival, level by level, at or better than the limit;
3. fill only alpha of each displayed level (competition haircut);
4. fill-and-kill: the rest is cancelled;
5. fees per units.py.
Episode (spec, "Execution" + "Leg-break handling"): slowest/least-certain leg first;
if a later leg fills short, retry once at the worst price that keeps G >= 0, else
unwind the excess of the earlier legs and book the loss as a leg break.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Protocol

Levels = list[tuple[float, float]]  # (price, size in shares), best first


class BookSource(Protocol):
    def asks(self, key: str, ts: float) -> Levels: ...  # buy this outcome

    def exit_bids(self, key: str, ts: float) -> Levels: ...  # what selling it back pays


@dataclass(frozen=True)
class Venue:
    name: str
    rtt_s: float
    taker_delay_s: float  # for this market and phase


@dataclass
class Fill:
    key: str
    qty: float
    avg_price: float
    t_send: float
    t_fill: float

    @property
    def cost(self) -> float:
        return self.qty * self.avg_price


def walk(levels: Levels, limit: float, qty: float, alpha: float) -> tuple[float, float]:
    """(filled qty, avg price) taking up to qty at prices <= limit, alpha of each level."""
    got, spent = 0.0, 0.0
    for px, sz in levels:
        if px > limit + 1e-12 or got >= qty:
            break
        take = min(qty - got, sz * alpha)
        got += take
        spent += take * px
    return got, (spent / got if got else 0.0)


class Executor(Protocol):
    def take(self, key: str, venue: Venue, limit: float, qty: float, t_send: float) -> Fill: ...


@dataclass
class SimExecutor:
    book: BookSource
    alpha: float = 0.5
    compute_s: float = 0.002
    extra_latency_s: float = 0.0  # sweep: 0, +250 ms, +1 s

    def take(self, key: str, venue: Venue, limit: float, qty: float, t_send: float) -> Fill:
        t_arr = t_send + self.compute_s + venue.rtt_s + venue.taker_delay_s + self.extra_latency_s
        got, avg = walk(self.book.asks(key, t_arr), limit, qty, self.alpha)
        return Fill(key, got, avg, t_send, t_arr)

    def unwind(self, key: str, venue: Venue, qty: float, t_send: float) -> Fill:
        t_arr = t_send + self.compute_s + venue.rtt_s + venue.taker_delay_s + self.extra_latency_s
        got, avg = walk([(-p, s) for p, s in self.book.exit_bids(key, t_arr)], 0.0, qty, self.alpha)
        return Fill(key, got, -avg if got else 0.0, t_send, t_arr)


@dataclass
class EpisodeLeg:
    key: str
    venue: Venue
    limit: float  # detection price
    retry_limit: float  # worst price that still keeps G >= 0


@dataclass
class EpisodeResult:
    fills: list[Fill] = field(default_factory=list)
    matched_qty: float = 0.0
    leg_break: bool = False
    unwind_pnl: float = 0.0


def run_episode(ex: SimExecutor, legs: list[EpisodeLeg], qty: float, t0: float) -> EpisodeResult:
    """Send legs in order (caller orders slowest/thinnest first); retry once; unwind the excess."""
    res = EpisodeResult()
    t = t0
    target = qty
    for leg in legs:
        f = ex.take(leg.key, leg.venue, leg.limit, target, t)
        res.fills.append(f)
        filled = f.qty
        if filled < target - 1e-9:
            r = ex.take(leg.key, leg.venue, leg.retry_limit, target - filled, f.t_fill)
            res.fills.append(r)
            filled += r.qty
            t = r.t_fill
        else:
            t = f.t_fill
        if filled < target - 1e-9:
            res.leg_break = True
            target = filled  # earlier legs hold excess above this
        if target <= 0:
            break
    res.matched_qty = target
    if res.leg_break:
        held: dict[str, float] = {}
        cost: dict[str, float] = {}
        for f in res.fills:
            held[f.key] = held.get(f.key, 0.0) + f.qty
            cost[f.key] = cost.get(f.key, 0.0) + f.cost
        for leg in legs:
            excess = held.get(leg.key, 0.0) - target
            if excess > 1e-9:
                avg = cost[leg.key] / held[leg.key]
                u = ex.unwind(leg.key, leg.venue, excess, t)
                # Excess the unwind could not sell is marked at 0 (conservative; it is naked).
                res.unwind_pnl += u.qty * (u.avg_price - avg) - (excess - u.qty) * avg
    return res
