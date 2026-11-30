"""Smarkets (tradable once approved). DISABLED unless SMARKETS_SESSION is set.

Without a session token Smarkets serves DELAYED quotes, useless for in-game arbitrage, and
real-time prices need approved "API user" status (owner to apply). Spec:
https://api.smarkets.com/v0/control/openapi/?tags=trading_api
- 1,200 requests / 60 s per account; GET /v3/markets/{ids}/quotes/ max 50 / 60 s.
- Quote prices are basis points of probability (1351 = 13.51%); offers are what you can
  buy at, bids what you can sell at.
- UNVERIFIED until the first session: quote `quantity` units. We assume quantity / 10,000
  is the backer's stake in GBP, so shares = stake / price.
Markets used: WINNER_2_WAY, WINNER_3_WAY, HANDICAP, OVER_UNDER whose name says
"including overtime" for basketball/hockey/football (REGULAR_TIME_* skipped there); soccer
markets are 90 minutes. Events are named "Away at Home" or "Home vs Away". Commission ~2%
on net winnings, modelled as a profit fee. Each market carries `bet_delay` (s).
"""

from __future__ import annotations

import os
import re
import time

import httpx

from ..guarantee import FEE_PROFIT, REFUND, Contract
from ..match import name_score
from ..sx import parse_ts
from .base import Health, Quote, VenueMarket, half_line
from .matchbook import event_teams

API = "https://api.smarkets.com/v3"
TYPES = {
    "basketball_match": "basketball",
    "american_football_match": "football",
    "ice_hockey_match": "hockey",
    "football_match": "soccer",
}
COMMISSION = 0.02
_HCP = re.compile(r"^(?P<t>.+?)\s+(?P<l>[+-]?\d+(?:\.\d+)?)$")


def _side(team: str, t1: str, t2: str) -> str | None:
    s1, s2 = name_score(team, t1), name_score(team, t2)
    if max(s1, s2) < 0.5 or s1 == s2:
        return None
    return "home" if s1 > s2 else "away"


def contract_for(market: dict, contract: dict, t1: str, t2: str, sport: str) -> Contract | None:
    mt = (market.get("market_type") or {}).get("name", "")
    mname = market.get("name", "")
    ctype = (contract.get("contract_type") or {}).get("name", "")
    cname = contract.get("name", "")
    if sport != "soccer" and "regular time" in mname.lower():
        return None
    if mt == "WINNER_2_WAY":
        side = _side(cname, t1, t2)
        return Contract("win" if sport == "football" else "ml", side=side) if side else None
    if mt == "WINNER_3_WAY":
        if ctype == "DRAW":
            return Contract("draw")
        side = _side(cname, t1, t2)
        return Contract("win", side=side) if side else None
    if mt == "HANDICAP":
        hit = _HCP.match(cname)
        if not hit or not half_line(float(hit["l"])):
            return None
        side = _side(hit["t"], t1, t2)
        return Contract("spread", side=side, line=float(hit["l"])) if side else None
    if mt == "OVER_UNDER":
        line = float((market.get("market_type") or {}).get("param") or "nan")
        if not half_line(line) or ctype not in ("OVER", "UNDER"):
            return None
        return Contract("total", line=line, over=ctype == "OVER")
    return None


def parse(event: dict, markets: list[dict], contracts: list[dict]) -> list[VenueMarket]:
    sport = TYPES.get(event.get("type", ""))
    tt = event_teams(event.get("name", ""))
    if not sport or not tt or not event.get("start_datetime"):
        return []
    t1, t2 = tt
    start = parse_ts(event["start_datetime"])
    mk = {m["id"]: m for m in markets}
    out = []
    for c in contracts:
        m = mk.get(c.get("market_id"))
        if not m or m.get("state") != "open":
            continue
        k = contract_for(m, c, t1, t2, sport)
        if k is None:
            continue
        out.append(
            VenueMarket(
                venue="smarkets",
                sport=sport,
                team1=t1,
                team2=t2,
                start=start,
                contract=k,
                key=str(c["id"]),
                ref=str(m["id"]),
                label=f"{m['name']}: {c['name']}",
                fee_kind=FEE_PROFIT,
                fee_rate=COMMISSION,
                cancel_pay=REFUND,
                tradable=True,
                delay_s=float(m.get("bet_delay") or 0),
            )
        )
    return out


def quotes(q: dict, now: float | None = None) -> dict[str, Quote]:
    now = now or time.time()
    out = {}
    for cid, book in q.items():
        offers = sorted(book.get("offers", []), key=lambda r: r["price"])
        bids = sorted(book.get("bids", []), key=lambda r: -r["price"])
        a = offers[0] if offers else None
        b = bids[0] if bids else None
        ap = a["price"] / 10_000 if a else None
        bp = b["price"] / 10_000 if b else None
        out[str(cid)] = Quote(
            ap,
            (a["quantity"] / 10_000) / ap if a and ap else None,  # UNVERIFIED units
            bp,
            (b["quantity"] / 10_000) / bp if b and bp else None,
            now,
        )
    return out


class Smarkets:
    name = "smarkets"
    tick_s = 1.0

    def __init__(self, every_s: float = 3.0, batch: int = 40) -> None:
        self.session = os.environ.get("SMARKETS_SESSION", "")
        self.health = Health(
            enabled=bool(self.session),
            note="needs SMARKETS_SESSION + API-user status (quotes are delayed without them)",
        )
        self.markets: dict[str, float] = {}  # market id -> start
        self.every, self.batch = every_s, batch
        self.next_poll = 0.0

    def _h(self) -> dict:
        return {"Authorization": f"Session-Token {self.session}"} if self.session else {}

    async def _get(self, http: httpx.AsyncClient, path: str, **params) -> dict:
        r = await http.get(f"{API}{path}", params=params, headers=self._h())
        self.health.requests += 1
        r.raise_for_status()
        self.health.last_ok = time.time()
        return r.json()

    async def discover(self, http: httpx.AsyncClient, t0: float, t1: float) -> list[VenueMarket]:
        if not self.health.enabled:
            return []
        out: list[VenueMarket] = []
        for typ in TYPES:
            try:
                evs = (
                    await self._get(http, "/events/", type=typ, state="upcoming,live", limit=200)
                ).get("events", [])
                evs = [
                    e
                    for e in evs
                    if e.get("start_datetime") and t0 <= parse_ts(e["start_datetime"]) <= t1
                ]
                for e in evs:
                    ms = (await self._get(http, f"/events/{e['id']}/markets/")).get("markets", [])
                    ms = [m for m in ms if m.get("state") == "open"]
                    if not ms:
                        continue
                    ids = ",".join(m["id"] for m in ms[:50])
                    cs = (await self._get(http, f"/markets/{ids}/contracts/")).get("contracts", [])
                    out += parse(e, ms, cs)
            except Exception as ex:
                self.health.errors += 1
                self.health.last_error = f"{typ}: {type(ex).__name__}"
        self.markets = {vm.ref: vm.start for vm in out}
        self.health.markets = len(self.markets)
        return out

    async def poll(self, http: httpx.AsyncClient, now: float) -> dict[str, Quote]:
        if not self.health.enabled or now < self.next_poll:
            return {}
        live = [m for m, s in self.markets.items() if s - 600 <= now <= s + 4 * 3600]
        # 50 quote requests / min: spread the live markets over the batches.
        n_req = max(1, -(-len(live) // self.batch))
        self.next_poll = now + max(self.every, 60.0 * n_req / 45)
        out: dict[str, Quote] = {}
        for i in range(0, len(live), self.batch):
            try:
                out.update(
                    quotes(
                        await self._get(
                            http, f"/markets/{','.join(live[i : i + self.batch])}/quotes/"
                        ),
                        now,
                    )
                )
            except Exception as e:
                self.health.errors += 1
                self.health.last_error = type(e).__name__
        return out
