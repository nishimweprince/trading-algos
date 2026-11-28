"""Shared probe plumbing: tape row -> matched leg, plus summary helpers."""

from __future__ import annotations

import statistics as st
from collections import defaultdict
from dataclasses import dataclass

from ..match import (
    SOCCER,
    SX_LEAGUE_TO_PM_SERIES,
    Mapped,
    PmGame,
    find_game,
    group_games,
    map_leg,
    parse_sx,
)
from ..poly import PmClient
from ..sx import parse_ts
from ..units import sx_prob, sx_usdc

US_SPORTS = {1: "basketball", 2: "hockey", 3: "baseball", 8: "football"}


@dataclass
class Bet:
    trade_id: str
    league: str
    sport_id: int | None
    event_id: str
    type: int
    label: str
    t: float  # taker price of the bought outcome
    stake: float  # USDC
    bet_ts: float
    game_ts: float
    live: bool
    mapped: Mapped | None = None

    @property
    def shares(self) -> float:
        return self.stake / self.t if self.t > 0 else 0.0

    @property
    def sport_class(self) -> str:
        return "soccer" if self.sport_id == SOCCER else US_SPORTS.get(self.sport_id or -1, "other")


def to_bet(row: dict) -> Bet | None:
    if row.get("isParlay") or "sportId" not in row:
        return None
    bt, gt = parse_ts(row["betTime"]), parse_ts(row["gameTime"])
    return Bet(
        trade_id=row["tradeId"],
        league=row.get("leagueLabel", ""),
        sport_id=row.get("sportId"),
        event_id=row.get("eventId", ""),
        type=row.get("type"),
        label=row.get("outcomeLabel", ""),
        t=sx_prob(row["weightedAverageOdds"]),
        stake=sx_usdc(row["totalStake"]),
        bet_ts=bt,
        game_ts=gt,
        live=bt >= gt,
    )


def match_bets(rows: list[dict], pm: PmClient, log=print) -> list[Bet]:
    """Parse tape rows and attach the Polymarket mapping where one is provable."""
    bets, raw_by_id = [], {}
    for r in rows:
        b = to_bet(r)
        if b:
            bets.append(b)
            raw_by_id[b.trade_id] = r
    by_series: dict[int, list[Bet]] = defaultdict(list)
    for b in bets:
        s = SX_LEAGUE_TO_PM_SERIES.get(b.league)
        if s:
            by_series[s].append(b)
    for sid, bs in by_series.items():
        t0 = min(b.game_ts for b in bs) - 3 * 3600
        t1 = max(b.game_ts for b in bs) + 3 * 3600
        try:
            games: list[PmGame] = group_games(pm.events(sid, t0, t1), parse_ts)
        except Exception as e:  # one series failing must not stop the probe
            log(f"series {sid}: {e}")
            continue
        cache: dict[str, PmGame | None] = {}
        for b in bs:
            r = raw_by_id[b.trade_id]
            if b.event_id not in cache:
                cache[b.event_id] = find_game(
                    r.get("teamOneName", ""), r.get("teamTwoName", ""), b.game_ts, games
                )
            g = cache[b.event_id]
            leg = parse_sx(r)
            if g and leg:
                b.mapped = map_leg(leg, g)
    return bets


def q(xs: list[float], p: float) -> float:
    if not xs:
        return float("nan")
    xs = sorted(xs)
    return xs[min(len(xs) - 1, int(p * len(xs)))]


def med(xs: list[float]) -> float:
    return st.median(xs) if xs else float("nan")
