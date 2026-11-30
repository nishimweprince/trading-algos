"""Strategy C: pregame maker on SX, unhedged, scored against Polymarket's closing mid.

Reads a probe run directory (sx_tape, pm_top, tokens, map) and never writes to it, so it
runs beside a frozen M0 window without touching it (PLAN.md §2.6). On start it replays the
run from its first file, then follows the files as the probe appends to them.

For every pregame SX taker bet on a mapped market (an SX maker sold outcome X at price t):

  fair       Polymarket mid of X at T - react (T = betTime; the pregame delay is 0).
  quote rule our quote at t is up only if Polymarket had both sides, a spread of at most
             SPREAD_MAX, and THETA <= t - fair <= GAP_MAX. A gap above GAP_MAX means the
             fair value is not trusted (mapping errors look like this), so no quote.
  CLV        t - Polymarket mid of X at game time (the closing line): what the maker
             sold X for minus what X was worth at kick-off. The primary outcome.
  mark60     t - Polymarket mid of X at T + 60 s (secondary).

No hedge: the maker carries the position to settlement. CLV is its expected P&L if the
closing mid is fair. Profit = CLV x shares x capture. Capital per fill = (1 - t) x shares x
capture (what the maker stakes when it sells X at t).
"""

from __future__ import annotations

import argparse
import asyncio
import glob
import heapq
import json
import math
import os
import re
import socket
import statistics as st
import time
import zlib
from bisect import bisect_right
from collections import defaultdict, deque
from pathlib import Path

from ..memory import collect_forever, rss_mb
from ..sx import parse_ts
from ..units import sx_prob, sx_usdc
from .common import US_SPORTS
from .score import SOCCER, tstat

# PRE-REGISTERED (PLAN.md §2.6, fixed 2026-11-30 before this rule saw any data).
REACT_S = 0.25
THETA = 0.005  # quote only at least 0.5¢ above Polymarket's mid
SPREAD_MAX = 0.02  # Polymarket spread at T - react, for a usable fair value
GAP_MAX = 0.05  # t - fair above this: fair value not trusted, no quote
CLOSE_SPREAD_MAX = 0.05  # Polymarket spread at game time, for a usable closing mid
CAPTURE = 0.25
GATE_FILLS, GATE_EVENTS, GATE_MEAN_C, GATE_T = 300, 50, 0.50, 2.0

HIST_NS = 180 * 1_000_000_000
MAX_BOOK_AGE_S = 600.0  # same staleness rule as the M0 probe
SENS_THETAS = (0.0, 0.005, 0.01, 0.02)  # exploratory table only


def sport_class(sport_id) -> str:
    return "soccer" if sport_id == SOCCER else US_SPORTS.get(sport_id, "other")


class GzTail:
    """Incremental reader of a gzip file that another process keeps appending to.

    The probe writes with gzip.open('at') and flushes every 30 s (a sync flush, so all
    bytes up to it decode); a reopened file gains a new gzip member.
    """

    def __init__(self, path: str) -> None:
        self.path, self.pos, self.buf = path, 0, b""
        self.d = zlib.decompressobj(31)

    def lines(self) -> list[bytes]:
        try:
            with open(self.path, "rb") as f:
                f.seek(self.pos)
                raw = f.read()
        except OSError:
            return []
        self.pos += len(raw)
        out = []
        while raw:
            try:
                out.append(self.d.decompress(raw))
            except zlib.error:
                self.d, raw = zlib.decompressobj(31), b""  # corrupt tail: skip to next read
                break
            if self.d.eof:
                raw, self.d = self.d.unused_data, zlib.decompressobj(31)
            else:
                raw = b""
        self.buf += b"".join(out)
        *done, self.buf = self.buf.split(b"\n")
        return done


def hour_of(path: str) -> str:
    m = re.search(r"-(\d{8}T\d{2})\.jsonl", path)
    return m.group(1) if m else ""


class Ledger:
    """Event-time engine: feed pm_top rows and tape rows in (roughly) time order."""

    def __init__(self, t_start: float, registered: float, end: float) -> None:
        self.t_start, self.registered, self.end = t_start, registered, end
        self.id_of: dict[str, object] = {}
        self.mapping: dict[tuple, dict] = {}
        self.hist: dict[object, deque] = {}
        self.clock = 0.0  # unix s of the newest pm_top row seen
        self.seen: dict[str, None] = {}
        self.waiting: list = []  # heap (due_s, seq, rec)
        self.seq = 0
        self.rows: list[dict] = []  # scored fills (quote up or not, with CLV)
        self.counts = defaultdict(int)
        self.recent: deque = deque(maxlen=200)

    # ---- book state ----
    def on_top(self, r: dict) -> None:
        t = r["t"] / 1e9
        self._advance(t)
        dq = self.hist.get(r["k"])
        if dq is None:
            dq = self.hist[r["k"]] = deque()
        dq.append((r["t"], r["bb"], r["ba"], r["bs"], r["as"]))
        cutoff = r["t"] - HIST_NS
        while len(dq) > 1 and dq[1][0] < cutoff:  # keep the last state before the window
            dq.popleft()
        self.clock = max(self.clock, t)

    def top(self, tok: str, ts: float, max_age: float | None = MAX_BOOK_AGE_S):
        dq = self.hist.get(self.id_of.get(tok, tok))
        if not dq:
            return None
        t_ns = ts * 1e9
        i = bisect_right([x[0] for x in dq], t_ns)
        if not i:
            return None
        r = dq[i - 1]
        if (max_age is not None and ts - r[0] / 1e9 > max_age) or r[1] is None or r[2] is None:
            return None
        return r

    # ---- fills ----
    def on_bet(self, row: dict) -> None:
        if row.get("isParlay") or "gameTime" not in row:
            return
        tid = row.get("tradeId")
        if tid in self.seen:
            return
        self.seen[tid] = None
        while len(self.seen) > 50000:
            self.seen.pop(next(iter(self.seen)))
        bt, gt = parse_ts(row["betTime"]), parse_ts(row["gameTime"])
        if bt < self.t_start + 10 or bt >= gt:  # probe's backlog rule; pregame only
            return
        self.counts["pregame_bets"] += 1
        m = self.mapping.get((row["marketHash"], row["isBettingOutcomeOne"]))
        if not m:
            self.counts["unmapped"] += 1
            return
        self.counts["mapped"] += 1
        t = sx_prob(row["weightedAverageOdds"])
        stake = sx_usdc(row["totalStake"])
        rec = {
            "tradeId": tid,
            "eventId": m.get("eventId"),
            "league": m["league"],
            "class": sport_class(m.get("sportId")),
            "label": row.get("outcomeLabel"),
            "t": t,
            "stake": stake,
            "shares": stake / t if t > 0 else 0.0,
            "T": bt,
            "game": gt,
            "lead_min": (gt - bt) / 60,
            "token": m["token_x"],
            "counted": self.registered <= bt <= self.end,
        }
        before = self.top(m["token_x"], bt - REACT_S)
        if not before:
            rec["why"] = "no_book"
        else:
            bb, ba = before[1], before[2]
            rec["fair"] = (bb + ba) / 2
            rec["spread"] = ba - bb
            rec["gap"] = t - rec["fair"]
            if rec["spread"] > SPREAD_MAX + 1e-9:
                rec["why"] = "wide"
            elif rec["gap"] > GAP_MAX + 1e-9:
                rec["why"] = "guard"
            elif rec["gap"] < THETA - 1e-9:
                rec["why"] = "below_theta"
            else:
                rec["why"] = "up"
        rec["quote_ok"] = rec["why"] == "up"
        self.counts["pending"] += 1
        self._push(bt + 60, ("mark", rec))
        self._push(gt, ("close", rec))
        self._advance(self.clock)  # a fill read after its instants passed scores now

    def _push(self, due: float, item) -> None:
        self.seq += 1
        heapq.heappush(self.waiting, (due, self.seq, item))

    def _advance(self, now: float) -> None:
        while self.waiting and self.waiting[0][0] <= now:
            due, _, (kind, rec) = heapq.heappop(self.waiting)
            r = self.top(rec["token"], due, max_age=None if kind == "close" else MAX_BOOK_AGE_S)
            if kind == "mark":
                rec["mark60"] = (rec["t"] - (r[1] + r[2]) / 2) if r else None
                continue
            self.counts["pending"] -= 1
            if not r or r[2] - r[1] > CLOSE_SPREAD_MAX + 1e-9:
                rec["clv"] = None
                self.counts["no_close"] += 1
            else:
                rec["close"] = (r[1] + r[2]) / 2
                rec["clv"] = rec["t"] - rec["close"]
                self.counts[rec["why"]] += 1
            self.rows.append(rec)
            self.recent.appendleft(rec)

    # ---- summaries ----
    def scored(self, counted_only: bool = True, quote_up: bool = True) -> list[dict]:
        return [
            r
            for r in self.rows
            if r.get("clv") is not None
            and (r["counted"] or not counted_only)
            and (r["quote_ok"] or not quote_up)
        ]

    @staticmethod
    def stats(rs: list[dict]) -> dict:
        nan = float("nan")
        e = [100 * r["clv"] for r in rs]
        by_ev: dict = defaultdict(list)
        for r, x in zip(rs, e, strict=True):
            by_ev[r["eventId"]].append(x)
        w = sum(r["shares"] for r in rs)
        prof = sum(r["clv"] * r["shares"] * CAPTURE for r in rs)
        cap = sum((1 - r["t"]) * r["shares"] * CAPTURE for r in rs)
        m60 = [100 * r["mark60"] for r in rs if r.get("mark60") is not None]
        return {
            "fills": len(rs),
            "events": len(by_ev),
            "mean_c": st.mean(e) if e else nan,
            "t": tstat(e),
            "t_event": tstat([st.mean(v) for v in by_ev.values()]),
            "mean_w": 100 * sum(r["clv"] * r["shares"] for r in rs) / w if w else nan,
            "neg_share": sum(x < 0 for x in e) / len(e) if e else nan,
            "mark60_c": st.mean(m60) if m60 else nan,
            "profit": prof,
            "capital": cap,
            "per_usd": prof / cap if cap else nan,
        }

    def gate(self) -> dict:
        g = self.stats(self.scored())
        g["pass"] = bool(
            g["fills"] >= GATE_FILLS
            and g["events"] >= GATE_EVENTS
            and g["mean_c"] >= GATE_MEAN_C
            and g["t"] >= GATE_T
            and g["t_event"] >= GATE_T
            and g["mean_w"] > 0
        )
        return g

    def groups(self) -> list[dict]:
        rs = self.scored()
        out = [{"label": "All", **self.stats(rs)}]
        by: dict = defaultdict(list)
        for r in rs:
            by[r["class"]].append(r)
        out += [{"label": k, **self.stats(v)} for k, v in sorted(by.items())]
        return out

    def leagues(self) -> list[dict]:
        by: dict = defaultdict(list)
        for r in self.scored():
            by[r["league"]].append(r)
        return sorted(
            ({"label": k, **self.stats(v)} for k, v in by.items()), key=lambda x: -x["fills"]
        )

    def lead_buckets(self) -> list[dict]:
        """By time to kick-off (secondary): does CLV depend on how early the fill is?"""
        edges = [
            (0, 15, "< 15 min"),
            (15, 60, "15-60 min"),
            (60, 180, "1-3 h"),
            (180, 1e9, "> 3 h"),
        ]
        rs = self.scored()
        return [
            {"label": lab, **self.stats([r for r in rs if lo <= r["lead_min"] < hi])}
            for lo, hi, lab in edges
        ]

    def sensitivity(self) -> list[dict]:
        """EXPLORATORY: the same rule at other θ, all fills since the window start."""
        base = [
            r
            for r in self.rows
            if r.get("clv") is not None
            and r.get("fair") is not None
            and r["spread"] <= SPREAD_MAX + 1e-9
            and r["gap"] <= GAP_MAX + 1e-9
        ]
        out = []
        for th in SENS_THETAS:
            out.append(
                {"theta_c": 100 * th, **self.stats([r for r in base if r["gap"] >= th - 1e-9])}
            )
        allf = [r for r in self.rows if r.get("clv") is not None]
        out.append({"theta_c": None, **self.stats(allf)})  # every pregame fill, no rule
        return out

    def series(self) -> list[tuple[float, float]]:
        cum, out = 0.0, []
        for r in sorted(self.scored(), key=lambda r: r["game"]):
            cum += r["clv"] * r["shares"] * CAPTURE
            out.append((r["game"] * 1000, cum))
        if len(out) > 4000:
            k = math.ceil(len(out) / 4000)
            out = out[::k] + [out[-1]]
        return out

    def open_risk(self) -> dict:
        """Quote-up fills whose game has not started: capital at risk now, by event."""
        pend = [it[2][1] for it in self.waiting if it[2][0] == "close" and it[2][1]["quote_ok"]]
        by: dict = defaultdict(float)
        for r in pend:
            by[r["eventId"]] += (1 - r["t"]) * r["shares"] * CAPTURE
        return {
            "fills": len(pend),
            "capital": sum(by.values()),
            "max_event": max(by.values(), default=0.0),
        }


class Follower:
    def __init__(self, a: argparse.Namespace) -> None:
        self.a = a
        self.run = Path(a.run_dir)
        maps = sorted(glob.glob(str(self.run / "map-*.json")))
        if not maps:
            raise SystemExit(f"{self.run}: no map-*.json (not a probe run?)")
        t_start = min(stamp_ts(p) for p in maps)
        self.L = Ledger(t_start, a.registered, a.end)
        self.tails: dict[str, GzTail] = {}
        self.maps_seen: set[str] = set()
        self.tok_tail: GzTail | None = None
        self.tok_pos = 0
        self.t_boot = time.time()
        self.caught_up = False
        self.mem: dict = {"gc_ms": None, "gc_freed": None}
        self.lines_read = 0

    def _load_side(self) -> None:
        for p in sorted(glob.glob(str(self.run / "map-*.json"))):
            if p in self.maps_seen:
                continue
            try:
                rows = json.loads(Path(p).read_text())
            except (OSError, ValueError):
                continue  # being written; next pass
            self.maps_seen.add(p)
            for r in rows:
                self.L.mapping[(r["marketHash"], r["outcome_one"])] = r
        try:
            with open(self.run / "tokens.jsonl", "rb") as f:
                f.seek(self.tok_pos)
                data = f.read()
        except OSError:
            return
        cut = data.rfind(b"\n") + 1
        self.tok_pos += cut
        for line in data[:cut].splitlines():
            try:
                r = json.loads(line)
                self.L.id_of[r["k"]] = r["i"]
            except (ValueError, KeyError):
                continue

    def step(self) -> int:
        """Read everything new, hour by hour, in time order. Returns rows processed."""
        self._load_side()
        files = sorted(
            glob.glob(str(self.run / "sx_tape-*.jsonl.gz"))
            + glob.glob(str(self.run / "pm_top-*.jsonl.gz")),
            key=lambda p: (hour_of(p), p),
        )
        by_hour: dict[str, list[str]] = defaultdict(list)
        for p in files:
            by_hour[hour_of(p)].append(p)
        n = 0
        for h in sorted(by_hour):
            evs = []
            for p in by_hour[h]:
                tail = self.tails.get(p)
                if tail is None:
                    tail = self.tails[p] = GzTail(p)
                is_tape = "/sx_tape-" in p
                for line in tail.lines():
                    try:
                        r = json.loads(line)
                    except ValueError:
                        continue
                    if is_tape:
                        evs.append((r.get("t_rx", 0), 1, r))
                    else:
                        evs.append((r["t"], 0, r))
            evs.sort(key=lambda x: (x[0], x[1]))
            for _, kind, r in evs:
                if kind:
                    self.L.on_bet(r)
                else:
                    self.L.on_top(r)
            n += len(evs)
            if len(by_hour) > 1:
                self._load_side()  # a long replay picks up maps written meanwhile
        self.lines_read += n
        return n

    def status(self) -> dict:
        L, now = self.L, time.time()
        g = L.gate()
        return {
            "now": now,
            "now_ms": now * 1000,
            "host": socket.gethostname(),
            "build": os.environ.get("SXP_BUILD", "dev"),
            "run_dir": str(self.run),
            "started": L.t_start,
            "booted": self.t_boot,
            "registered": L.registered,
            "end": L.end,
            "caught_up": self.caught_up,
            "clock": L.clock,
            "lag_s": now - L.clock if L.clock else None,
            "rss_mb": rss_mb(),
            "params": {
                "react_ms": 1000 * REACT_S,
                "theta": THETA,
                "spread_max": SPREAD_MAX,
                "gap_max": GAP_MAX,
                "close_spread_max": CLOSE_SPREAD_MAX,
                "capture": CAPTURE,
            },
            "gate": {
                **g,
                "need_fills": GATE_FILLS,
                "need_events": GATE_EVENTS,
                "need_mean_c": GATE_MEAN_C,
                "need_t": GATE_T,
            },
            "counts": dict(L.counts),
            "groups": L.groups(),
            "leagues": L.leagues(),
            "lead": L.lead_buckets(),
            "sensitivity": L.sensitivity(),
            "series": L.series(),
            "risk": L.open_risk(),
            "recent": [{k: v for k, v in r.items() if k != "token"} for r in list(L.recent)[:60]],
        }

    async def _probe_get(self, path: str) -> tuple[bytes, str] | None:
        """GET from the M0 probe's own server (127.0.0.1:probe_port), or None if it is down."""
        try:
            r, w = await asyncio.wait_for(
                asyncio.open_connection("127.0.0.1", self.a.probe_port), 1.0
            )
            w.write(f"GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n".encode())
            await w.drain()
            raw = await asyncio.wait_for(r.read(), 5.0)
            w.close()
            head, body = raw.split(b"\r\n\r\n", 1)
            if b" 200 " not in head.split(b"\r\n", 1)[0]:
                return None
            ctype = "application/json"
            for h in head.split(b"\r\n")[1:]:
                k, _, v = h.decode(errors="replace").partition(":")
                if k.strip().lower() == "content-type":
                    ctype = v.strip()
            return body, ctype
        except Exception:
            return None

    async def _http(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        from .pregame_ui import PAGE, combined

        try:
            line = (await asyncio.wait_for(reader.readline(), 5)).decode(errors="replace")
            while (await asyncio.wait_for(reader.readline(), 5)) not in (b"\r\n", b"\n", b""):
                pass
            path = line.split(" ")[1] if " " in line else "/"
            body, ctype = b"not found", "text/plain"
            if path.startswith("/api/pregame"):
                body = json.dumps(self.status(), default=str).replace("NaN", "null").encode()
                ctype = "application/json"
            elif path.startswith("/pregame"):
                body, ctype = PAGE.encode(), "text/html; charset=utf-8"
            elif path in ("/", "/index.html"):
                # The probe's page, unchanged, plus a strategy C card (PLAN §2.6).
                got = await self._probe_get("/")
                if got:
                    body, ctype = combined(got[0].decode()).encode(), "text/html; charset=utf-8"
                else:
                    body, ctype = PAGE.encode(), "text/html; charset=utf-8"
            elif path.startswith("/api/"):  # the probe's own API (summary, venues)
                got = await self._probe_get(path)
                if got:
                    body, ctype = got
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

    async def serve(self) -> None:
        await asyncio.start_server(self._http, self.a.ui_host, self.a.ui_port)
        print(f"ui on http://{self.a.ui_host}:{self.a.ui_port}", flush=True)
        asyncio.create_task(collect_forever(self.mem))
        while True:
            t0 = time.time()
            n = await asyncio.to_thread(self.step)
            if not self.caught_up and self.L.clock and time.time() - self.L.clock < 120:
                self.caught_up = True
                print(
                    f"caught up: {self.lines_read} rows, {len(self.L.rows)} fills scored"
                    f" in {time.time() - self.t_boot:.0f} s",
                    flush=True,
                )
            if n:
                g = self.L.gate()
                print(
                    f"{time.strftime('%H:%M:%S', time.gmtime())} rows+{n} clock_lag="
                    f"{time.time() - self.L.clock:.0f}s scored={len(self.L.rows)}"
                    f" counted_up={g['fills']} mean={g['mean_c']:+.2f}c rss={rss_mb() or 0:.0f}MB",
                    flush=True,
                )
            await asyncio.sleep(max(1.0, self.a.every - (time.time() - t0)))


def stamp_ts(path: str) -> float:
    import datetime as dt

    stamp = Path(path).stem.split("-", 1)[1]
    return dt.datetime.strptime(stamp, "%Y%m%dT%H%M%S").replace(tzinfo=dt.UTC).timestamp()


def iso_ts(s: str) -> float:
    return parse_ts(s if s.endswith("Z") or "+" in s else s + "Z")


def report(f: Follower) -> str:
    s = f.status()
    g = s["gate"]

    def row(lab, x):
        return (
            f"| {lab} | {x['fills']} | {x['events']} | {x['mean_c']:+.2f} | {x['t']:.2f} |"
            f" {x['t_event']:.2f} | {x['mean_w']:+.2f} | {x['mark60_c']:+.2f} | ${x['profit']:,.2f} |"
        )

    head = "| Cut | Fills | Events | CLV ¢/sh | t | Event t | Share-wtd ¢ | Mark 60 s ¢ | Profit @25% |"
    sep = "|---|---|---|---|---|---|---|---|---|"
    L = [
        f"# Pregame maker (strategy C) on {Path(s['run_dir']).name}",
        "",
        f"Counted fills: betTime from {time.strftime('%Y-%m-%d %H:%M:%SZ', time.gmtime(s['registered']))}"
        f" to {time.strftime('%Y-%m-%d %H:%M:%SZ', time.gmtime(s['end']))}; data clock"
        f" {time.strftime('%Y-%m-%d %H:%M:%SZ', time.gmtime(s['clock'] or 0))}.",
        f"Rule: θ {100 * THETA:.1f}¢ over PM mid at T−{1000 * REACT_S:.0f} ms, spread ≤ {100 * SPREAD_MAX:.0f}¢,"
        f" gap ≤ {100 * GAP_MAX:.0f}¢; CLV vs PM mid at game time; capture {CAPTURE:.0%}.",
        "",
        "## Gate (PLAN §2.6)",
        "",
        head,
        sep,
        row("Gate", g),
        "",
        f"**{'PASS' if g['pass'] else 'NOT YET / FAIL'}** (needs ≥ {GATE_FILLS} fills, ≥ {GATE_EVENTS} events,"
        f" mean ≥ +{GATE_MEAN_C:.2f}¢, t ≥ {GATE_T}, event t ≥ {GATE_T}, share-weighted > 0)",
        "",
        "## By class",
        "",
        head,
        sep,
    ]
    L += [row(x["label"], x) for x in s["groups"]]
    L += ["", "## By time to kick-off", "", head, sep]
    L += [row(x["label"], x) for x in s["lead"]]
    L += ["", "## θ sensitivity (EXPLORATORY, all fills since the window start)", "", head, sep]
    L += [
        row("no rule" if x["theta_c"] is None else f"θ {x['theta_c']:.1f}¢", x)
        for x in s["sensitivity"]
    ]
    L += ["", f"Counts: {json.dumps(s['counts'])}"]
    return "\n".join(L) + "\n"


def main() -> None:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("run_dir", help="a data/probe/live-* directory (read-only)")
    ap.add_argument(
        "--registered",
        required=True,
        type=iso_ts,
        help="ISO UTC; only fills with betTime at or after this count toward the gate",
    )
    ap.add_argument("--end", required=True, type=iso_ts, help="ISO UTC; end of the counted span")
    ap.add_argument("--once", action="store_true", help="read what exists, print a report, exit")
    ap.add_argument("--ui-host", default="127.0.0.1")
    ap.add_argument("--ui-port", type=int, default=8092)
    ap.add_argument(
        "--probe-port", type=int, default=8096, help="M0 probe page/API, served at / with a C card"
    )
    ap.add_argument("--every", type=float, default=5.0, help="follow interval, s")
    a = ap.parse_args()
    f = Follower(a)
    if a.once:
        f.step()
        print(report(f))
        return
    asyncio.run(f.serve())


if __name__ == "__main__":
    main()
