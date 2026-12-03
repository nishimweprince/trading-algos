"""Market data for the live trader: catalog, Polymarket books, SX books, SX public tape.

- Catalog: SX /markets/active in the mapped leagues, game time in [now - back_h, now +
  ahead_h], mapped to Polymarket with the STRICT matcher (non-generic team tokens, start
  within 15 min). Refreshed every `catalog_s`.
- PmBooks: Polymarket market WebSocket, full books per token, shards of 200 assets (as the
  probe). `t_msg` is the local time of the token's last update.
- SxBooks: SX orderbook_v3_event:{eventId} over Centrifugo, seeded from REST snapshots
  (same rules as sx_paper.books.recorder). Books are in the maker frame (sx_book.SxBook).
- Tape: the public taker tape, polled; drives shadow fills.
"""

from __future__ import annotations

import asyncio
import json
import time
from collections.abc import Awaitable, Callable

import httpx
import websockets
from centrifuge import (
    Client,
    ClientEventHandler,
    ConnectedContext,
    DisconnectedContext,
    PublicationContext,
    SubscribedContext,
    SubscriptionEventHandler,
    UnsubscribedContext,
)

from ..match import SOCCER, SX_LEAGUE_SPORT, SX_LEAGUE_TO_PM_SERIES, group_games, map_sx_market
from ..poly import GAMMA, UA, WS_MARKET, iso
from ..sx import BASE as SX_BASE
from ..sx import parse_ts
from ..sx_book import SxBook

WS_SX = "wss://realtime.sx.bet/connection/websocket"
SHARD = 200
STRICT_DT_S = 900
MATCH_YIELD_EVERY = 20  # markets matched between event-loop yields on a cold refresh


def games_sig(games: list) -> int:
    """Fingerprint of a league's Polymarket games (teams, start, markets): a cached match
    stays valid while it is unchanged."""
    return hash(
        tuple(
            (
                g.teams,
                g.start,
                tuple(sorted(str(m.get("id") or m.get("conditionId")) for m in g.markets)),
                tuple(str(m.get("clobTokenIds")) for m in g.markets),
            )
            for g in games
        )
    )


# ---------------------------------------------------------------- catalog
class Catalog:
    def __init__(self, back_h: float = 5.0, ahead_h: float = 8.0) -> None:
        self.back_h, self.ahead_h = back_h, ahead_h
        self.rows: dict[tuple[str, bool], dict] = {}  # (marketHash, outcome_one) -> row
        self.league_ids: dict[int, str] = {}
        self.last_ok = 0.0
        self.errors = 0
        # marketHash -> (league games fingerprint, gameTime, map_sx_market rows). The strict
        # matcher over every market took ~3 s of event loop per refresh on the 2 vCPU host
        # (health flapped on loop lag every ~70 s); only new or changed markets are matched now.
        self.match_cache: dict[str, tuple[int, float, list[dict]]] = {}
        self.matched = self.reused = 0

    def _map(self, m: dict, games: list, sig: int) -> tuple[list[dict], bool]:
        mh, gt = m["marketHash"], float(m["gameTime"])
        hit = self.match_cache.get(mh)
        if hit and hit[0] == sig and hit[1] == gt:
            return hit[2], True
        rows = map_sx_market(m, games, strict=True, max_dt_s=STRICT_DT_S)
        self.match_cache[mh] = (sig, gt, rows)
        return rows, False

    async def _sx(self, http: httpx.AsyncClient, path: str, **params) -> dict:
        r = await http.get(
            f"{SX_BASE}{path}", params={k: v for k, v in params.items() if v is not None}
        )
        r.raise_for_status()
        return r.json()["data"]

    async def _pm_games(self, http, sid: int, t0: float, t1: float) -> list:
        evs, off = [], 0
        while True:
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
            r.raise_for_status()
            page = r.json()
            evs += page
            if len(page) < 100:
                return group_games(evs, parse_ts)
            off += 100

    async def refresh(self, http: httpx.AsyncClient) -> None:
        t = time.time()
        t0, t1 = t - self.back_h * 3600, t + self.ahead_h * 3600
        if not self.league_ids:
            for lg in await self._sx(http, "/leagues"):
                want = SX_LEAGUE_SPORT.get(lg.get("label"), SOCCER)
                if lg.get("label") in SX_LEAGUE_TO_PM_SERIES and lg.get("sportId") == want:
                    self.league_ids[lg["leagueId"]] = lg["label"]
        sem = asyncio.Semaphore(6)
        failed: set[str] = set()
        seen: set[str] = set()

        async def one(lid: int, label: str) -> list[dict]:
            out = []
            async with sem:
                try:
                    mkts, key = [], None
                    while True:
                        d = await self._sx(
                            http, "/markets/active", leagueId=lid, pageSize=100, paginationKey=key
                        )
                        mkts += d.get("markets", [])
                        key = d.get("nextKey")
                        if not key or not d.get("markets"):
                            break
                    mkts = [
                        m for m in mkts if m.get("gameTime") and t0 <= float(m["gameTime"]) <= t1
                    ]
                    if not mkts:
                        return out
                    games = await self._pm_games(
                        http, SX_LEAGUE_TO_PM_SERIES[label], t0 - 3600, t1 + 3600
                    )
                    sig = games_sig(games)
                    fresh_n = 0
                    for m in mkts:
                        seen.add(m["marketHash"])
                        mapped, cached = self._map(m, games, sig)
                        if cached:
                            self.reused += 1
                        else:
                            self.matched += 1
                            fresh_n += 1
                            if fresh_n % MATCH_YIELD_EVERY == 0:
                                await asyncio.sleep(0)  # let quotes/cancels run mid-match
                        for row in mapped:
                            out.append(
                                {
                                    **row,
                                    "league": label,
                                    "type": m["type"],
                                    "line": m.get("line"),
                                    "sportId": m.get("sportId"),
                                    "leagueId": lid,
                                    "gameTime": float(m["gameTime"]),
                                    # SX refuses in-play orders (BETTING_PAUSED) when False
                                    "liveEnabled": m.get("liveEnabled") is not False,
                                    "eventId": str(m.get("sportXeventId")),
                                    "teams": f"{m.get('teamOneName')} v {m.get('teamTwoName')}",
                                }
                            )
                except Exception as e:
                    failed.add(label)
                    self.errors += 1
                    print(f"catalog {label}: {type(e).__name__}: {e}", flush=True)
            return out

        parts = await asyncio.gather(*(one(lid, lb) for lid, lb in self.league_ids.items()))
        fresh = {(r["marketHash"], r["outcome_one"]): r for p in parts for r in p}
        # a failed league keeps its previous rows (an API error must not drop a live game)
        for k, r in self.rows.items():
            if r["league"] in failed and k not in fresh and r["gameTime"] >= t0:
                fresh[k] = r
        self.rows = fresh
        if not failed:  # drop markets that left the window (a failed league keeps its cache)
            for mh in [k for k in self.match_cache if k not in seen]:
                del self.match_cache[mh]
        self.last_ok = time.time()

    def events(self) -> set[str]:
        return {r["eventId"] for r in self.rows.values()}

    def tokens(self) -> set[str]:
        return {r[k] for r in self.rows.values() for k in ("token_x", "token_not_x")}


# ---------------------------------------------------------------- Polymarket
class PmBook:
    __slots__ = ("bids", "asks", "t_msg")

    def __init__(self) -> None:
        self.bids: dict[float, float] = {}
        self.asks: dict[float, float] = {}
        self.t_msg = 0.0

    def best(self) -> tuple[float | None, float | None, float | None, float | None]:
        bb = max(self.bids) if self.bids else None
        ba = min(self.asks) if self.asks else None
        return (
            bb,
            self.bids.get(bb) if bb is not None else None,
            ba,
            self.asks.get(ba) if ba is not None else None,
        )


NEW_SHARD_GRACE_S = 20.0


class PmBooks:
    def __init__(self, on_change: Callable[[str], None] | None = None) -> None:
        self.books: dict[str, PmBook] = {}
        self.tokens: set[str] = set()
        self.shards: list[list[str]] = []
        self.tasks: list[asyncio.Task] = []
        self.on_change = on_change
        self.connected: set[int] = set()
        self.last_msg = 0.0  # last book message (any token)
        self.shard_seen: dict[int, float] = {}  # shard -> last frame of any kind (PONG too)
        self.shard_born: dict[int, float] = {}  # shard -> when add() created it
        self.lag_ms: list[float] = []
        self.reconnects = 0

    def add(self, toks: set[str]) -> None:
        new = sorted(toks - self.tokens)
        if not new:
            return
        self.tokens |= set(new)
        for i in range(0, len(new), SHARD):
            self.shards.append(new[i : i + SHARD])
            idx = len(self.shards) - 1
            self.shard_born[idx] = time.time()
            self.tasks.append(asyncio.create_task(self._ws(idx)))

    def alive_age(self, now: float) -> float | None:
        """Age of the stalest shard's last frame; None if a shard is down or never heard.

        Book messages stop when nothing trades (overnight), but each shard's PONG answers our
        10 s PING, so this only goes stale when a connection really is dead. A shard the
        catalog just added gets NEW_SHARD_GRACE_S to make its first connection (12-03: each
        new shard flipped health and would cancel every open quote); its own tokens have no
        book until then, so nothing quotes on them."""
        if not self.shards:
            return 0.0
        ages = [0.0]
        for i in range(len(self.shards)):
            if i not in self.shard_seen:  # never connected yet
                if now - self.shard_born.get(i, 0.0) < NEW_SHARD_GRACE_S:
                    continue
                return None
            if i not in self.connected:
                return None
            ages.append(now - self.shard_seen[i])
        return max(ages)

    def on_msg(self, raw: str, t: float, idx: int | None = None) -> None:
        if idx is not None:
            self.shard_seen[idx] = t
        if raw in ("PONG", ""):
            return
        try:
            data = json.loads(raw)
        except ValueError:
            return
        self.last_msg = t
        touched: set[str] = set()
        for msg in data if isinstance(data, list) else [data]:
            kind = msg.get("event_type")
            if kind == "book":
                tok = msg.get("asset_id")
                b = self.books.setdefault(tok, PmBook())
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
                b.t_msg = t
                touched.add(tok)
            elif kind == "price_change":
                try:
                    self.lag_ms = (self.lag_ms + [t * 1000 - int(msg.get("timestamp"))])[-2000:]
                except (TypeError, ValueError):
                    pass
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
                    b.t_msg = t
                    touched.add(tok)
        if self.on_change:
            for tok in touched:
                self.on_change(tok)

    async def _ws(self, idx: int) -> None:
        assets = self.shards[idx]
        while True:
            try:
                async with websockets.connect(
                    WS_MARKET, max_size=None, ping_interval=None, open_timeout=20
                ) as ws:
                    await ws.send(json.dumps({"assets_ids": assets, "type": "market"}))
                    self.connected.add(idx)
                    self.shard_seen[idx] = time.time()

                    async def pinger():
                        while True:
                            await asyncio.sleep(10)
                            await ws.send("PING")

                    p = asyncio.create_task(pinger())
                    try:
                        async for raw in ws:
                            self.on_msg(
                                raw if isinstance(raw, str) else raw.decode(), time.time(), idx
                            )
                    finally:
                        p.cancel()
            except Exception as e:
                print(f"pm ws {idx}: {type(e).__name__}: {e}", flush=True)
            self.connected.discard(idx)
            self.reconnects += 1
            for tok in assets:  # stale after a drop; resubscribing re-sends snapshots
                self.books.pop(tok, None)
                if self.on_change:
                    self.on_change(tok)
            await asyncio.sleep(2)


# ---------------------------------------------------------------- SX books
class _CEv(ClientEventHandler):
    def __init__(self, owner, name: str) -> None:
        self.owner, self.name = owner, name

    async def on_connected(self, ctx: ConnectedContext) -> None:
        self.owner.connected = True

    async def on_disconnected(self, ctx: DisconnectedContext) -> None:
        self.owner.connected = False
        print(f"{self.name} disconnected: {ctx.code} {ctx.reason}", flush=True)


class _BookSub(SubscriptionEventHandler):
    def __init__(self, owner: SxBooks, ev: str) -> None:
        self.owner, self.ev = owner, ev

    async def on_subscribed(self, ctx: SubscribedContext) -> None:
        self.owner.subscribed.add(self.ev)
        if not ctx.recovered:
            self.owner.seed_q.put_nowait(self.ev)

    async def on_unsubscribed(self, ctx: UnsubscribedContext) -> None:
        self.owner.subscribed.discard(self.ev)

    async def on_publication(self, ctx: PublicationContext) -> None:
        self.owner.apply(ctx.pub.data)


class SxBooks:
    """SX books for the catalog's events (one Centrifugo client, <= 400 events)."""

    def __init__(
        self,
        http: httpx.AsyncClient,
        get_token: Callable[[], Awaitable[str]],
        on_change: Callable[[str], None] | None = None,
    ) -> None:
        self.http = http
        self.get_token = get_token
        self.on_change = on_change
        self.books: dict[str, SxBook] = {}
        self.t_pub: dict[str, float] = {}
        self.markets_of: dict[str, set[str]] = {}
        self.subs: dict[str, object] = {}
        self.subscribed: set[str] = set()
        self.seed_q: asyncio.Queue[str] = asyncio.Queue()
        self.client: Client | None = None
        self.connected = False
        self.enabled = True
        self.pubs = 0

    def apply(self, raw) -> None:
        data = raw if isinstance(raw, dict) else _json(raw)
        if not data or not data.get("marketHash"):
            return
        mh = data["marketHash"]
        b = self.books.setdefault(mh, SxBook(mh))
        if b.apply(data):
            self.pubs += 1
            self.t_pub[mh] = time.time()
            if self.on_change:
                self.on_change(mh)

    async def start(self) -> None:
        self.client = Client(
            WS_SX,
            events=_CEv(self, "sx books"),
            get_token=self.get_token,
            name="sx-live-books",
            max_reconnect_delay=10.0,
        )
        await self.client.connect()
        asyncio.create_task(self._seeder())

    async def sync(self, events: dict[str, set[str]]) -> None:
        """Subscribe to new events, drop finished ones. events: eventId -> marketHashes."""
        assert self.client is not None
        self.markets_of = events
        for ev in [e for e in self.subs if e not in events]:
            sub = self.subs.pop(ev)
            try:
                await sub.unsubscribe()
                self.client.remove_subscription(sub)
            except Exception:
                pass
            self.subscribed.discard(ev)
        for ev in [e for e in events if e not in self.subs][: max(0, 400 - len(self.subs))]:
            sub = self.client.new_subscription(
                f"orderbook_v3_event:{ev}", events=_BookSub(self, ev), recoverable=True
            )
            self.subs[ev] = sub
            await sub.subscribe()

    async def _seeder(self) -> None:
        while True:
            ev = await self.seed_q.get()
            for mh in list(self.markets_of.get(ev, ())):
                try:
                    r = await self.http.get(
                        f"{SX_BASE}/orderbook-v3/snapshot/market", params={"marketHash": mh}
                    )
                    if r.status_code == 429:
                        await asyncio.sleep(float(r.headers.get("Retry-After", "3")))
                        continue
                    r.raise_for_status()
                    self.apply(r.json()["data"])
                except Exception as e:
                    print(f"sx snapshot {mh[:10]}: {type(e).__name__}", flush=True)
                await asyncio.sleep(0.05)


def _json(raw):
    try:
        d = json.loads(raw)
        return d if isinstance(d, dict) else None
    except (TypeError, ValueError):
        return None


# ---------------------------------------------------------------- public tape
class Tape:
    """Polls the public taker tape; calls on_bet(row) once per new tradeId."""

    def __init__(self, on_bet: Callable[[dict], None], poll_s: float = 1.5) -> None:
        self.on_bet, self.poll_s = on_bet, poll_s
        self.seen: dict[str, None] = {}
        self.primed = False

    async def run(self, http: httpx.AsyncClient) -> None:
        while True:
            try:
                r = await http.get(f"{SX_BASE}/trades-v3/public", params={"perPage": 100})
                r.raise_for_status()
                rows = r.json()["data"]["trades"]
                for row in reversed(rows):
                    tid = row.get("tradeId")
                    if tid in self.seen:
                        continue
                    self.seen[tid] = None
                    if self.primed:
                        self.on_bet(row)
                while len(self.seen) > 20000:
                    self.seen.pop(next(iter(self.seen)))
                self.primed = True
            except Exception as e:
                print(f"tape: {type(e).__name__}: {e}", flush=True)
            await asyncio.sleep(self.poll_s)


__all__ = ["Catalog", "PmBooks", "SxBooks", "Tape", "UA"]
