"""Score a live recording: SX maker hedged on Polymarket vs SX/PM taker arbitrage.

For every SX taker bet on a mapped market (an SX maker sold outcome X at price t):

  T          fill time. SX betTime, or betTime + taker delay if the tape shows
             betTime is the submission time (see "timestamp check"; --fill-time).
  quote rule our resting quote at t is up at T only if, at T - react, the hedged edge
             t - ask_x - pm_fee - r_sx*t was >= theta. Otherwise we would have
             cancelled (SX matches a delayed taker against the book as it stands at
             the end of the delay, so a cancel inside the delay avoids the fill).
  realized   the same edge with the Polymarket ask at T + react + PM order delay,
             i.e. what the hedge actually locks.
  markout    PM mid of X at T + 5/30/60 s minus t: what an unhedged maker would face.
  taker      1 - t - ask_not_x(T) - fees: was SX cheaper than Polymarket at T?

Capture: we assume our quote gets `--capture` of each fill's size (we join the
level, we do not set it). Profit = realized edge x shares x capture.
"""

from __future__ import annotations

import argparse
import glob
import gzip
import json
import statistics as st
from bisect import bisect_right
from collections import defaultdict
from pathlib import Path

from ..sx import parse_ts
from .common import med
from .score import Params, delay_ms, score_bet, tstat


def read_jsonl(pattern: str):
    for p in sorted(glob.glob(pattern)):
        op = gzip.open if p.endswith(".gz") else open
        try:
            with op(p, "rt") as f:
                for line in f:
                    try:
                        yield json.loads(line)
                    except ValueError:
                        continue  # truncated tail of a file still being written
        except (EOFError, OSError):
            continue


class Series:
    """Top-of-book history of one token (local receive time, ns)."""

    def __init__(self) -> None:
        self.t: list[int] = []
        self.rows: list[tuple] = []

    def at(self, t_ns: int) -> tuple | None:
        i = bisect_right(self.t, t_ns)
        return self.rows[i - 1] if i else None


def main() -> None:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("run_dir", help="a data/probe/live-* directory")
    ap.add_argument("--react-ms", type=float, default=250.0, help="our see->cancel/hedge latency")
    ap.add_argument("--theta", type=float, default=0.005, help="quote rule: min hedged edge/share")
    ap.add_argument("--sx-maker-fee", type=float, default=0.0, help="SX makerPayoutFee (on profit)")
    ap.add_argument("--sx-taker-fee", type=float, default=0.0, help="SX takerPayoutFee (on profit)")
    ap.add_argument("--capture", type=float, default=0.25, help="share of each fill we get")
    ap.add_argument("--fill-time", choices=("auto", "bet", "bet+delay"), default="auto")
    ap.add_argument("--max-book-age-s", type=float, default=600.0)
    a = ap.parse_args()
    run = Path(a.run_dir)

    id_of = {r["k"]: r["i"] for r in read_jsonl(str(run / "tokens.jsonl"))}
    mapping: dict[tuple, dict] = {}
    for p in sorted(glob.glob(str(run / "map-*.json"))):
        for r in json.load(open(p)):
            mapping[(r["marketHash"], r["outcome_one"])] = r
    metas = sorted(glob.glob(str(run / "meta-*.json")))
    meta = json.load(open(metas[-1])) if metas else {"bettingDelay": {}}
    t_start = min(parse_ts_stamp(p) for p in glob.glob(str(run / "map-*.json")))

    # ---- SX bets on mapped markets ----
    bets = []
    lag = {False: [], True: []}
    for row in read_jsonl(str(run / "sx_tape-*.jsonl*")):
        if row.get("isParlay"):
            continue
        bt = parse_ts(row["betTime"])
        live = bt >= parse_ts(row["gameTime"])
        if bt < t_start + 10:  # backlog from before books were subscribed
            continue
        lag[live].append(row["t_rx"] / 1e9 - bt)
        m = mapping.get((row["marketHash"], row["isBettingOutcomeOne"]))
        if not m:
            continue
        bets.append((row, m, bt, live))

    lag_pre, lag_live = med(lag[False]), med(lag[True])
    live_delays = [delay_ms(meta, m["sportId"], m["leagueId"], True) for _, m, _, lv in bets if lv]
    med_delay = med(live_delays) / 1000 if live_delays else 0.0
    if a.fill_time == "auto":
        submit_stamped = bool(live_delays) and (lag_live - lag_pre) > 0.5 * med_delay
        fill_time = "bet+delay" if submit_stamped else "bet"
    else:
        fill_time = a.fill_time

    # ---- PM top-of-book for the tokens we need ----
    need = {}
    for _, m, _, _ in bets:
        for k in ("token_x", "token_not_x"):
            need[id_of.get(m[k], m[k])] = None
    series: dict = defaultdict(Series)
    for r in read_jsonl(str(run / "pm_top-*.jsonl*")):
        if r["k"] in need:
            s = series[r["k"]]
            s.t.append(r["t"])
            s.rows.append((r["t"], r["bb"], r["ba"], r["bs"], r["as"]))
    for s in series.values():  # files are hourly and in order, but be safe
        if any(s.t[i] > s.t[i + 1] for i in range(len(s.t) - 1)):
            z = sorted(zip(s.t, s.rows, strict=True))
            s.t, s.rows = [x for x, _ in z], [y for _, y in z]

    def top(tok: str, ts: float):
        s = series.get(id_of.get(tok, tok))
        r = s.at(int(ts * 1e9)) if s else None
        if not r or ts - r[0] / 1e9 > a.max_book_age_s or r[2] is None or r[1] is None:
            return None
        return r

    P = Params(a.react_ms, a.theta, a.sx_maker_fee, a.sx_taker_fee, a.capture)
    out = []
    for row, m, bt, live in bets:
        rec = score_bet(row, m, meta, top, P, bt, live, fill_time)
        if rec:
            out.append(rec)
    with open(run / "scored.jsonl", "w") as f:
        for r in out:
            f.write(json.dumps(r) + "\n")

    hours = (max((r["T"] for r in out), default=t_start) - t_start) / 3600 or 1e-9
    L = [f"# Maker-vs-taker probe report: {run.name}", ""]
    L += [
        "## Timestamp check",
        "",
        f"- Median SX tape lag (receive - betTime): pregame {lag_pre:.2f} s, in-play {lag_live:.2f} s;"
        f" median live taker delay {med_delay:.1f} s",
        f"- Fill time used: **{fill_time}** ({a.fill_time})",
        f"- Mapped SX bets scored: {len(out)} of {len(bets)} over {hours:.1f} h"
        f" (rest lacked a Polymarket book at the needed instant)",
        "",
        f"Parameters: react {a.react_ms:.0f} ms, theta {a.theta * 100:.1f}¢, SX maker fee {a.sx_maker_fee:.0%},"
        f" SX taker fee {a.sx_taker_fee:.0%}, capture {a.capture:.0%}",
        "",
        "## Maker (rest on SX, hedge on Polymarket)",
        "",
        "| Phase | Class | Fills | Quote up | Realized ¢/sh (mean) | t | <0 | Depth ok | Profit @capture | $/h |"
        " Cancelled fills ¢/sh | Markout 30 s ¢ (all fills) |",
        "|---|---|---|---|---|---|---|---|---|---|---|---|",
    ]
    groups: dict[tuple, list[dict]] = defaultdict(list)
    for r in out:
        ph = "in-play" if r["live"] else "pregame"
        groups[(ph, r["class"])].append(r)
        groups[(ph, "all")].append(r)
        groups[("both", "all")].append(r)
    for key in sorted(groups):
        rs = groups[key]
        ok = [r for r in rs if r["quote_ok"]]
        cx = [r for r in rs if not r["quote_ok"]]
        e = [100 * r["edge_real"] for r in ok]
        prof = sum(r["edge_real"] * r["shares"] * a.capture for r in ok)
        mk = [100 * r["mark30"] for r in rs if r["mark30"] is not None]
        L.append(
            f"| {key[0]} | {key[1]} | {len(rs)} | {len(ok)} | {st.mean(e) if e else float('nan'):+.2f} |"
            f" {tstat(e):.1f} | {sum(x < 0 for x in e) / len(e) if e else float('nan'):.0%} |"
            f" {sum(r['depth_ok'] for r in ok) / len(ok) if ok else float('nan'):.0%} | ${prof:,.2f} |"
            f" {prof / hours:,.2f} | {med([100 * r['edge_real'] for r in cx]):+.2f} | {med(mk):+.2f} |"
        )
    L += ["", "## Taker (take X on SX at t, take not-X on Polymarket)", ""]
    L += [
        "| Phase | Bets with PM book | SX cheaper than PM after fees | Mean edge when positive ¢/sh |",
        "|---|---|---|---|",
    ]
    for ph in (False, True):
        rs = [r for r in out if r["live"] == ph and r["taker_edge"] is not None]
        pos = [100 * r["taker_edge"] for r in rs if r["taker_edge"] >= a.theta]
        L.append(
            f"| {'in-play' if ph else 'pregame'} | {len(rs)} | {len(pos)} ({len(pos) / len(rs) if rs else 0:.0%}) |"
            f" {st.mean(pos) if pos else float('nan'):+.2f} |"
        )
    L += [
        "",
        "In-play, a taker order on SX waits the league delay and fills against the book at the end"
        " of it, so in-play taker incidence is an upper bound.",
        "",
        "## Pre-registered gate (PLAN.md, M0)",
        "",
    ]
    ok = [r for r in out if r["quote_ok"]]
    e = [100 * r["edge_real"] for r in ok]
    events = len({r["eventId"] for r in ok})
    passed = len(ok) >= 300 and events >= 50 and e and st.mean(e) >= 0.5 and tstat(e) >= 2.0
    L.append(
        f"- Quote-up fills {len(ok)} (need ≥ 300) across {events} events (need ≥ 50);"
        f" mean realized {st.mean(e) if e else float('nan'):+.2f}¢/sh (need ≥ +0.50), t {tstat(e):.1f} (need ≥ 2.0)"
    )
    L.append(f"- **{'PASS' if passed else 'NOT YET / FAIL'}**")
    text = "\n".join(L) + "\n"
    (run / "report.md").write_text(text)
    print(text)


def parse_ts_stamp(path: str) -> float:
    import datetime as dt

    stamp = Path(path).stem.split("-", 1)[1]
    return dt.datetime.strptime(stamp, "%Y%m%dT%H%M%S").replace(tzinfo=dt.UTC).timestamp()


if __name__ == "__main__":
    main()
