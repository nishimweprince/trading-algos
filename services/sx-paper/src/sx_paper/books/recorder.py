"""SX Bet order book recorder. Read-only: needs a read-only SX_API_KEY, places nothing.

Subscribes to `orderbook_v3_event:{eventId}` for every SX event in the probe's leagues
with game time in [now - back_h, now + ahead_h], over Centrifugo
(wss://realtime.sx.bet/connection/websocket, token from GET /user/realtime-token-v3/api-key).
Rules from docs.sx.bet (realtime-initialization, realtime-reliability, book-versioning):

- every publication is the FULL book of one market, in the maker frame;
- apply only if `version` is greater than the one held (plain string compare);
- subscribe first; if the subscription was not recovered, seed every market of the
  event from GET /orderbook-v3/snapshot/market;
- at most 512 subscriptions per connection (we use 400 and open more clients).

Records, with local receive time in UTC nanoseconds:
  sx_book-*.jsonl.gz  one row per publication ("k": "p") or REST seed ("k": "s"):
                      ev, mh, v (version), ok (version was newer, i.e. applied),
                      pt (server publishedAt tag), and EITHER
                        o1/o2 = full levels [[maker prob, USDC, newestMs], ...] best first
                      OR (publications after the market's keyframe in this hourly file)
                        d1/d2 = changed levels only; USDC 0 means the level is gone.
                      Every hourly file starts each market with a full row, so a file
                      replays on its own (`replay_levels`). Delta rows halve the volume:
                      ~330 publications/s on a Sunday, ~1.8 GB/day at gzip level 1.
  catalog-*.json      events -> league, game time, markets (type, line, outcome names)

This is the data for queue position and capture (PLAN.md M1/M5): what rested on SX at the
tape price before each fill, and how much of it the fill consumed. It runs beside the M0
probe as its own unit and never touches the probe's process or files.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import shutil
import socket
import time
from collections import deque
from pathlib import Path

import httpx
from centrifuge import (
    Client,
    ClientEventHandler,
    ConnectedContext,
    DisconnectedContext,
    PublicationContext,
    SubscribedContext,
    SubscriptionEventHandler,
    UnauthorizedError,
    UnsubscribedContext,
)

from ..match import SOCCER, SX_LEAGUE_SPORT, SX_LEAGUE_TO_PM_SERIES
from ..memory import collect_forever, rss_mb
from ..poly import UA
from ..probe.live import Sink
from ..sx import BASE as SX_BASE

WS_URL = "wss://realtime.sx.bet/connection/websocket"
SUBS_PER_CLIENT = 400  # docs limit 512
SEED_CONCURRENCY = 6
SEED_GAP_S = 0.05  # <= ~120 snapshot requests/s across workers; budget is 27,500 / 300 s


def levels(rows) -> list[list]:
    """[[maker implied prob, USDC at the level, newestOrderCreatedAtMs]] best first."""
    out = []
    for r in rows or []:
        out.append(
            [
                round(int(r["percentageOdds"]) / 1e20, 6),
                round(int(r.get("size", r.get("totalSize", 0))) / 1e6, 2),
                r.get("newestOrderCreatedAtMs"),
            ]
        )
    return out


class Versions:
    """Latest applied book version per market (docs: greater as plain strings)."""

    def __init__(self) -> None:
        self.v: dict[str, str] = {}

    def apply(self, mh: str, version: str) -> bool:
        cur = self.v.get(mh)
        if cur is not None and not version > cur:
            return False
        self.v[mh] = version
        return True

    def drop(self, mhs) -> None:
        for mh in mhs:
            self.v.pop(mh, None)


def book_row(kind: str, ev: str, data: dict, ok: bool, t_ns: int, tags: dict | None) -> dict:
    return {
        "t": t_ns,
        "k": kind,
        "ev": ev,
        "mh": data.get("marketHash"),
        "v": data.get("version"),
        "ok": ok,
        "pt": (tags or {}).get("publishedAt"),
        "o1": levels(data.get("outcomeOne")),
        "o2": levels(data.get("outcomeTwo")),
    }


def level_delta(prev: list[list], cur: list[list]) -> list[list]:
    """Levels of `cur` that differ from `prev`, plus [p, 0, None] for levels that left."""
    pa = {x[0]: x for x in prev}
    pb = {x[0]: x for x in cur}
    return [x for p, x in pb.items() if pa.get(p) != x] + [[p, 0, None] for p in pa if p not in pb]


def apply_delta(levels_: list[list], delta: list[list]) -> list[list]:
    """Inverse of level_delta (sorted best first: highest maker prob first)."""
    book = {x[0]: x for x in levels_}
    for x in delta:
        if x[1] == 0:
            book.pop(x[0], None)
        else:
            book[x[0]] = x
    return sorted(book.values(), key=lambda x: -x[0])


def replay_levels(rows):
    """Yield (row, o1, o2) with full levels for every row of one sx_book file, in order."""
    state: dict[str, tuple[list, list]] = {}
    for r in rows:
        if "o1" in r:
            o1, o2 = r["o1"], r["o2"]
        else:
            p1, p2 = state.get(r["mh"], ([], []))
            o1, o2 = apply_delta(p1, r["d1"]), apply_delta(p2, r["d2"])
        if r.get("ok", True):
            state[r["mh"]] = (o1, o2)
        yield r, o1, o2


class DeltaWriter:
    """Turns full rows into delta rows against the last APPLIED book of each market.

    Stale rows (version not newer) are written in full and do not move the state. The
    first row of each market in each hourly file is a full keyframe.
    """

    def __init__(self) -> None:
        self.last: dict[str, tuple[list, list]] = {}
        self.keyed: set[str] = set()
        self.hour: str | None = None

    def encode(self, row: dict, hour: str) -> dict:
        if hour != self.hour:
            self.hour, self.keyed = hour, set()
        mh = row["mh"]
        out = row
        if row["ok"] and row["k"] == "p" and mh in self.keyed and mh in self.last:
            p1, p2 = self.last[mh]
            out = {k: v for k, v in row.items() if k not in ("o1", "o2")}
            out["d1"] = level_delta(p1, row["o1"])
            out["d2"] = level_delta(p2, row["o2"])
        if row["ok"]:
            self.last[mh] = (row["o1"], row["o2"])
            if "o1" in out:
                self.keyed.add(mh)
        return out

    def drop(self, mhs) -> None:
        for mh in mhs:
            self.last.pop(mh, None)
            self.keyed.discard(mh)


def as_dict(data) -> dict | None:
    if isinstance(data, dict):
        return data
    if isinstance(data, (bytes, bytearray, str)):
        try:
            d = json.loads(data)
            return d if isinstance(d, dict) else None
        except ValueError:
            return None
    return None


def merge_catalog(fetched: dict, failed: set[str], prev: dict) -> dict:
    """The new event set: what the leagues returned, plus the previous events of leagues
    whose request failed (an API error must not unsubscribe a live game). A league that
    answered with nothing in the window drops its events, so an empty night unsubscribes
    everything instead of keeping the last game forever (fixed 2026-11-30)."""
    out = dict(fetched)
    for ev, e in prev.items():
        if e["league"] in failed and ev not in out:
            out[ev] = e
    return out


class _ClientEvents(ClientEventHandler):
    def __init__(self, rec: Recorder, idx: int) -> None:
        self.rec, self.idx = rec, idx

    async def on_connected(self, ctx: ConnectedContext) -> None:
        self.rec.connected.add(self.idx)
        self.rec.stats["connects"] += 1

    async def on_disconnected(self, ctx: DisconnectedContext) -> None:
        self.rec.connected.discard(self.idx)
        self.rec.stats["disconnects"] += 1
        print(f"client {self.idx} disconnected: {ctx.code} {ctx.reason}", flush=True)


class _SubEvents(SubscriptionEventHandler):
    def __init__(self, rec: Recorder, ev: str) -> None:
        self.rec, self.ev = rec, ev

    async def on_subscribed(self, ctx: SubscribedContext) -> None:
        self.rec.subscribed.add(self.ev)
        if ctx.recovered:
            self.rec.stats["recovered"] += 1
        else:  # fresh subscribe, or recovery lost: seed from REST
            self.rec.seed_q.put_nowait(self.ev)

    async def on_unsubscribed(self, ctx: UnsubscribedContext) -> None:
        self.rec.subscribed.discard(self.ev)

    async def on_publication(self, ctx: PublicationContext) -> None:
        self.rec.on_book("p", self.ev, ctx.pub.data, ctx.pub.tags)


class Recorder:
    def __init__(self, a: argparse.Namespace) -> None:
        self.a = a
        self.key = os.environ.get("SX_API_KEY", "")
        self.root = Path(a.out) / time.strftime("live-%Y%m%dT%H%MZ", time.gmtime())
        self.root.mkdir(parents=True, exist_ok=True)
        self.sink = Sink(self.root, "sx_book")
        self.events: dict[str, dict] = {}  # eventId -> {league, gameTime, markets}
        self.subs: dict[str, tuple[int, object]] = {}  # eventId -> (client idx, Subscription)
        self.clients: list[Client] = []
        self.load: list[int] = []
        self.connected: set[int] = set()
        self.subscribed: set[str] = set()
        self.versions = Versions()
        self.delta = DeltaWriter()
        self.paused_disk = False
        self.seed_q: asyncio.Queue[str] = asyncio.Queue()
        self.league_ids: dict[int, str] = {}
        self.stats = {
            "pubs": 0,
            "pubs_stale": 0,
            "pubs_bad": 0,
            "snaps": 0,
            "snap_errors": 0,
            "recovered": 0,
            "connects": 0,
            "disconnects": 0,
            "token_fetches": 0,
            "token_errors": 0,
        }
        self.mem: dict = {"rss_mb": rss_mb(), "gc_ms": None, "gc_freed": None}
        self.rate: deque = deque(maxlen=40)  # (t, pubs) samples every 30 s
        self.t_start = time.time()
        self.last = {"pub": 0.0, "catalog": 0.0}
        self.http: httpx.AsyncClient | None = None

    # ---------- auth ----------
    async def get_token(self) -> str:
        assert self.http is not None
        r = await self.http.get(
            f"{SX_BASE}/user/realtime-token-v3/api-key", headers={"x-sx-api-key": self.key}
        )
        self.stats["token_fetches"] += 1
        if r.status_code in (401, 403):
            self.stats["token_errors"] += 1
            raise UnauthorizedError()
        r.raise_for_status()
        return r.json()["token"]

    # ---------- catalog ----------
    async def _sx(self, path: str, **params) -> dict:
        assert self.http is not None
        r = await self.http.get(
            f"{SX_BASE}{path}", params={k: v for k, v in params.items() if v is not None}
        )
        r.raise_for_status()
        return r.json()["data"]

    async def refresh_catalog(self) -> None:
        t = time.time()
        t0, t1 = t - self.a.back_h * 3600, t + self.a.ahead_h * 3600
        if not self.league_ids:
            for lg in await self._sx("/leagues"):
                want = SX_LEAGUE_SPORT.get(lg.get("label"), SOCCER)
                if lg.get("label") in SX_LEAGUE_TO_PM_SERIES and lg.get("sportId") == want:
                    self.league_ids[lg["leagueId"]] = lg["label"]
        events: dict[str, dict] = {}
        failed: set[str] = set()
        for lid, label in self.league_ids.items():
            try:
                key = None
                while True:
                    d = await self._sx(
                        "/markets/active", leagueId=lid, pageSize=100, paginationKey=key
                    )
                    for m in d.get("markets", []):
                        gt = m.get("gameTime")
                        ev = m.get("sportXeventId")
                        if not gt or not ev or not (t0 <= float(gt) <= t1):
                            continue
                        e = events.setdefault(ev, {"league": label, "gameTime": gt, "markets": {}})
                        e["markets"][m["marketHash"]] = {
                            "type": m.get("type"),
                            "line": m.get("line"),
                            "one": m.get("outcomeOneName"),
                            "two": m.get("outcomeTwoName"),
                        }
                    key = d.get("nextKey")
                    if not key or not d.get("markets"):
                        break
            except Exception as e:
                failed.add(label)
                print(f"catalog {label}: {type(e).__name__}: {e}", flush=True)
        events = merge_catalog(events, failed, self.events)
        stamp = time.strftime("%Y%m%dT%H%M%S", time.gmtime())
        (self.root / f"catalog-{stamp}.json").write_text(json.dumps(events))
        gone = [ev for ev in self.events if ev not in events]
        new = [ev for ev in events if ev not in self.subs]
        for ev in gone:
            await self._unsubscribe(ev)
        self.events = events
        for ev in new:
            await self._subscribe(ev)
        self.last["catalog"] = time.time()
        n_mk = sum(len(e["markets"]) for e in events.values())
        print(
            f"catalog: {len(events)} events, {n_mk} markets (+{len(new)} -{len(gone)})"
            f"{f', {len(failed)} leagues failed (kept)' if failed else ''}",
            flush=True,
        )

    # ---------- subscriptions ----------
    async def _client_with_room(self) -> int:
        for i, n in enumerate(self.load):
            if n < SUBS_PER_CLIENT:
                return i
        idx = len(self.clients)
        c = Client(
            WS_URL,
            events=_ClientEvents(self, idx),
            get_token=self.get_token,
            name="sx-paper-books",
            max_reconnect_delay=30.0,
        )
        self.clients.append(c)
        self.load.append(0)
        await c.connect()
        return idx

    async def _subscribe(self, ev: str) -> None:
        idx = await self._client_with_room()
        sub = self.clients[idx].new_subscription(
            f"orderbook_v3_event:{ev}", events=_SubEvents(self, ev), recoverable=True
        )
        self.subs[ev] = (idx, sub)
        self.load[idx] += 1
        await sub.subscribe()

    async def _unsubscribe(self, ev: str) -> None:
        idx, sub = self.subs.pop(ev, (None, None))
        if sub is None:
            return
        try:
            await sub.unsubscribe()
        except Exception as e:
            print(f"unsubscribe {ev}: {type(e).__name__}", flush=True)
        self.clients[idx].remove_subscription(sub)
        self.load[idx] -= 1
        self.subscribed.discard(ev)
        self.versions.drop(self.events.get(ev, {}).get("markets", {}))
        self.delta.drop(self.events.get(ev, {}).get("markets", {}))

    # ---------- books ----------
    def on_book(self, kind: str, ev: str, raw, tags) -> None:
        data = as_dict(raw)
        if not data or not data.get("marketHash") or data.get("version") is None:
            self.stats["pubs_bad"] += 1
            return
        t_ns = time.time_ns()
        ok = self.versions.apply(data["marketHash"], str(data["version"]))
        if kind == "p":
            self.stats["pubs"] += 1
            self.last["pub"] = time.time()
            if not ok:
                self.stats["pubs_stale"] += 1
        else:
            self.stats["snaps"] += 1
        if self.paused_disk:
            return
        row = book_row(kind, ev, data, ok, t_ns, tags)
        self.sink.write(self.delta.encode(row, time.strftime("%Y%m%dT%H", time.gmtime())))

    async def seed_worker(self) -> None:
        assert self.http is not None
        while True:
            ev = await self.seed_q.get()
            for mh in list(self.events.get(ev, {}).get("markets", {})):
                try:
                    r = await self.http.get(
                        f"{SX_BASE}/orderbook-v3/snapshot/market",
                        params={"marketHash": mh},
                        headers={"x-sx-api-key": self.key},
                    )
                    if r.status_code == 429:
                        await asyncio.sleep(float(r.headers.get("Retry-After", "5")))
                        self.stats["snap_errors"] += 1
                        continue
                    r.raise_for_status()
                    self.on_book("s", ev, r.json()["data"], None)
                except Exception as e:
                    self.stats["snap_errors"] += 1
                    print(f"snapshot {mh[:10]}: {type(e).__name__}", flush=True)
                await asyncio.sleep(SEED_GAP_S)

    # ---------- status ----------
    def status(self) -> dict:
        now = time.time()
        du = shutil.disk_usage(self.root)
        per_min = None
        if len(self.rate) >= 2:
            (ta, pa), (tb, pb) = self.rate[0], self.rate[-1]
            per_min = (pb - pa) / (tb - ta) * 60 if tb > ta else None
        return {
            "now": now,
            "started": self.t_start,
            "build": os.environ.get("SXP_BUILD", "dev"),
            "run_dir": str(self.root),
            "host": socket.gethostname(),
            "health": {
                "clients": len(self.clients),
                "clients_up": len(self.connected),
                "events": len(self.events),
                "markets": sum(len(e["markets"]) for e in self.events.values()),
                "subscribed": len(self.subscribed),
                "seed_queue": self.seed_q.qsize(),
                "pub_age_s": now - self.last["pub"] if self.last["pub"] else None,
                "catalog_age_s": now - self.last["catalog"] if self.last["catalog"] else None,
                "pubs_per_min": per_min,
                "rss_mb": rss_mb(),
                "gc_ms": self.mem["gc_ms"],
                "disk_free_gb": du.free / 1e9,
                "writes_paused": self.paused_disk,
            },
            "stats": self.stats,
        }

    async def _http_server(self, reader, writer) -> None:
        try:
            line = (await asyncio.wait_for(reader.readline(), 5)).decode(errors="replace")
            while (await asyncio.wait_for(reader.readline(), 5)) not in (b"\r\n", b"\n", b""):
                pass
            path = line.split(" ")[1] if " " in line else "/"
            if path.startswith("/api/status"):
                body, ctype = json.dumps(self.status(), default=str).encode(), "application/json"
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
        if not self.key:
            raise SystemExit("SX_API_KEY is not set (read-only key, /etc/sx-paper.env)")
        print(f"recording to {self.root}", flush=True)
        if self.a.ui_port:
            await asyncio.start_server(self._http_server, self.a.ui_host, self.a.ui_port)
            print(f"ui on http://{self.a.ui_host}:{self.a.ui_port}", flush=True)
        async with httpx.AsyncClient(headers=UA, timeout=30) as http:
            self.http = http
            for _ in range(SEED_CONCURRENCY):
                asyncio.create_task(self.seed_worker())
            asyncio.create_task(collect_forever(self.mem))
            await self.refresh_catalog()
            t_end = time.time() + self.a.minutes * 60 if self.a.minutes else None
            last_cat = time.time()
            while t_end is None or time.time() < t_end:
                await asyncio.sleep(30)
                self.sink.flush()
                self.rate.append((time.time(), self.stats["pubs"]))
                free = shutil.disk_usage(self.root).free / 1e9
                if free < self.a.min_free_gb and not self.paused_disk:
                    print(
                        f"disk free {free:.1f} GB < {self.a.min_free_gb}: writes paused", flush=True
                    )
                self.paused_disk = free < self.a.min_free_gb
                h = self.status()["health"]
                print(
                    f"{time.strftime('%H:%M:%S', time.gmtime())} {self.stats}"
                    f" subscribed={h['subscribed']}/{h['events']} clients_up={h['clients_up']}"
                    f" seed_q={h['seed_queue']} rss_mb={h['rss_mb'] or 0:.0f}",
                    flush=True,
                )
                if time.time() - last_cat > self.a.refresh_min * 60:
                    last_cat = time.time()
                    await self.refresh_catalog()
            for c in self.clients:
                await c.disconnect()
        self.sink.flush()


PAGE = """<!doctype html><html><head><meta charset="utf-8"><meta name="viewport"
content="width=device-width,initial-scale=1"><title>SX order books</title>
<style>body{font:14px/1.45 system-ui,sans-serif;margin:24px;max-width:860px;color:#1d1d1f}
@media(prefers-color-scheme:dark){body{background:#111;color:#e8e8e8}}
h1{font-size:20px}table{border-collapse:collapse;width:100%}td{padding:4px 8px;
border-bottom:1px solid #8883}td:first-child{color:#888;width:40%}.bad{color:#d33}.good{color:#2a2}
</style></head><body><h1>SX order book recorder</h1><p id="sub"></p><table id="t"></table>
<script>
const f=(x,d=0)=>x==null?"—":Number(x).toFixed(d);
async function tick(){const s=await (await fetch("api/status")).json();const h=s.health,st=s.stats;
document.getElementById("sub").textContent=`${s.build} · ${s.run_dir} · started ${new Date(s.started*1000).toISOString().slice(0,16)}Z`;
const rows=[["Clients up",`${h.clients_up} / ${h.clients}`,h.clients_up===h.clients?"good":"bad"],
["Events subscribed",`${h.subscribed} / ${h.events} (${h.markets} markets)`,h.subscribed===h.events?"good":"bad"],
["Last publication",h.events===0?`idle: no games in the window (last ${f(h.pub_age_s)} s ago)`:`${f(h.pub_age_s,1)} s ago`,h.events===0?"":(h.pub_age_s<120?"good":"bad")],
["Publications / min",f(h.pubs_per_min)],["Publications",`${st.pubs} (stale ${st.pubs_stale}, bad ${st.pubs_bad})`],
["REST seeds",`${st.snaps} (errors ${st.snap_errors}, queue ${h.seed_queue})`],
["Recovered resubscribes",st.recovered],["Connects / disconnects",`${st.connects} / ${st.disconnects}`],
["Token fetches",`${st.token_fetches} (errors ${st.token_errors})`],
["Memory",`${f(h.rss_mb)} MB · gc ${f(h.gc_ms)} ms`,h.rss_mb>800?"bad":"good"],
["Catalog",`${f(h.catalog_age_s)} s ago`],["Disk free",`${f(h.disk_free_gb,1)} GB${h.writes_paused?" · WRITES PAUSED":""}`,h.disk_free_gb<10||h.writes_paused?"bad":""]];
document.getElementById("t").innerHTML=rows.map(r=>`<tr><td>${r[0]}</td><td class="${r[2]||""}">${r[1]}</td></tr>`).join("");}
tick();setInterval(tick,5000);
</script></body></html>"""


def main() -> None:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("--out", default=os.environ.get("SXP_DATA", "data") + "/books")
    ap.add_argument("--minutes", type=float, default=0, help="stop after N minutes (0 = forever)")
    ap.add_argument("--back-h", type=float, default=4.0)
    ap.add_argument("--ahead-h", type=float, default=6.0)
    ap.add_argument("--refresh-min", type=float, default=15.0)
    ap.add_argument("--ui-host", default="127.0.0.1")
    ap.add_argument("--ui-port", type=int, default=0)
    ap.add_argument(
        "--min-free-gb", type=float, default=8.0, help="pause writing below this much free disk"
    )
    asyncio.run(Recorder(ap.parse_args()).run())


if __name__ == "__main__":
    main()
