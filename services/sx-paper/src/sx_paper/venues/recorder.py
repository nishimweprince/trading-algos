"""sx-paper-venues: record-only cross-venue feeds, cross-venue scoring and a JSON API.

Loops
- discover (every --discover-min): each adapter lists games in [now - 4 h, now + ahead];
  every outcome joins the cross-venue Catalog. Polymarket global subscribes only tokens of
  games that at least one other venue lists.
- poll (each adapter at its own cadence): quotes -> state + quote tape.
- scan (every --scan-s): for each game whose quotes changed and that has fresh quotes on
  at least two venues, run detector.Detector over every fresh outcome (all venues, plus
  same-venue relations) and track candidate WINDOWS: opened, closed, max G per share,
  depth, venues, and whether every leg is tradable by the owner.
- hedge: each new SX taker fill is scored as an SX maker hedged on every other venue that
  lists the same canonical contract (quote at tape receipt, ~3 s after the fill).

Files (data/venues/live-*/): quotes-*.jsonl.gz, windows-*.jsonl.gz, hedges-*.jsonl.gz,
catalog-*.json. API: GET /api/summary on 127.0.0.1:<port>.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import statistics as st
import time
from collections import defaultdict, deque
from dataclasses import replace
from pathlib import Path

import httpx

from ..detector import Detector, Outcome
from ..guarantee import Leg, guaranteed_profit
from ..memory import collect_forever, rss_mb
from ..probe.live import Sink
from .base import Quote
from .catalog import Catalog, Game
from .kalshi import Kalshi
from .matchbook import Matchbook
from .pmus import PolymarketUS
from .polyglobal import PolymarketGlobal
from .smarkets import Smarkets
from .sxtape import SxTape

UA = {"User-Agent": "sx-paper-research", "Accept-Encoding": "gzip"}
FRESH_S = 15.0  # a quote older than this is not scanned
CLOSE_AFTER_S = 3.0  # a window unseen for this long is closed
THETA = 0.005
SUSPECT_G = 0.10  # a window above 10c/share is far likelier a stale or mismatched quote: flagged  # hedge-quality threshold, $/share (same as the M0 gate)


def contract_text(c, g: Game | None = None) -> str:
    """Readable contract with team names: 'Over 220.5', 'not Magic -3.5', 'Wizards ml', 'draw'."""
    if c.kind == "total":
        s = f"{'Over' if c.over else 'Under'} {c.line:g}"
    elif c.kind == "draw":
        s = "draw"
    else:
        team = (g.team_a if c.side == "home" else g.team_b) if g else c.side
        s = (
            f"{team} {c.line:+g}"
            if c.kind == "spread"
            else f"{team} {'to win' if c.kind == 'win' else 'ml'}"
        )
    return ("not " + s) if c.neg else s


class Recorder:
    def __init__(self, a: argparse.Namespace) -> None:
        self.a = a
        self.root = Path(a.out) / time.strftime("live-%Y%m%dT%H%MZ", time.gmtime())
        self.root.mkdir(parents=True, exist_ok=True)
        self.quotes_sink = Sink(self.root, "quotes")
        self.mem: dict = {"rss_mb": rss_mb(), "gc_ms": None, "gc_freed": None}
        self.windows_sink = Sink(self.root, "windows")
        self.hedges_sink = Sink(self.root, "hedges")
        enabled = {v.strip() for v in a.venues.split(",") if v.strip()}
        all_adapters = [
            SxTape(),
            PolymarketGlobal(),
            Matchbook(),
            Smarkets(),
            Kalshi(),
            PolymarketUS(),
        ]
        self.adapters = {ad.name: ad for ad in all_adapters if ad.name in enabled}
        self.catalog = Catalog()
        self.quotes: dict[tuple[str, str], Quote] = {}
        self.dirty: set[int] = set()
        self.detectors: dict[str, Detector] = {}
        self.open: dict[tuple, dict] = {}
        self.closed: deque = deque(maxlen=300)
        self.hedges: deque = deque(maxlen=200)
        self.hedge_by_venue: dict[str, list[float]] = defaultdict(list)
        self.scan_ms: deque = deque(maxlen=200)
        self.t_start = time.time()
        self.last_discover = 0.0
        self.last_scan: dict[int, float] = {}

    # ---------- discovery ----------
    async def discover(self, http: httpx.AsyncClient) -> None:
        now = time.time()
        t0, t1 = now - 4 * 3600, now + self.a.ahead_h * 3600
        self.catalog.prune(now - 8 * 3600)
        live = [(n, ad) for n, ad in self.adapters.items() if ad.health.enabled]
        results = await asyncio.gather(
            *(ad.discover(http, t0, t1) for _, ad in live), return_exceptions=True
        )
        counts = {}
        for (name, ad), vms in zip(live, results, strict=True):
            if isinstance(vms, BaseException):
                ad.health.errors += 1
                ad.health.last_error = f"discover: {type(vms).__name__}"
                continue
            for vm in vms:
                self.catalog.add(vm)
            counts[name] = len(vms)
        pg = self.adapters.get("pm")
        if pg:
            pg.want(self.pm_tokens_wanted())
        snap = [
            {
                "gid": g.gid,
                "sport": g.sport,
                "a": g.team_a,
                "b": g.team_b,
                "start": g.start,
                "venues": sorted(g.venues),
                "n": len(g.outcomes),
            }
            for g in self.catalog.games.values()
        ]
        (self.root / f"catalog-{time.strftime('%Y%m%dT%H%M%S', time.gmtime())}.json").write_text(
            json.dumps(snap)
        )
        self.last_discover = time.time()
        print(f"discover: {counts}; games {len(self.catalog.games)}", flush=True)

    def pm_tokens_wanted(self) -> set[str]:
        """Polymarket tokens worth a WebSocket subscription.

        Only games another venue also lists, and only market kinds/lines another venue
        also quotes in that game (winner markets always). This keeps the feed light enough
        to share a core with the M0 probe.
        """
        want: set[str] = set()
        for g in self.catalog.games.values():
            if "pm" not in g.venues or len(g.venues) < 2:
                continue
            other = {
                (c.kind, abs(c.line) if c.line is not None else None)
                for (v, _), (_, c) in g.outcomes.items()
                if v != "pm"
            }
            for (v, k), (_, c) in g.outcomes.items():
                if v != "pm":
                    continue
                if c.kind in ("ml", "win", "draw") or (c.kind, abs(c.line)) in other:
                    want.add(k)
        return want

    # ---------- polling ----------
    async def poll_loop(self, http: httpx.AsyncClient, name: str) -> None:
        ad = self.adapters[name]
        while True:
            now = time.time()
            try:
                qs = await ad.poll(http, now)
            except Exception as e:
                ad.health.errors += 1
                ad.health.last_error = f"poll: {type(e).__name__}"
                qs = {}
            for k, q in qs.items():
                key = (name, k)
                old = self.quotes.get(key)
                self.quotes[key] = q
                gid = self.catalog.by_key.get(key)
                if gid is not None:
                    self.dirty.add(gid)
                if old is None or (old.ask, old.ask_size, old.bid) != (q.ask, q.ask_size, q.bid):
                    self.quotes_sink.write(
                        {
                            "t": round(q.ts, 3),
                            "v": name,
                            "k": k,
                            "a": q.ask,
                            "as": q.ask_size,
                            "b": q.bid,
                            "bs": q.bid_size,
                        }
                    )
            if name == "sx":
                self.hedge_quality(ad)
            await asyncio.sleep(ad.tick_s)

    # ---------- cross-venue scan ----------
    def outcomes(self, g: Game, now: float) -> list[Outcome]:
        out = []
        for (v, k), (vm, c) in g.outcomes.items():
            q = self.quotes.get((v, k))
            if not q or q.ask is None or not q.ask_size or now - q.ts > FRESH_S:
                continue
            out.append(
                Outcome(
                    f"{v}:{k}",
                    v,
                    c,
                    q.ask,
                    q.ask_size,
                    vm.fee_rate,
                    vm.delay_s,
                    vm.fee_kind,
                    vm.cancel_pay,
                    vm.tradable,
                )
            )
        return out

    def _scan_game(self, gid: int, now: float, seen: set[tuple]) -> None:
        g = self.catalog.games.get(gid)
        if not g:
            return
        outs = self.outcomes(g, now)
        if len({o.venue for o in outs}) < 2 and not self.a.same_venue:
            return
        det = self.detectors.setdefault(
            g.sport,
            Detector(g.sport, self.a.min_g, include_cancel=True, cross_only=not self.a.same_venue),
        )
        for c in det.scan(outs):
            key = (gid, tuple(sorted(o.key for o in c.legs)))
            seen.add(key)
            w = self.open.get(key)
            if w is None:
                w = self.open[key] = {
                    "gid": gid,
                    "game": g.label(),
                    "sport": g.sport,
                    "opened": now,
                    "max_g": 0.0,
                    "venues": list(c.venues),
                    "tradable": c.tradable,
                    "cross": len(c.venues) > 1,
                    "legs": [
                        {"v": o.venue, "k": o.key, "c": contract_text(o.contract, g)}
                        for o in c.legs
                    ],
                    "worst": list(c.worst),
                    "suspect": False,
                }
            w["last"] = now
            w["g"] = c.g_per_share
            w["g_play"] = c.g_play
            w["qty"] = c.qty
            w["cost"] = c.cost
            w["asks"] = [o.ask for o in c.legs]
            w["suspect"] = w["suspect"] or c.g_per_share > SUSPECT_G
            if c.g_per_share > w["max_g"]:
                w["max_g"], w["max_qty"] = c.g_per_share, c.qty

    async def scan(self) -> None:
        """One pass: each changed game at most every --game-scan-s, yielding between games."""
        now = time.time()
        t0 = time.perf_counter()
        seen: set[tuple] = set()
        scanned: set[int] = set()
        for gid in list(self.dirty):
            if now - self.last_scan.get(gid, 0.0) < self.a.game_scan_s:
                continue  # stays dirty for a later pass
            self.dirty.discard(gid)
            self.last_scan[gid] = now
            scanned.add(gid)
            self._scan_game(gid, now, seen)
            await asyncio.sleep(0)  # let WebSocket frames in between games
        # Close a window when its game was rescanned without it, or its quotes went stale.
        for key in [
            k
            for k, w in self.open.items()
            if (w["gid"] in scanned and k not in seen and now - w["last"] > CLOSE_AFTER_S)
            or now - w["last"] > FRESH_S
        ]:
            w = self.open.pop(key)
            w["closed"] = now
            w["dur_s"] = w["last"] - w["opened"]
            self.closed.appendleft(w)
            self.windows_sink.write(w)
        if scanned:
            self.scan_ms.append(1000 * (time.perf_counter() - t0))

    async def scan_loop(self) -> None:
        while True:
            await asyncio.sleep(self.a.scan_s)
            try:
                await self.scan()
            except Exception as e:
                print(f"scan: {type(e).__name__}: {e}", flush=True)

    # ---------- SX hedge quality ----------
    def hedge_quality(self, sx: SxTape) -> None:
        fills, sx.fills = sx.fills, []
        now = time.time()
        for r in fills:
            key = ("sx", f"{r['marketHash']}:{1 if r['isBettingOutcomeOne'] else 2}")
            gid = self.catalog.by_key.get(key)
            g = self.catalog.games.get(gid) if gid else None
            if not g:
                continue
            _vm, cx = g.outcomes[key]
            t = int(r["weightedAverageOdds"]) / 1e20
            stake = int(r["totalStake"]) / 1e6
            not_x = replace(cx, neg=not cx.neg)
            sx_leg = Leg("sx", not_x, 1 - t, 1.0, 0.0)
            for (v, k), (vm, c) in g.outcomes.items():
                if v == "sx" or c != cx:
                    continue
                q = self.quotes.get((v, k))
                if not q or q.ask is None or now - q.ts > FRESH_S:
                    continue
                hedge = Leg(v, c, q.ask, 1.0, vm.fee_rate, vm.fee_kind, vm.cancel_pay)
                gv, _ = guaranteed_profit([sx_leg, hedge], g.sport, include_cancel=True)
                gp, _ = guaranteed_profit([sx_leg, hedge], g.sport)
                rec = {
                    "t": now,
                    "fill_ts": r["betTime"],
                    "game": g.label(),
                    "label": r.get("outcomeLabel"),
                    "venue": v,
                    "t_sx": t,
                    "ask": q.ask,
                    "ask_size": q.ask_size,
                    "stake": stake,
                    "edge": gp,  # if the game is played (primary)
                    "edge_cancel": gv,  # worst case including a cancelled game
                    "tradable": vm.tradable,
                }
                self.hedges.appendleft(rec)
                self.hedge_by_venue[v].append((gp, gv))
                self.hedges_sink.write(rec)

    # ---------- API ----------
    def summary(self) -> dict:
        now = time.time()
        venues = {}
        for name, ad in self.adapters.items():
            h = ad.health
            fresh = sum(
                1 for (v, _), q in self.quotes.items() if v == name and now - q.ts <= FRESH_S
            )
            venues[name] = {
                "enabled": h.enabled,
                "note": h.note,
                "markets": h.markets,
                "requests": h.requests,
                "req_per_month": h.per_month(),
                "errors": h.errors,
                "last_error": h.last_error,
                "last_ok_age_s": now - h.last_ok if h.last_ok else None,
                "fresh_quotes": fresh,
                "tradable": name in ("sx", "pm", "matchbook", "smarkets"),
            }
            if name == "pm":
                venues[name]["shards_up"] = ad.shards_up
                venues[name]["subscribed"] = len(ad.subscribed)
                lag = sorted(ad.lag_ms)
                venues[name]["lag_ms_p50"] = lag[len(lag) // 2] if lag else None
                venues[name]["lag_ms_p99"] = lag[int(0.99 * (len(lag) - 1))] if lag else None
        pairs: dict[str, int] = defaultdict(int)
        multi = 0
        for g in self.catalog.games.values():
            vs = sorted(g.venues)
            if len(vs) > 1:
                multi += 1
            for i in range(len(vs)):
                for j in range(i + 1, len(vs)):
                    pairs[f"{vs[i]}+{vs[j]}"] += 1

        def wstats(ws: list[dict]) -> dict:
            d = [w["dur_s"] for w in ws if "dur_s" in w]
            g = [w["max_g"] for w in ws]
            return {
                "n": len(ws),
                "dur_p50_s": st.median(d) if d else None,
                "max_g_p50": st.median(g) if g else None,
                "max_g_max": max(g) if g else None,
            }

        closed = list(self.closed)
        groups = defaultdict(list)
        for w in closed:
            groups[("+".join(w["venues"]), w["tradable"], w.get("suspect", False))].append(w)
        hedge = {}
        for v, pairs_ in self.hedge_by_venue.items():
            xs = [p for p, _ in pairs_]
            cs = [c for _, c in pairs_]
            ok = [x for x in xs if x >= THETA]
            hedge[v] = {
                "n": len(xs),
                "mean_c": 100 * st.mean(xs) if xs else None,
                "share_ok": len(ok) / len(xs) if xs else None,
                "mean_ok_c": 100 * st.mean(ok) if ok else None,
                "mean_cancel_c": 100 * st.mean(cs) if cs else None,
                "share_ok_cancel": sum(c >= THETA for c in cs) / len(cs) if cs else None,
            }
        return {
            "now": now,
            "started": self.t_start,
            "run_dir": str(self.root),
            "build": os.environ.get("SXP_BUILD", "dev"),
            "memory": {**self.mem, "rss_mb": rss_mb()},
            "venues": venues,
            "games": len(self.catalog.games),
            "games_multi": multi,
            "pairs": dict(pairs),
            "scan_ms_p50": st.median(self.scan_ms) if self.scan_ms else None,
            "scan_ms_max": max(self.scan_ms) if self.scan_ms else None,
            "discover_age_s": now - self.last_discover if self.last_discover else None,
            "open": sorted(self.open.values(), key=lambda w: -w["g"])[:40],
            "closed": closed[:60],
            "window_groups": [
                {"venues": k[0], "tradable": k[1], "suspect": k[2], **wstats(ws)}
                for k, ws in sorted(groups.items())
            ],
            "hedge": hedge,
            "hedges": list(self.hedges)[:40],
            "params": {"min_g": self.a.min_g, "fresh_s": FRESH_S, "theta": THETA},
        }

    async def _http(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        try:
            line = (await asyncio.wait_for(reader.readline(), 5)).decode(errors="replace")
            while (await asyncio.wait_for(reader.readline(), 5)) not in (b"\r\n", b"\n", b""):
                pass
            path = line.split(" ")[1] if " " in line else "/"
            ok = path.startswith("/api/summary")
            body = json.dumps(self.summary(), default=str).encode() if ok else b"not found"
            ctype = "application/json" if ok else "text/plain"
            writer.write(
                f"HTTP/1.1 {'200 OK' if ok else '404 Not Found'}\r\nContent-Type: {ctype}\r\n"
                f"Content-Length: {len(body)}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n".encode()
                + body
            )
            await writer.drain()
        except Exception:
            pass
        finally:
            writer.close()

    async def run(self) -> None:
        print(f"recording to {self.root}; venues {sorted(self.adapters)}", flush=True)
        if self.a.ui_port:
            await asyncio.start_server(self._http, self.a.ui_host, self.a.ui_port)
            print(f"api on http://{self.a.ui_host}:{self.a.ui_port}/api/summary", flush=True)
        limits = httpx.Limits(max_connections=20, max_keepalive_connections=10)
        async with httpx.AsyncClient(headers=UA, timeout=30, limits=limits) as http:
            await self.discover(http)
            for name in self.adapters:
                if self.adapters[name].health.enabled:
                    asyncio.create_task(self.poll_loop(http, name))
            asyncio.create_task(self.scan_loop())
            asyncio.create_task(collect_forever(self.mem))
            t_end = time.time() + self.a.minutes * 60 if self.a.minutes else None
            while t_end is None or time.time() < t_end:
                await asyncio.sleep(30)
                for s in (self.quotes_sink, self.windows_sink, self.hedges_sink):
                    s.flush()
                if time.time() - self.last_discover > self.a.discover_min * 60:
                    await self.discover(http)
                sm = self.summary()
                print(
                    f"{time.strftime('%H:%M:%S', time.gmtime())} games {sm['games']} multi {sm['games_multi']} "
                    f"open {len(sm['open'])} closed {len(self.closed)} scan_p50 {sm['scan_ms_p50']} "
                    f"fresh {[(k, v['fresh_quotes']) for k, v in sm['venues'].items()]}",
                    flush=True,
                )
        for s in (self.quotes_sink, self.windows_sink, self.hedges_sink):
            s.flush()


def main() -> None:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("--out", default=os.environ.get("SXP_DATA", "data") + "/venues")
    ap.add_argument("--venues", default="sx,pm,matchbook,smarkets,kalshi,pmus")
    ap.add_argument("--minutes", type=float, default=0)
    ap.add_argument("--ahead-h", type=float, default=8.0)
    ap.add_argument("--discover-min", type=float, default=10.0)
    ap.add_argument("--scan-s", type=float, default=1.0)
    ap.add_argument(
        "--game-scan-s", type=float, default=2.0, help="min seconds between scans of one game"
    )
    ap.add_argument("--min-g", type=float, default=0.005, help="window threshold: G / capital")
    ap.add_argument(
        "--same-venue", action="store_true", help="also scan games quoted on one venue only"
    )
    ap.add_argument("--ui-host", default="127.0.0.1")
    ap.add_argument("--ui-port", type=int, default=8099)
    asyncio.run(Recorder(ap.parse_args()).run())


if __name__ == "__main__":
    main()
