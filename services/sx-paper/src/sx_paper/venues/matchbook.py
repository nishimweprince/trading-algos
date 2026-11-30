"""Matchbook (tradable with the owner's account). Unauthenticated public reads, by the
owner's choice (2026-11-29): logged-in GETs cost GBP 100 per 1M. Fair-use limit for events
is 700 req/min per account or IP; we stay far below it (see poll cadence).

GET /edge/rest/events?sport-ids=..&include-prices=true&price-depth=1&minimum-liquidity=0
&exchange-type=back-lay. Without exchange-type the API may answer in "binary" mode
(sides "win"/"lose"), which this parser does not read: every quote came back empty from
2026-11-29 to 2026-11-30 until the parameter was added.
Prices per runner: side "back" = odds you can back at (buy the runner at 1/odds; shares =
available-amount * odds); side "lay" = odds you can lay at, i.e. buy NOT-runner at
1 - 1/odds (shares = available-amount * odds).
Events are named "Away at Home" (US sports) or "Home vs Away". Commission: ~2% on net
winnings, modelled as a 2% profit fee per leg. Void (cancelled) bets are refunded.
In-play bet delay: not published; recorded as unknown (0).
"""

from __future__ import annotations

import re
import time

import httpx

from ..guarantee import FEE_PROFIT, REFUND, Contract
from ..match import name_score
from ..sx import parse_ts
from .base import Health, Quote, VenueMarket, half_line

API = "https://api.matchbook.com/edge/rest"
SPORT_IDS = {4: "basketball", 1: "football", 6: "hockey", 15: "soccer"}
COMMISSION = 0.02
# Full-game markets only: Matchbook types first-half/period lines as "total"/"handicap" too.
FULL_GAME_NAMES = {"moneyline", "match odds", "total", "handicap"}
_HCP = re.compile(r"^(?P<t>.+?)\s+(?P<l>[+-]?\d+(?:\.\d+)?)$")


def event_teams(name: str) -> tuple[str, str] | None:
    for sep in (" at ", " vs ", " v "):
        if sep in name:
            a, b = name.split(sep, 1)
            return a.strip(), b.strip()
    return None


def _side(team: str, t1: str, t2: str) -> str | None:
    s1, s2 = name_score(team, t1), name_score(team, t2)
    if max(s1, s2) < 0.5 or s1 == s2:
        return None
    return "home" if s1 > s2 else "away"


def runner_contract(mtype: str, runner: dict, t1: str, t2: str, sport: str) -> Contract | None:
    name = (runner.get("name") or "").strip()
    if mtype == "money_line":
        side = _side(name, t1, t2)
        return Contract("win" if sport == "football" else "ml", side=side) if side else None
    if mtype == "one_x_two":
        if name.lower() == "draw":
            return Contract("draw")
        side = _side(name, t1, t2)
        return Contract("win", side=side) if side else None
    if mtype == "handicap":
        hit = _HCP.match(name)
        line = runner.get("handicap")
        line = float(line) if line is not None else (float(hit["l"]) if hit else None)
        side = _side(hit["t"], t1, t2) if hit else None
        return Contract("spread", side=side, line=line) if side and half_line(line) else None
    if mtype == "total":
        up = name.upper()
        line = runner.get("handicap")
        if line is None or not half_line(float(line)):
            return None
        if up.startswith("OVER"):
            return Contract("total", line=float(line), over=True)
        if up.startswith("UNDER"):
            return Contract("total", line=float(line), over=False)
    return None


def parse_event(e: dict) -> list[VenueMarket]:
    sport = SPORT_IDS.get(e.get("sport-id"))
    tt = event_teams(e.get("name", ""))
    if not sport or not tt or e.get("status") != "open":
        return []
    t1, t2 = tt
    start = parse_ts(e["start"])
    out = []
    for m in e.get("markets", []):
        if (
            m.get("status") != "open"
            or (m.get("name") or "").strip().lower() not in FULL_GAME_NAMES
        ):
            continue
        for r in m.get("runners", []):
            c = runner_contract(m.get("market-type", ""), r, t1, t2, sport)
            if c is None:
                continue
            base = dict(
                venue="matchbook",
                sport=sport,
                team1=t1,
                team2=t2,
                start=start,
                ref=str(e["id"]),
                fee_kind=FEE_PROFIT,
                fee_rate=COMMISSION,
                cancel_pay=REFUND,
                tradable=True,
            )
            out.append(
                VenueMarket(
                    contract=c, key=f"{r['id']}:back", label=f"{m['name']}: {r['name']}", **base
                )
            )
            neg = Contract(c.kind, c.side, c.line, c.over, not c.neg, c.void_on_tie)
            out.append(
                VenueMarket(
                    contract=neg,
                    key=f"{r['id']}:lay",
                    label=f"{m['name']}: not {r['name']}",
                    **base,
                )
            )
    return out


def event_quotes(e: dict, now: float | None = None) -> dict[str, Quote]:
    now = now or time.time()
    out = {}
    for m in e.get("markets", []):
        if (m.get("name") or "").strip().lower() not in FULL_GAME_NAMES:
            continue
        suspended = m.get("status") != "open" or (
            m.get("live") and not m.get("allow-live-betting", True)
        )
        for r in m.get("runners", []):
            if suspended or r.get("status") != "open":
                # A suspended market keeps stale resting prices: publish "no quote".
                out[f"{r['id']}:back"] = Quote(None, None, None, None, now)
                out[f"{r['id']}:lay"] = Quote(None, None, None, None, now)
                continue
            backs = [
                p for p in r.get("prices", []) if p.get("side") == "back" and p.get("decimal-odds")
            ]
            lays = [
                p for p in r.get("prices", []) if p.get("side") == "lay" and p.get("decimal-odds")
            ]
            b = (
                max(backs, key=lambda p: p["decimal-odds"]) if backs else None
            )  # best back = highest odds
            ly = (
                min(lays, key=lambda p: p["decimal-odds"]) if lays else None
            )  # best lay = lowest odds
            ask_x = 1 / b["decimal-odds"] if b else None
            ask_x_sz = b["available-amount"] * b["decimal-odds"] if b else None
            bid_x = 1 / ly["decimal-odds"] if ly else None
            bid_x_sz = ly["available-amount"] * ly["decimal-odds"] if ly else None
            out[f"{r['id']}:back"] = Quote(ask_x, ask_x_sz, bid_x, bid_x_sz, now)
            out[f"{r['id']}:lay"] = Quote(
                1 - bid_x if bid_x else None, bid_x_sz, 1 - ask_x if ask_x else None, ask_x_sz, now
            )
    return out


class Matchbook:
    name = "matchbook"
    tick_s = 1.0

    def __init__(
        self, live_every_s: float = 5.0, soon_every_s: float = 60.0, chunk: int = 20
    ) -> None:
        self.health = Health(
            note="tradable; unauthenticated public reads (owner's choice); 700/min fair-use cap"
        )
        self.events: dict[str, float] = {}  # event id -> start
        self.next_poll: dict[str, float] = {}
        self.live_every, self.soon_every, self.chunk = live_every_s, soon_every_s, chunk

    async def _events(self, http: httpx.AsyncClient, **params) -> list[dict]:
        out, off = [], 0
        base = {
            "include-prices": "true",
            "exchange-type": "back-lay",
            "price-depth": 1,
            "minimum-liquidity": 0,
            "per-page": 100,
            **params,
        }
        while off < 2000:
            r = await http.get(f"{API}/events", params={**base, "offset": off})
            self.health.requests += 1
            r.raise_for_status()
            d = r.json()
            evs = d.get("events", [])
            out += evs
            off += len(evs)
            if not evs or off >= d.get("total", 0):
                break
        self.health.last_ok = time.time()
        return out

    async def discover(self, http: httpx.AsyncClient, t0: float, t1: float) -> list[VenueMarket]:
        out: list[VenueMarket] = []
        try:
            evs = await self._events(http, **{"sport-ids": ",".join(map(str, SPORT_IDS))})
        except Exception as e:
            self.health.errors += 1
            self.health.last_error = type(e).__name__
            return out
        self.events.clear()
        for e in evs:
            vms = [vm for vm in parse_event(e) if t0 <= vm.start <= t1]
            if vms:
                self.events[str(e["id"])] = vms[0].start
                out += vms
        self.health.markets = len(self.events)
        return out

    async def poll(self, http: httpx.AsyncClient, now: float) -> dict[str, Quote]:
        """Live events every 5 s, those starting within 3 h every 60 s, in chunks of 20 ids."""
        due = []
        for eid, start in self.events.items():
            if start - 600 <= now <= start + 4 * 3600:
                every = self.live_every
            elif now < start <= now + 3 * 3600:
                every = self.soon_every
            else:
                continue
            if now >= self.next_poll.get(eid, 0):
                self.next_poll[eid] = now + every
                due.append(eid)
        out: dict[str, Quote] = {}
        for i in range(0, len(due), self.chunk):
            try:
                for e in await self._events(http, ids=",".join(due[i : i + self.chunk])):
                    out.update(event_quotes(e, now))
            except Exception as e:
                self.health.errors += 1
                self.health.last_error = type(e).__name__
        return out
