"""Kalshi (reference only: the owner cannot trade it). Public REST, no key.

Series per sport, each listing every open market with top of book:
  <PREFIX>GAME    "X wins" / "Tie is the result"         -> win / draw
  <PREFIX>SPREAD  "X wins by over L points|goals"         -> spread X -L (floor_strike)
  <PREFIX>TOTAL   "Over L points|goals scored"            -> total over L (floor_strike)
Each market's YES is the contract; NO is its negation (ask = 1 - yes_bid).
Teams come from rules_primary ("... the A vs B Pro Basketball game ...").
Kalshi publishes no kickoff, only occurrence_datetime (near the end): matched with a wide
tolerance (catalog.START_TOL_S). Fee 0.07 * p * (1 - p). Cancellation rule not parsed:
cancel_pay None (counted as 0 in G).
"""

from __future__ import annotations

import re
import time

import httpx

from ..guarantee import FEE_PM, Contract
from ..sx import parse_ts
from .base import Health, Quote, VenueMarket

API = "https://api.elections.kalshi.com/trade-api/v2"
FEE = 0.07
SERIES: dict[str, list[str]] = {
    "basketball": ["KXNBA", "KXNCAAMB"],
    "football": ["KXNFL", "KXNCAAF"],
    "hockey": ["KXNHL"],
    "soccer": ["KXEPL", "KXLALIGA", "KXSERIEA", "KXBUNDESLIGA", "KXLIGUE1", "KXUCL", "KXMLS"],
}
KINDS = ("GAME", "SPREAD", "TOTAL")
_TEAMS = re.compile(
    r"\bthe (?P<a>.+?) vs\.? (?P<b>.+?) (?:Pro|professional|College|Men's|Women's|NCAA)\b"
)
_SPREAD_TEAM = re.compile(r"^(?P<t>.+?) wins by (?:over|more than)\b")
LIVE_BEFORE_S = 4 * 3600  # occurrence_datetime is ~the end of the game


def teams(m: dict) -> tuple[str, str] | None:
    hit = _TEAMS.search(m.get("rules_primary", ""))
    return (hit["a"].strip(), hit["b"].strip()) if hit else None


def _side(team: str, t1: str, t2: str) -> str | None:
    from ..match import name_score

    s1, s2 = name_score(team, t1), name_score(team, t2)
    if max(s1, s2) < 0.5 or s1 == s2:
        return None
    return "home" if s1 > s2 else "away"


def parse_market(m: dict, sport: str, kind: str) -> list[VenueMarket]:
    """YES and NO outcomes of one Kalshi market, or [] if it is not a clean contract."""
    tt = teams(m)
    if not tt or m.get("status") not in (None, "active", "open"):
        return []
    t1, t2 = tt
    sub = (m.get("yes_sub_title") or "").strip()
    c: Contract | None = None
    if kind == "GAME":
        if sub.lower() in ("tie", "draw"):
            c = Contract("draw")
        else:
            side = _side(sub, t1, t2)
            c = Contract("win", side=side) if side else None
    elif kind == "SPREAD":
        hit = _SPREAD_TEAM.match(sub)
        line = m.get("floor_strike")
        side = _side(hit["t"], t1, t2) if hit else None
        if side and line is not None and m.get("strike_type") == "greater":
            c = Contract("spread", side=side, line=-float(line))
    elif kind == "TOTAL":
        line = m.get("floor_strike")
        if line is not None and m.get("strike_type") == "greater":
            c = Contract("total", line=float(line), over=True)
    if c is None:
        return []
    start = parse_ts(m["occurrence_datetime"]) if m.get("occurrence_datetime") else 0.0
    base = dict(
        venue="kalshi",
        sport=sport,
        team1=t1,
        team2=t2,
        start=start,
        ref=m["ticker"],
        fee_kind=FEE_PM,
        fee_rate=FEE,
        cancel_pay=None,
        tradable=False,
    )
    no = Contract(c.kind, c.side, c.line, c.over, not c.neg, c.void_on_tie)
    return [
        VenueMarket(contract=c, key=f"{m['ticker']}:yes", label=f"{m.get('title')} YES", **base),
        VenueMarket(contract=no, key=f"{m['ticker']}:no", label=f"{m.get('title')} NO", **base),
    ]


def _f(x) -> float | None:
    try:
        return float(x) if x is not None else None
    except (TypeError, ValueError):
        return None


def quotes(m: dict, now: float | None = None) -> dict[str, Quote]:
    now = now or time.time()
    yb, ya = _f(m.get("yes_bid_dollars")), _f(m.get("yes_ask_dollars"))
    ybs, yas = _f(m.get("yes_bid_size_fp")), _f(m.get("yes_ask_size_fp"))
    ok = lambda p: p is not None and 0 < p < 1  # noqa: E731
    return {
        f"{m['ticker']}:yes": Quote(ya if ok(ya) else None, yas, yb if ok(yb) else None, ybs, now),
        f"{m['ticker']}:no": Quote(
            1 - yb if ok(yb) else None, ybs, 1 - ya if ok(ya) else None, yas, now
        ),
    }


class Kalshi:
    name = "kalshi"
    tick_s = 1.0

    def __init__(self, live_every_s: float = 3.0, idle_every_s: float = 60.0) -> None:
        self.health = Health(note="reference only; public REST; fee 0.07·p(1−p)")
        self.series: dict[str, tuple[str, str]] = {}  # ticker -> (sport, kind)
        for sport, prefixes in SERIES.items():
            for p in prefixes:
                for k in KINDS:
                    self.series[f"{p}{k}"] = (sport, k)
        self.live_every, self.idle_every = live_every_s, idle_every_s
        self.next_poll: dict[str, float] = {}
        self.live_series: set[str] = set()

    async def _list(self, http: httpx.AsyncClient, series: str) -> list[dict]:
        out, cursor = [], None
        for _ in range(10):
            params = {"series_ticker": series, "status": "open", "limit": 1000}
            if cursor:
                params["cursor"] = cursor
            r = await http.get(f"{API}/markets", params=params)
            self.health.requests += 1
            r.raise_for_status()
            d = r.json()
            out += d.get("markets", [])
            cursor = d.get("cursor")
            if not cursor or not d.get("markets"):
                break
        self.health.last_ok = time.time()
        return out

    async def discover(self, http: httpx.AsyncClient, t0: float, t1: float) -> list[VenueMarket]:
        out: list[VenueMarket] = []
        now = time.time()
        self.live_series.clear()
        for s, (sport, kind) in self.series.items():
            try:
                for m in await self._list(http, s):
                    for vm in parse_market(m, sport, kind):
                        if t0 <= vm.start <= t1 + LIVE_BEFORE_S:
                            out.append(vm)
                            if vm.start - LIVE_BEFORE_S <= now <= vm.start + 3600:
                                self.live_series.add(s)
            except Exception as e:
                self.health.errors += 1
                self.health.last_error = f"{s}: {type(e).__name__}"
        self.health.markets = len(out) // 2
        return out

    async def poll(self, http: httpx.AsyncClient, now: float) -> dict[str, Quote]:
        out: dict[str, Quote] = {}
        for s in self.series:
            every = self.live_every if s in self.live_series else self.idle_every
            if now < self.next_poll.get(s, 0):
                continue
            self.next_poll[s] = now + every
            try:
                for m in await self._list(http, s):
                    out.update(quotes(m, now))
            except Exception as e:
                self.health.errors += 1
                self.health.last_error = f"{s}: {type(e).__name__}"
        return out
