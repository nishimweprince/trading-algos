"""Polymarket international (tradable from a non-US host; read-only here).

Discovery reuses the probe's Gamma path (poly.game_markets, match.group_games) over the
mapped series. Quotes come from the public market WebSocket, subscribed only for games
that at least one other venue also lists (the recorder calls `want`). Fee 0.05 * p(1-p)
on sports; cancelled games resolve 50-50; secondsDelay (1 s on soccer) is the taker hold.
"""

from __future__ import annotations

import asyncio
import json
import time
from collections import deque

import httpx
import websockets

from ..guarantee import FEE_PM, Contract
from ..match import SOCCER, SX_LEAGUE_SPORT, SX_LEAGUE_TO_PM_SERIES, PmGame, group_games, name_score
from ..poly import GAMMA, WS_MARKET, iso
from ..probe.live import Book
from ..sx import parse_ts
from .base import Health, Quote, VenueMarket, half_line

SPORT_NAME = {1: "basketball", 2: "hockey", 8: "football", 5: "soccer"}
SHARD = 200


def series_sports() -> dict[int, str]:
    return {
        sid: SPORT_NAME[SX_LEAGUE_SPORT.get(lb, SOCCER)]
        for lb, sid in SX_LEAGUE_TO_PM_SERIES.items()
    }


def _side(name: str, t1: str, t2: str) -> str | None:
    s1, s2 = name_score(name, t1), name_score(name, t2)
    if max(s1, s2) < 0.5 or s1 == s2:
        return None
    return "home" if s1 > s2 else "away"


def game_outcomes(g: PmGame, sport: str) -> list[VenueMarket]:
    t1, t2 = g.teams
    out = []
    for m in g.markets:
        base = dict(
            venue="pm",
            sport=sport,
            team1=t1,
            team2=t2,
            start=g.start,
            fee_kind=FEE_PM,
            fee_rate=0.05,
            cancel_pay=0.5,
            tradable=True,
            delay_s=m["delay_s"],
        )
        pairs: list[tuple[Contract, str, str]] = []
        o0, o1 = m["outcomes"]
        tk0, tk1 = m["tokens"]
        if m["type"] == "moneyline" and o0 != "Yes":
            s0, s1 = _side(o0, t1, t2), _side(o1, t1, t2)
            if s0 and s1 and s0 != s1:
                kind = "win" if sport == "football" else "ml"
                pairs = [(Contract(kind, side=s0), tk0, o0), (Contract(kind, side=s1), tk1, o1)]
        elif m["type"] == "moneyline" and o0 == "Yes":
            grp = m["group"] or m["question"]
            if grp.startswith("Draw") or "draw" in m["question"].lower():
                c = Contract("draw")
            else:
                s = _side(grp, t1, t2)
                c = Contract("win", side=s) if s else None
            if c:
                pairs = [
                    (c, tk0, f"{grp} Yes"),
                    (Contract(c.kind, c.side, neg=True), tk1, f"{grp} No"),
                ]
        elif m["type"] == "spreads" and half_line(m["line"]):
            s0, s1 = _side(o0, t1, t2), _side(o1, t1, t2)
            if s0 and s1 and s0 != s1:
                pairs = [
                    (Contract("spread", side=s0, line=m["line"]), tk0, f"{o0} {m['line']:+g}"),
                    (Contract("spread", side=s1, line=-m["line"]), tk1, f"{o1} {-m['line']:+g}"),
                ]
        elif m["type"] == "totals" and half_line(m["line"]) and [o0, o1] == ["Over", "Under"]:
            pairs = [
                (Contract("total", line=m["line"], over=True), tk0, f"Over {m['line']}"),
                (Contract("total", line=m["line"], over=False), tk1, f"Under {m['line']}"),
            ]
        for c, tok, lab in pairs:
            out.append(VenueMarket(contract=c, key=tok, ref=tok, label=lab, **base))
    return out


class PolymarketGlobal:
    name = "pm"
    tick_s = 0.5

    def __init__(self) -> None:
        self.health = Health(
            note="tradable (live needs an unblocked host); WebSocket for matched games only"
        )
        self.books: dict[str, Book] = {}
        self.subscribed: set[str] = set()
        self.dirty: set[str] = set()
        self.tasks: list[asyncio.Task] = []
        self.shards_up = 0
        self.srv_ts: dict[str, float] = {}  # token -> server time (s) of its last update
        self.lag_ms: deque = deque(maxlen=2000)  # local receive - server timestamp

    async def discover(self, http: httpx.AsyncClient, t0: float, t1: float) -> list[VenueMarket]:
        out: list[VenueMarket] = []
        for sid, sport in series_sports().items():
            try:
                evs, off = [], 0
                while off < 1000:
                    r = await http.get(
                        f"{GAMMA}/events",
                        params={
                            "series_id": sid,
                            "end_date_min": iso(t0),
                            "end_date_max": iso(t1),
                            "limit": 100,
                            "offset": off,
                        },
                    )
                    self.health.requests += 1
                    r.raise_for_status()
                    page = r.json()
                    evs += page
                    if len(page) < 100:
                        break
                    off += 100
                for g in group_games(evs, parse_ts):
                    out += game_outcomes(g, sport)
                self.health.last_ok = time.time()
            except Exception as e:
                self.health.errors += 1
                self.health.last_error = f"series {sid}: {type(e).__name__}"
        self.health.markets = len(out)
        return out

    def want(self, tokens: set[str]) -> None:
        new = sorted(tokens - self.subscribed)
        for i in range(0, len(new), SHARD):
            shard = new[i : i + SHARD]
            self.subscribed.update(shard)
            self.tasks.append(asyncio.create_task(self._ws(shard)))

    def _on(self, raw: str) -> None:
        if raw in ("PONG", ""):
            return
        try:
            data = json.loads(raw)
        except ValueError:
            return
        now = time.time()
        for msg in data if isinstance(data, list) else [data]:
            kind = msg.get("event_type")
            try:
                srv = int(msg.get("timestamp")) / 1000
                if kind == "price_change":  # snapshots carry the last-update time, not send time
                    self.lag_ms.append(1000 * (now - srv))
            except (TypeError, ValueError):
                srv = now
            if kind == "book":
                tok = msg.get("asset_id")
                b = self.books.setdefault(tok, Book())
                b.bids = {
                    float(x["price"]): float(x["size"])
                    for x in msg.get("bids", [])
                    if float(x["size"]) > 0
                }
                b.asks = {
                    float(x["price"]): float(x["size"])
                    for x in msg.get("asks", [])
                    if float(x["size"]) > 0
                }
                self.dirty.add(tok)
                self.srv_ts[tok] = srv
            elif kind == "price_change":
                for ch in msg.get("price_changes", []):
                    tok = ch.get("asset_id")
                    b = self.books.get(tok)
                    if b is None:
                        continue
                    side = b.bids if ch.get("side") == "BUY" else b.asks
                    px, sz = float(ch["price"]), float(ch["size"])
                    if sz > 0:
                        side[px] = sz
                    else:
                        side.pop(px, None)
                    self.dirty.add(tok)
                    self.srv_ts[tok] = srv

    async def _ws(self, assets: list[str]) -> None:
        while True:
            try:
                async with websockets.connect(
                    WS_MARKET, max_size=None, ping_interval=None, open_timeout=20
                ) as ws:
                    await ws.send(json.dumps({"assets_ids": assets, "type": "market"}))
                    self.shards_up += 1

                    async def pinger():
                        while True:
                            await asyncio.sleep(10)
                            await ws.send("PING")

                    p = asyncio.create_task(pinger())
                    try:
                        async for raw in ws:
                            self._on(raw if isinstance(raw, str) else raw.decode())
                            self.health.last_ok = time.time()
                    finally:
                        p.cancel()
                        self.shards_up -= 1
            except Exception as e:
                self.health.errors += 1
                self.health.last_error = f"ws: {type(e).__name__}"
            for t in assets:
                self.books.pop(t, None)
            await asyncio.sleep(2)

    MAX_LAG_MS = 1500.0  # recent frames later than this: the loop is behind, publish nothing
    FULL_EVERY_S = 5.0  # re-publish every book so quiet-but-valid books stay fresh

    def recent_lag_ms(self) -> float | None:
        recent = list(self.lag_ms)[-50:]
        return sorted(recent)[len(recent) // 2] if recent else None

    async def poll(self, http: httpx.AsyncClient, now: float) -> dict[str, Quote]:
        lag = self.recent_lag_ms()
        if lag is not None and lag > self.MAX_LAG_MS:
            self.health.last_error = f"behind: frames {lag:.0f} ms late"
            self.dirty.clear()
            return {}
        toks = set(self.dirty)
        if now - getattr(self, "_last_full", 0.0) >= self.FULL_EVERY_S:
            self._last_full = now
            toks |= set(self.books)
        self.dirty.clear()
        out = {}
        for tok in toks:
            b = self.books.get(tok)
            if b:
                bb, bs, ba, as_ = b.best()
                out[tok] = Quote(ba, as_, bb, bs, now)
        return out
