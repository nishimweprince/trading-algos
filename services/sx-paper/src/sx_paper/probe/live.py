"""Live recorder for the maker-vs-taker probe. Read-only on both venues.

Records, with local receive time in UTC nanoseconds:
  sx_tape-*.jsonl.gz  every SX taker bet (public tape polled every --poll s)
  pm_top-*.jsonl.gz   Polymarket best bid/ask (+ sizes) per token: every price change,
                      size-only changes at most once a second; "k" is a tokens.jsonl id
  tokens.jsonl        short id -> Polymarket token id
  map-*.json          SX (marketHash, outcome) -> Polymarket token for every listed SX
                      market that maps; only these tokens are subscribed
  meta-*.json         SX /metadata/obv3 (betting delays) at each refresh
  fees-*.json         the account's SX fee schedule (/user/fees-v3), at start and daily,
                      when SX_API_KEY (read-only) is set

Covers SX markets in mapped leagues with game time in [now - back_h, now + ahead_h].
Run it on a VM, not a laptop: it is meant to cover several game days.
"""

from __future__ import annotations

import argparse
import asyncio
import gzip
import json
import os
import shutil
import socket
import time
from collections import deque
from pathlib import Path

import httpx
import websockets

from ..match import SOCCER, SX_LEAGUE_SPORT, SX_LEAGUE_TO_PM_SERIES, group_games, map_sx_market
from ..memory import collect_forever, rss_mb
from ..poly import GAMMA, UA, WS_MARKET, iso
from ..sx import BASE as SX_BASE
from ..sx import parse_ts
from .score import Params, Tally, score_bet
from .ui import PAGE

SHARD = 200  # assets per Polymarket WebSocket connection
HIST_NS = 180 * 1_000_000_000  # in-memory top-of-book history per token, for live scoring
SCORE_AFTER_S = 61.0  # score a bet once its 60 s markout exists
SIZE_EVERY_NS = 1_000_000_000  # size-only top-of-book changes are logged at most 1/s per token
MAP_KEEP_S = 24 * 3600  # keep mapping rows this long past back_h (late tape rows still map)


def compact_shards(
    shards: list[list[str]], live: set[str], min_live: float = 0.5
) -> tuple[list[int], list[str]]:
    """Shards to retire and the live tokens they still carry.

    A shard is retired once fewer than `min_live` of its tokens are still in the catalog
    (games that ended or left the window). Its live tokens go back into new shards.
    """
    retire, keep = [], []
    for i, sh in enumerate(shards):
        if not sh:
            continue
        alive = [t for t in sh if t in live]
        if len(alive) < min_live * len(sh):
            retire.append(i)
            keep += alive
    return retire, keep


def now_ns() -> int:
    return time.time_ns()


class Sink:
    """Hourly-rotated gzip JSONL writer (level 1: cheap CPU, ~5x smaller)."""

    def __init__(self, root: Path, name: str) -> None:
        self.root, self.name, self.hour, self.f = root, name, None, None

    def write(self, rec: dict) -> None:
        h = time.strftime("%Y%m%dT%H", time.gmtime())
        if h != self.hour:
            if self.f:
                self.f.close()
            self.f = gzip.open(self.root / f"{self.name}-{h}.jsonl.gz", "at", compresslevel=1)
            self.hour = h
        self.f.write(json.dumps(rec, separators=(",", ":")) + "\n")

    def flush(self) -> None:
        if self.f:
            self.f.flush()


class Book:
    __slots__ = ("bids", "asks", "top", "t_emit")

    def __init__(self) -> None:
        self.bids: dict[float, float] = {}
        self.asks: dict[float, float] = {}
        self.top: tuple | None = None
        self.t_emit = 0

    def best(self) -> tuple:
        bb = max(self.bids) if self.bids else None
        ba = min(self.asks) if self.asks else None
        return (
            bb,
            self.bids.get(bb) if bb is not None else None,
            ba,
            self.asks.get(ba) if ba is not None else None,
        )


class Recorder:
    def __init__(self, a: argparse.Namespace) -> None:
        self.a = a
        self.root = Path(a.out) / time.strftime("live-%Y%m%dT%H%MZ", time.gmtime())
        self.root.mkdir(parents=True, exist_ok=True)
        self.tape = Sink(self.root, "sx_tape")
        self.top = Sink(self.root, "pm_top")
        self.books: dict[str, Book] = {}
        self.tokens: set[str] = set()
        self.ws_tasks: dict[int, asyncio.Task] = {}
        self.shards: list[list[str]] = []
        self.seen: dict[str, None] = {}
        self.league_ids: dict[int, str] = {}
        self.tok_id: dict[str, int] = {}
        self.stats = {"sx_rows": 0, "pm_msgs": 0, "pm_tops": 0, "sx_errors": 0, "pm_reconnects": 0}
        self.mem: dict = {"rss_mb": rss_mb(), "gc_ms": None, "gc_freed": None, "retired": 0}
        # live scoring (same rule as the offline report; see score.py)
        self.params = Params(a.react_ms, a.theta, a.sx_maker_fee, 0.0, a.capture)
        self.tally = Tally(self.params)
        self.hist: dict[str, deque] = {}
        self.mapping: dict[tuple, dict] = {}
        self.meta: dict = {}
        self.recent: deque = deque(maxlen=200)
        self.lag = {False: deque(maxlen=500), True: deque(maxlen=500)}
        self.pm_lag_ms: deque = deque(maxlen=5000)  # local receive - Polymarket server timestamp
        self.counts = {"bets": 0, "mapped": 0, "scored": 0, "no_book": 0, "pending": 0}
        self.t_start = time.time()
        self.last = {"sx_ok": 0.0, "pm_msg": 0.0, "catalog": 0.0}
        self.connected: set[int] = set()
        self.n_markets = 0
        self.fees: dict | None = None

    # ---------- Polymarket catalog ----------
    async def _sx(self, http: httpx.AsyncClient, path: str, **params) -> dict:
        r = await http.get(
            f"{SX_BASE}{path}", params={k: v for k, v in params.items() if v is not None}
        )
        r.raise_for_status()
        return r.json()["data"]

    async def record_fees(self, http: httpx.AsyncClient) -> None:
        """Account fee schedule (GET /user/fees-v3, read-only key) into fees-*.json."""
        key = os.environ.get("SX_API_KEY")
        if not key:
            return
        try:
            r = await http.get(f"{SX_BASE}/user/fees-v3", headers={"x-sx-api-key": key})
            r.raise_for_status()
            self.fees = r.json()["data"]
            stamp = time.strftime("%Y%m%dT%H%M%S", time.gmtime())
            (self.root / f"fees-{stamp}.json").write_text(json.dumps(self.fees))
            print(f"sx fees: {self.fees}", flush=True)
        except Exception as e:
            print(f"sx fees: {type(e).__name__}", flush=True)  # never echo the key

    async def _pm_games(self, http: httpx.AsyncClient, sid: int, t0: float, t1: float) -> list:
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

    async def refresh_catalog(self, http: httpx.AsyncClient) -> None:
        t = time.time()
        t0, t1 = t - self.a.back_h * 3600, t + self.a.ahead_h * 3600
        if not self.league_ids:
            for lg in await self._sx(http, "/leagues"):
                want = SX_LEAGUE_SPORT.get(lg.get("label"), SOCCER)
                if lg.get("label") in SX_LEAGUE_TO_PM_SERIES and lg.get("sportId") == want:
                    self.league_ids[lg["leagueId"]] = lg["label"]
        sem = asyncio.Semaphore(6)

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
                    for m in mkts:
                        for row in map_sx_market(m, games):
                            out.append(
                                {
                                    **row,
                                    "league": label,
                                    "type": m["type"],
                                    "sportId": m.get("sportId"),
                                    "leagueId": lid,
                                    "gameTime": m["gameTime"],
                                    "eventId": m.get("sportXeventId"),
                                }
                            )
                except Exception as e:
                    print(f"catalog {label}: {type(e).__name__}: {e}", flush=True)
            return out

        parts = await asyncio.gather(*(one(lid, lb) for lid, lb in self.league_ids.items()))
        rows = [r for part in parts for r in part]
        stamp = time.strftime("%Y%m%dT%H%M%S", time.gmtime())
        (self.root / f"map-{stamp}.json").write_text(json.dumps(rows))
        for r in rows:
            self.mapping[(r["marketHash"], r["outcome_one"])] = r
        old = t - (self.a.back_h * 3600 + MAP_KEEP_S)
        for k in [k for k, r in self.mapping.items() if float(r["gameTime"]) < old]:
            del self.mapping[k]
        self.n_markets = len({r["marketHash"] for r in rows})
        self.last["catalog"] = time.time()
        try:
            meta = await self._sx(http, "/metadata/obv3")
            self.meta = meta
            (self.root / f"meta-{stamp}.json").write_text(json.dumps(meta))
        except Exception as e:
            print(f"sx metadata: {e}", flush=True)
        toks = {r[k] for r in rows for k in ("token_x", "token_not_x")}
        if rows:  # an empty catalog (API outage) must not unsubscribe everything
            retire, _ = compact_shards(self.shards, toks)
            for idx in retire:
                task = self.ws_tasks.pop(idx, None)
                if task:
                    task.cancel()
                self.connected.discard(idx)
                for tok in self.shards[idx]:
                    self.books.pop(tok, None)
                    if tok not in toks:
                        self.hist.pop(tok, None)
                self.shards[idx] = []
            self.mem["retired"] += len(retire)
        self.tokens = {tok for sh in self.shards for tok in sh}
        added = toks - self.tokens
        self.tokens |= toks
        # Short ids keep pm_top small. A one-off small write; blocking is fine here.
        with open(self.root / "tokens.jsonl", "a") as f:  # noqa: ASYNC230
            for tok in sorted(added):
                if tok in self.tok_id:  # re-subscribed after its shard was retired
                    continue
                self.tok_id[tok] = len(self.tok_id)
                f.write(json.dumps({"i": self.tok_id[tok], "k": tok}) + "\n")
        n_mk = len({r["marketHash"] for r in rows})
        print(
            f"catalog: {n_mk} SX markets mapped, {len(toks)} PM tokens ({len(added)} new)",
            flush=True,
        )
        if added:
            # New tokens go into new shards; existing connections keep running.
            new = sorted(added)
            for i in range(0, len(new), SHARD):
                self.shards.append(new[i : i + SHARD])
                idx = len(self.shards) - 1
                self.ws_tasks[idx] = asyncio.create_task(self.pm_ws(idx))

    # ---------- Polymarket WebSocket ----------
    def _emit(self, tok: str, t_ns: int, srv_ms) -> None:
        b = self.books.get(tok)
        if not b:
            return
        top = b.best()
        if top == b.top:
            return
        price_moved = b.top is None or top[0] != b.top[0] or top[2] != b.top[2]
        if price_moved or t_ns - b.t_emit >= SIZE_EVERY_NS:
            b.top, b.t_emit = top, t_ns
            self.stats["pm_tops"] += 1
            self.top.write(
                {
                    "t": t_ns,
                    "s": srv_ms,
                    "k": self.tok_id.get(tok, tok),
                    "bb": top[0],
                    "bs": top[1],
                    "ba": top[2],
                    "as": top[3],
                }
            )
            dq = self.hist.get(tok)
            if dq is None:
                dq = self.hist[tok] = deque()
            dq.append((t_ns, top[0], top[2], top[1], top[3]))
            cutoff = t_ns - HIST_NS
            while len(dq) > 1 and dq[1][0] < cutoff:  # keep the last state before the window
                dq.popleft()

    def on_pm(self, raw: str, t_ns: int) -> None:
        if raw in ("PONG", ""):
            return
        try:
            data = json.loads(raw)
        except ValueError:
            return
        self.last["pm_msg"] = time.time()
        for msg in data if isinstance(data, list) else [data]:
            self.stats["pm_msgs"] += 1
            kind = msg.get("event_type")
            srv = msg.get("timestamp")
            if kind == "price_change":  # snapshots carry the book's last-update time, not send time
                try:
                    self.pm_lag_ms.append(t_ns / 1e6 - int(srv))
                except (TypeError, ValueError):
                    pass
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
                self._emit(tok, t_ns, srv)
            elif kind == "price_change":
                touched = set()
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
                    touched.add(tok)
                for tok in touched:
                    self._emit(tok, t_ns, srv)

    async def pm_ws(self, idx: int) -> None:
        assets = self.shards[idx]
        while True:
            try:
                async with websockets.connect(
                    WS_MARKET, max_size=None, ping_interval=None, open_timeout=20
                ) as ws:
                    await ws.send(json.dumps({"assets_ids": assets, "type": "market"}))
                    self.connected.add(idx)

                    async def pinger():
                        while True:
                            await asyncio.sleep(10)
                            await ws.send("PING")

                    p = asyncio.create_task(pinger())
                    try:
                        async for raw in ws:
                            self.on_pm(raw if isinstance(raw, str) else raw.decode(), now_ns())
                    finally:
                        p.cancel()
            except Exception as e:
                print(f"pm ws shard {idx}: {type(e).__name__}: {e}", flush=True)
            self.connected.discard(idx)
            self.stats["pm_reconnects"] += 1
            # Books are stale after a drop; a fresh subscription re-sends snapshots.
            for tok in assets:
                self.books.pop(tok, None)
            await asyncio.sleep(2)

    # ---------- SX tape ----------
    async def sx_poll(self, http: httpx.AsyncClient) -> None:
        while True:
            t_req = now_ns()
            try:
                rows, key = [], None
                for _ in range(5):  # follow pages until a seen tradeId (bursts > 100 rows)
                    params = {"perPage": 100}
                    if key:
                        params["nextKey"] = key
                    r = await http.get(f"{SX_BASE}/trades-v3/public", params=params)
                    r.raise_for_status()
                    d = r.json()["data"]
                    page = d["trades"]
                    rows += page
                    key = d.get("nextKey")
                    if not key or any(x["tradeId"] in self.seen for x in page) or not self.seen:
                        break
                t_rx = now_ns()
                for row in reversed(rows):
                    tid = row["tradeId"]
                    if tid in self.seen:
                        continue
                    self.seen[tid] = None
                    self.stats["sx_rows"] += 1
                    self.tape.write({"t_req": t_req, "t_rx": t_rx, **row})
                    self._on_bet(row, t_rx)
                self.last["sx_ok"] = time.time()
                while len(self.seen) > 20000:
                    self.seen.pop(next(iter(self.seen)))
            except Exception as e:
                self.stats["sx_errors"] += 1
                print(f"sx poll: {type(e).__name__}: {e}", flush=True)
            await asyncio.sleep(self.a.poll)

    # ---------- live scoring ----------
    def _top(self, tok: str, ts: float) -> tuple | None:
        dq = self.hist.get(tok)
        if not dq:
            return None
        t_ns = ts * 1e9
        for r in reversed(dq):
            if r[0] <= t_ns:
                if ts - r[0] / 1e9 > 600 or r[1] is None or r[2] is None:
                    return None
                return r
        return None

    def _on_bet(self, row: dict, t_rx: int) -> None:
        if row.get("isParlay") or "gameTime" not in row:
            return
        bt = parse_ts(row["betTime"])
        if bt < self.t_start + 10:  # backlog from before books were subscribed
            return
        live = bt >= parse_ts(row["gameTime"])
        self.counts["bets"] += 1
        self.lag[live].append(t_rx / 1e9 - bt)
        m = self.mapping.get((row["marketHash"], row["isBettingOutcomeOne"]))
        if not m:
            return
        self.counts["mapped"] += 1
        self.counts["pending"] += 1
        wait = max(0.0, bt + SCORE_AFTER_S - time.time())
        asyncio.get_running_loop().call_later(wait, self._score, row, m, bt, live)

    def _score(self, row: dict, m: dict, bt: float, live: bool) -> None:
        self.counts["pending"] -= 1
        rec = score_bet(row, m, self.meta, self._top, self.params, bt, live)
        if not rec:
            self.counts["no_book"] += 1
            return
        self.counts["scored"] += 1
        self.tally.add(rec)
        self.recent.appendleft(rec)

    def status(self) -> dict:
        now = time.time()
        du = shutil.disk_usage(self.root)

        def med(xs):
            xs = sorted(xs)
            return xs[len(xs) // 2] if xs else None

        return {
            "now": now,
            "started": self.t_start,
            "build": os.environ.get("SXP_BUILD", "dev"),
            "run_dir": str(self.root),
            "params": self.params.__dict__,
            "fees": self.fees,
            "venues_port": self.a.venues_port,
            "health": {
                "sx_poll_age_s": now - self.last["sx_ok"] if self.last["sx_ok"] else None,
                "pm_msg_age_s": now - self.last["pm_msg"] if self.last["pm_msg"] else None,
                "catalog_age_s": now - self.last["catalog"] if self.last["catalog"] else None,
                "shards_up": len(self.connected),
                "shards": sum(1 for sh in self.shards if sh),
                "shards_retired": self.mem["retired"],
                "rss_mb": rss_mb(),
                "gc_ms": self.mem["gc_ms"],
                "gc_freed": self.mem["gc_freed"],
                "books": len(self.books),
                "tokens": len(self.tokens),
                "sx_markets_mapped": self.n_markets,
                "disk_free_gb": du.free / 1e9,
                "tape_lag_pre_s": med(self.lag[False]),
                "tape_lag_live_s": med(self.lag[True]),
                "pm_lag_ms_p50": med(self.pm_lag_ms),
                "pm_lag_ms_p99": sorted(self.pm_lag_ms)[int(0.99 * (len(self.pm_lag_ms) - 1))]
                if self.pm_lag_ms
                else None,
            },
            "stats": self.stats,
            "counts": self.counts,
            "gate": self.tally.gate(),
            "groups": self.tally.groups(),
            "recent": list(self.recent)[:60],
            "host": socket.gethostname(),
            "now_ms": now * 1000,
            "today": self.tally.today(now),
            "totals": self.tally.totals(),
            "series": self.tally.series,
            "leagues": self.tally.leagues(),
            "markouts": self.tally.markouts(),
            "taker": self.tally.taker(),
            "reasons": {
                "unmapped": self.counts["bets"] - self.counts["mapped"],
                "no_book": self.counts["no_book"],
                "cancelled": self.counts["scored"] - self.tally.gate()["quote_up"],
                "quote_up": self.tally.gate()["quote_up"],
                "pending": self.counts["pending"],
            },
        }

    async def _venues(self) -> dict | None:
        """The venues service's summary (127.0.0.1:VENUES_PORT), or None if it is down."""
        try:
            r, w = await asyncio.wait_for(
                asyncio.open_connection("127.0.0.1", self.a.venues_port), 1.0
            )
            w.write(b"GET /api/summary HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            await w.drain()
            raw = await asyncio.wait_for(r.read(), 2.0)
            w.close()
            return json.loads(raw.split(b"\r\n\r\n", 1)[1])
        except Exception:
            return None

    async def _http(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        try:
            line = (await asyncio.wait_for(reader.readline(), 5)).decode(errors="replace")
            while (await asyncio.wait_for(reader.readline(), 5)) not in (b"\r\n", b"\n", b""):
                pass
            path = line.split(" ")[1] if " " in line else "/"
            if path.startswith("/api/status") or path.startswith("/api/summary"):
                body = json.dumps(self.status(), default=str).encode()
                ctype = "application/json"
            elif path.startswith("/api/venues"):
                body = json.dumps(await self._venues(), default=str).encode()
                ctype = "application/json"
            elif path in ("/", "/index.html"):
                body, ctype = PAGE.encode(), "text/html; charset=utf-8"
            else:
                body, ctype = b"not found", "text/plain"
            code = "200 OK" if body != b"not found" else "404 Not Found"
            writer.write(
                f"HTTP/1.1 {code}\r\nContent-Type: {ctype}\r\nContent-Length: {len(body)}\r\n"
                f"Cache-Control: no-store\r\nConnection: close\r\n\r\n".encode()
                + body
            )
            await writer.drain()
        except Exception:
            pass
        finally:
            writer.close()

    async def run(self) -> None:
        print(f"recording to {self.root}", flush=True)
        if self.a.ui_port:
            await asyncio.start_server(self._http, self.a.ui_host, self.a.ui_port)
            print(f"ui on http://{self.a.ui_host}:{self.a.ui_port}", flush=True)
        async with httpx.AsyncClient(headers=UA, timeout=30) as http:
            await self.record_fees(http)
            await self.refresh_catalog(http)
            asyncio.create_task(self.sx_poll(http))
            asyncio.create_task(collect_forever(self.mem))
            t_end = time.time() + self.a.minutes * 60 if self.a.minutes else None
            last_cat = time.time()
            while t_end is None or time.time() < t_end:
                await asyncio.sleep(30)
                self.tape.flush()
                self.top.flush()
                print(
                    f"{time.strftime('%H:%M:%S', time.gmtime())} {self.stats} books={len(self.books)}"
                    f" rss_mb={rss_mb() or 0:.0f} gc_ms={self.mem['gc_ms']}",
                    flush=True,
                )
                if time.time() - last_cat > self.a.refresh_min * 60:
                    last_cat = time.time()
                    await self.refresh_catalog(http)
                    if time.gmtime().tm_hour == 0 and time.gmtime().tm_min < self.a.refresh_min:
                        await self.record_fees(http)  # once a day, for the gate-day check
        self.tape.flush()
        self.top.flush()


def main() -> None:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("--out", default=os.environ.get("SXP_DATA", "data") + "/probe")
    ap.add_argument(
        "--minutes", type=float, default=0, help="stop after N minutes (0 = run forever)"
    )
    ap.add_argument("--poll", type=float, default=1.5, help="SX tape poll interval, s")
    ap.add_argument(
        "--back-h", type=float, default=4.0, help="include games that started up to N h ago"
    )
    ap.add_argument("--ahead-h", type=float, default=6.0, help="include games starting within N h")
    ap.add_argument("--refresh-min", type=float, default=15.0, help="catalog refresh interval")
    ap.add_argument("--ui-host", default="127.0.0.1", help="status page bind address")
    ap.add_argument("--ui-port", type=int, default=0, help="status page port (0 = off)")
    ap.add_argument("--venues-port", type=int, default=8099, help="sx-paper-venues API (proxied)")
    # Live scoring uses the PRE-REGISTERED parameters (PLAN.md §2.3) unless overridden.
    ap.add_argument("--react-ms", type=float, default=250.0)
    ap.add_argument("--theta", type=float, default=0.005)
    ap.add_argument("--sx-maker-fee", type=float, default=0.0)
    ap.add_argument("--capture", type=float, default=0.25)
    asyncio.run(Recorder(ap.parse_args()).run())


if __name__ == "__main__":
    main()
