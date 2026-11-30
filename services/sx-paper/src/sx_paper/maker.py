"""Maker-hedge strategy: rest on SX, hedge every fill instantly on Polymarket.

NOT guaranteed at entry: the hedge price is only known after the fill. It is a
separate, pre-registered study (PLAN.md, "M-maker"), never mixed into the
guaranteed-at-entry scanner's P&L.

Why it can work on SX: in-play taker orders wait the league delay (NBA 4 s, EPL
6 s, default 8 s) and then match against the book as it stands. A maker who
watches Polymarket and cancels inside that window is not picked off by a taker
who saw the move first. Pregame there is no delay and no such protection.

Frames. We quote outcome X to SX takers at price q (the taker pays q for X). On
SX that is a maker order betting on not-X with percentageOdds = 1 - q.
"""

from __future__ import annotations

import math
from dataclasses import dataclass

from .units import ODDS_SCALE, PM_SPORTS_TAKER_RATE, pm_taker_fee

SX_STEP = 0.00125  # oddsLadderStepSize 125 -> 0.125% (GET /metadata/obv3)


def min_quote(
    pm_ask_x: float, theta: float, sx_maker_fee: float, pm_rate: float = PM_SPORTS_TAKER_RATE
) -> float:
    """Lowest q (taker's price for X) at which a fill hedged at pm_ask_x locks >= theta.

    Edge(q) = q - ask - pm_fee(ask) - r_sx * q  >=  theta
    =>  q >= (ask + pm_fee(ask) + theta) / (1 - r_sx)
    """
    return (pm_ask_x + pm_taker_fee(pm_ask_x, pm_rate) + theta) / (1.0 - sx_maker_fee)


def to_ladder_up(q: float, step: float = SX_STEP) -> float:
    """Round a taker-frame price UP to the SX ladder (a higher q only raises our edge)."""
    return round(math.ceil(q / step - 1e-9) * step, 10)


def sx_maker_percentage_odds(q: float) -> str:
    """percentageOdds for the maker order that offers X to takers at q (maker bets not-X)."""
    # Round to 1e-8 first: the ladder is 0.125% steps, and float * 1e20 is not exact.
    return str(round((1.0 - q) * 10**8) * (ODDS_SCALE // 10**8))


@dataclass
class Quote:
    q: float  # taker-frame price we offer X at
    size_usdc: float  # taker stake we accept
    placed_ts: float


@dataclass(frozen=True)
class MakerParams:
    theta: float = 0.005  # min locked edge per share
    sx_maker_fee: float = 0.0
    react_s: float = 0.25  # PM change -> SX cancel/replace landed
    max_stake_usdc: float = 100.0  # per quote; spec episode cap
    depth_frac: float = 0.5  # quote at most this share of PM ask depth (in shares)
    min_pm_depth_shares: float = 20.0


def quote_for(
    pm_ask_x: float | None,
    pm_ask_size: float | None,
    best_sx_q: float | None,
    p: MakerParams,
    now: float,
) -> Quote | None:
    """The quote we would rest for outcome X, or None.

    best_sx_q is the best price SX takers can currently get for X (lowest q). We only
    quote if our floor is at or below it: otherwise takers fill elsewhere first.
    Quoting AT best_sx_q (joining) keeps the edge; improving it would trade edge for queue.
    """
    if pm_ask_x is None or not pm_ask_size or pm_ask_size < p.min_pm_depth_shares:
        return None
    floor = to_ladder_up(min_quote(pm_ask_x, p.theta, p.sx_maker_fee))
    if floor >= 1.0:
        return None
    q = max(floor, best_sx_q) if best_sx_q is not None else floor
    hedgeable_shares = pm_ask_size * p.depth_frac
    size = min(p.max_stake_usdc, hedgeable_shares * q)  # taker stake = shares * q
    return Quote(q=q, size_usdc=size, placed_ts=now) if size > 0 else None


def still_valid(quote: Quote, pm_ask_x: float | None, p: MakerParams) -> bool:
    """Cancel rule: keep the quote only while its hedge still locks >= theta."""
    return pm_ask_x is not None and quote.q >= min_quote(pm_ask_x, p.theta, p.sx_maker_fee)
