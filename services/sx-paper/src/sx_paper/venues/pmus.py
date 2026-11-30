"""Polymarket US (reference only: US KYC). Public gateway, no key.

Games: GET /v2/leagues/{league}/events (game-winner markets only as of 2026-11-28).
Books: GET /v1/markets/{slug}/book?_=<ns> (the gateway is Cloudflare-cached ~30 s, so the
cache-buster is required). The long side is outcomes[0]; buying outcomes[1] means hitting
the long side's bid: price 1 - bid. Soccer has three Yes/No markets per game (each team,
draw). Fee: the market's feeCoefficient (0.11) * p * (1 - p). A cancelled game resolves
50-50. Rate limit 25 req/s per IP.
"""

from __future__ import annotations

import asyncio
import time

import httpx

from ..guarantee import FEE_PM, Contract
from ..match import name_score
from ..sx import parse_ts
from .base import Health, Quote, VenueMarket

GATEWAY = "https://gateway.polymarket.us"
LEAGUES = {
    "nba": "basketball",
    "cbb": "basketball",
    "nfl": "football",
    "cfb": "football",
    "nhl": "hockey",
    "epl": "soccer",
    "lal": "soccer",
    "sea": "soccer",
    "bun": "soccer",
    "ucl": "soccer",
    "mls": "soccer",
}


def _pick(name: str, t1: str, t2: str) -> str | None:
    s1, s2 = name_score(name, t1), name_score(name, t2)
    if max(s1, s2) < 0.5 or s1 == s2:
        return None
    return "home" if s1 > s2 else "away"


def parse_event(e: dict, sport: str) -> list[VenueMarket]:
    if e.get("closed") or e.get("ended"):
        return []
    tm = [t.get("name") for t in e.get("teams", []) if t.get("name")]
    if len(tm) != 2 or not e.get("startTime"):
        return []
    t1, t2 = tm
    start = parse_ts(e["startTime"])
    abbr = {(t.get("abbreviation") or "").lower(): i for i, t in enumerate(e.get("teams", []))}
    out = []
    for m in e.get("markets", []):
        if m.get("closed") or not m.get("slug"):
            continue
        outs = m.get("outcomes")
        if isinstance(outs, str):
            import json

            outs = json.loads(outs)
        if not outs or len(outs) != 2:
            continue
        fee = float(m.get("feeCoefficient") or 0.11)
        base = dict(
            venue="pmus",
            sport=sport,
            team1=t1,
            team2=t2,
            start=start,
            ref=m["slug"],
            fee_kind=FEE_PM,
            fee_rate=fee,
            cancel_pay=0.5,
            tradable=False,
        )
        smt = m.get("sportsMarketType") or ""
        if smt.endswith("full_game_winner"):
            kind = "win"  # football can tie: no outcome pays on a tie (conservative)
            s0, s1 = _pick(outs[0], t1, t2), _pick(outs[1], t1, t2)
            if not s0 or not s1 or s0 == s1:
                continue
            out.append(
                VenueMarket(
                    contract=Contract(kind, side=s0), key=f"{m['slug']}:long", label=outs[0], **base
                )
            )
            out.append(
                VenueMarket(
                    contract=Contract(kind, side=s1),
                    key=f"{m['slug']}:short",
                    label=outs[1],
                    **base,
                )
            )
        elif smt.endswith("full_time_winner") and outs[0] == "Yes":
            suffix = m["slug"].rsplit("-", 1)[-1].lower()
            if suffix == "draw":
                c = Contract("draw")
            elif suffix in abbr:
                c = Contract("win", side="home" if abbr[suffix] == 0 else "away")
            else:
                continue
            no = Contract(c.kind, c.side, c.line, c.over, True)
            out.append(
                VenueMarket(contract=c, key=f"{m['slug']}:long", label=f"{m['slug']} Yes", **base)
            )
            out.append(
                VenueMarket(contract=no, key=f"{m['slug']}:short", label=f"{m['slug']} No", **base)
            )
    return out


def book_quotes(slug: str, book: dict, now: float | None = None) -> dict[str, Quote]:
    md = book.get("marketData", book)
    now = now or time.time()

    def top(rows):
        if not rows:
            return None, None
        r = rows[0]
        return float(r["px"]["value"]), float(r["qty"])

    bid, bq = top(md.get("bids"))
    ask, aq = top(md.get("offers"))
    return {
        f"{slug}:long": Quote(ask, aq, bid, bq, now),
        f"{slug}:short": Quote(1 - bid if bid else None, bq, 1 - ask if ask else None, aq, now),
    }


class PolymarketUS:
    name = "pmus"
    tick_s = 1.0

    def __init__(
        self, live_every_s: float = 3.0, idle_every_s: float = 120.0, concurrency: int = 4
    ) -> None:
        self.health = Health(
            note="reference only; public gateway (cache-busted); game winners only"
        )
        self.slugs: dict[str, float] = {}  # slug -> start
        self.next_poll: dict[str, float] = {}
        self.live_every, self.idle_every = live_every_s, idle_every_s
        self.sem = asyncio.Semaphore(concurrency)

    async def _get(self, http: httpx.AsyncClient, path: str, **params) -> dict:
        params["_"] = time.time_ns()
        r = await http.get(f"{GATEWAY}{path}", params=params)
        self.health.requests += 1
        r.raise_for_status()
        self.health.last_ok = time.time()
        return r.json()

    async def discover(self, http: httpx.AsyncClient, t0: float, t1: float) -> list[VenueMarket]:
        out: list[VenueMarket] = []
        for lg, sport in LEAGUES.items():
            try:
                off = 0
                while off < 500:
                    d = await self._get(http, f"/v2/leagues/{lg}/events", limit=100, offset=off)
                    evs = d.get("events", [])
                    for e in evs:
                        for vm in parse_event(e, sport):
                            if t0 <= vm.start <= t1:
                                out.append(vm)
                    if len(evs) < 100:
                        break
                    off += 100
            except Exception as e:
                self.health.errors += 1
                self.health.last_error = f"{lg}: {type(e).__name__}"
        self.slugs = {vm.ref: vm.start for vm in out}
        self.health.markets = len(self.slugs)
        return out

    async def poll(self, http: httpx.AsyncClient, now: float) -> dict[str, Quote]:
        due = []
        for slug, start in self.slugs.items():
            live = start - 600 <= now <= start + 4 * 3600
            if now >= self.next_poll.get(slug, 0):
                self.next_poll[slug] = now + (self.live_every if live else self.idle_every)
                due.append(slug)
        out: dict[str, Quote] = {}

        async def one(slug: str) -> None:
            async with self.sem:
                try:
                    out.update(
                        book_quotes(slug, await self._get(http, f"/v1/markets/{slug}/book"), now)
                    )
                except Exception as e:
                    self.health.errors += 1
                    self.health.last_error = f"{slug}: {type(e).__name__}"

        await asyncio.gather(*(one(s) for s in due))
        return out
