"""Coarse maker-vs-taker screen from public data only.

For every SX taker bet in the window that maps to a Polymarket token:
  t  = the SX taker's price for outcome X (so an SX maker sold X at t)
  m  = Polymarket's last 1-minute price point for X at or before the bet
Then, with an assumed Polymarket half-spread h:
  maker edge  = t - (m + h) - pm_fee - r_sx * t        (rest on SX, hedge on PM)
  taker edge  = (m - h) - t - pm_fee - r_sx * (1 - t)   (take on SX, take not-X on PM)
Both hinge on t - m, the premium SX takers pay over Polymarket.

This is a screen, not a verdict: PM points are a minute apart and h is assumed.
In-play rows are the least reliable here; the live recorder measures them properly.
"""

from __future__ import annotations

import argparse
import json
import os
import time
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from ..poly import PmClient
from ..sx import SxClient, parse_ts
from ..units import maker_hedge_edge, taker_arb_edge
from .common import Bet, match_bets, med, q

HALF_SPREADS = (0.005, 0.01, 0.02)
SX_FEES = (0.0, 0.02, 0.05)
MAX_AGE_S = {False: 180.0, True: 75.0}  # pregame, live


def price_at(points: list[tuple[int, float]], ts: float) -> tuple[float, float] | None:
    """(price, age_s) of the last point at or before ts."""
    lo, hi = 0, len(points)
    while lo < hi:
        mid = (lo + hi) // 2
        if points[mid][0] <= ts:
            lo = mid + 1
        else:
            hi = mid
    if lo == 0:
        return None
    t, p = points[lo - 1]
    return p, ts - t


def traffic(bets: list[Bet], hours: float) -> list[str]:
    out = ["## SX taker traffic", "", f"{len(bets)} single bets over {hours:.1f} h", ""]
    tot = sum(b.stake for b in bets)
    live = sum(b.stake for b in bets if b.live)
    out.append(
        f"- Volume ${tot:,.0f} (${tot / hours:,.0f}/h); in-play {live / tot:.0%} of $"
        if tot
        else "- no volume"
    )
    out.append(
        f"- Stake p50 ${med([b.stake for b in bets]):,.0f}, p90 ${q([b.stake for b in bets], 0.9):,.0f}"
    )
    out.append(
        f"- Mapped to Polymarket: {sum(b.stake for b in bets if b.mapped) / tot:.0%} of $"
        if tot
        else ""
    )
    out += [
        "",
        "| League | Type | Bets | $ | $/h | In-play $ | Mapped $ |",
        "|---|---|---|---|---|---|---|",
    ]
    g: dict[tuple, list[Bet]] = defaultdict(list)
    for b in bets:
        g[(b.league, b.type)].append(b)
    for (lg, ty), bs in sorted(g.items(), key=lambda kv: -sum(b.stake for b in kv[1]))[:25]:
        v = sum(b.stake for b in bs)
        out.append(
            f"| {lg} | {ty} | {len(bs)} | {v:,.0f} | {v / hours:,.0f} | "
            f"{sum(b.stake for b in bs if b.live) / v:.0%} | {sum(b.stake for b in bs if b.mapped) / v:.0%} |"
        )
    return out


def screen(rows: list[dict], theta: float) -> list[str]:
    out = ["", "## Maker vs taker screen (Polymarket 1-minute price as fair)", ""]
    out.append(
        f"Edge threshold {theta * 100:.1f}¢/share. Profit = edge x shares on bets clearing it, at 100% capture (upper bound)."
    )
    out.append("")
    out.append(
        "| Phase | Class | Bets | $ | med t-m (¢) | p10 / p90 (¢) | h (¢) | r_sx | Maker bets ≥θ | Maker $ ≥θ | Maker profit | Taker bets ≥θ | Taker profit |"
    )
    out.append("|---|---|---|---|---|---|---|---|---|---|---|---|---|")
    groups: dict[tuple, list[dict]] = defaultdict(list)
    for r in rows:
        groups[("in-play" if r["live"] else "pregame", r["class"])].append(r)
        groups[("in-play" if r["live"] else "pregame", "all")].append(r)
    for key in sorted(groups):
        rs = groups[key]
        dev = [100 * (r["t"] - r["m"]) for r in rs]
        for h in HALF_SPREADS:
            for fee in SX_FEES:
                if (h, fee) not in ((0.01, 0.0), (0.005, 0.0), (0.01, 0.02), (0.02, 0.0)):
                    continue
                mk = [(r, maker_hedge_edge(r["t"], min(0.999, r["m"] + h), fee)) for r in rs]
                tk = [(r, taker_arb_edge(r["t"], min(0.999, 1 - r["m"] + h), fee)) for r in rs]
                mk_hit = [(r, e) for r, e in mk if e >= theta]
                tk_hit = [(r, e) for r, e in tk if e >= theta]
                out.append(
                    f"| {key[0]} | {key[1]} | {len(rs)} | {sum(r['stake'] for r in rs):,.0f} | {med(dev):+.2f} | "
                    f"{q(dev, 0.1):+.1f} / {q(dev, 0.9):+.1f} | {h * 100:.1f} | {fee:.0%} | "
                    f"{len(mk_hit)} ({len(mk_hit) / len(rs):.0%}) | {sum(r['stake'] for r, _ in mk_hit):,.0f} | "
                    f"${sum(r['shares'] * e for r, e in mk_hit):,.0f} | "
                    f"{len(tk_hit)} ({len(tk_hit) / len(rs):.0%}) | ${sum(r['shares'] * e for r, e in tk_hit):,.0f} |"
                )
    return out


def main() -> None:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument("--hours", type=float, default=24.0, help="tape lookback")
    ap.add_argument("--theta", type=float, default=0.005, help="edge threshold per share")
    ap.add_argument("--out", default=os.environ.get("SXP_DATA", "data") + "/probe")
    ap.add_argument("--tape", help="reuse a saved tape.jsonl instead of downloading")
    a = ap.parse_args()

    now = time.time()
    out_dir = Path(a.out) / time.strftime("history-%Y%m%dT%H%MZ", time.gmtime(now))
    out_dir.mkdir(parents=True, exist_ok=True)
    sx, pm = SxClient(), PmClient()

    if a.tape:
        rows = [json.loads(x) for x in open(a.tape)]
    else:
        rows = []
        for i, r in enumerate(sx.tape(since_unix=now - a.hours * 3600)):
            rows.append(r)
            if i % 5000 == 0:
                print(f"tape rows {i}", flush=True)
    with open(out_dir / "tape.jsonl", "w") as f:
        for r in rows:
            f.write(json.dumps(r) + "\n")
    span_h = max(1e-6, (max(map(_bt, rows)) - min(map(_bt, rows))) / 3600) if rows else a.hours
    print(f"tape: {len(rows)} rows over {span_h:.1f} h", flush=True)

    bets = match_bets(rows, pm)
    mapped = [b for b in bets if b.mapped]
    print(f"mapped {len(mapped)}/{len(bets)} bets", flush=True)

    # Polymarket price history per token, over the window its bets need.
    need: dict[str, list[float]] = defaultdict(list)
    for b in mapped:
        need[b.mapped.token_x].append(b.bet_ts)

    def fetch(tok: str):
        ts = need[tok]
        try:
            return tok, pm.price_history(tok, min(ts) - 900, max(ts) + 60)
        except Exception:
            return tok, []

    hist: dict[str, list] = {}
    with ThreadPoolExecutor(8) as ex:
        for i, (tok, pts) in enumerate(ex.map(fetch, list(need))):
            hist[tok] = pts
            if i % 200 == 0:
                print(f"pm history {i}/{len(need)}", flush=True)

    scored = []
    for b in mapped:
        pa = price_at(hist.get(b.mapped.token_x, []), b.bet_ts)
        if not pa or pa[1] > MAX_AGE_S[b.live] or not (0.02 <= pa[0] <= 0.98):
            continue
        scored.append(
            {
                "trade_id": b.trade_id,
                "league": b.league,
                "type": b.type,
                "label": b.label,
                "class": b.sport_class,
                "live": b.live,
                "t": b.t,
                "m": pa[0],
                "age_s": pa[1],
                "stake": b.stake,
                "shares": b.shares,
                "pm_type": b.mapped.pm_type,
                "pm_delay_s": b.mapped.delay_s,
                "bet_ts": b.bet_ts,
                "game_ts": b.game_ts,
            }
        )
    with open(out_dir / "scored.jsonl", "w") as f:
        for r in scored:
            f.write(json.dumps(r) + "\n")
    print(f"scored {len(scored)} bets with a fresh PM price", flush=True)

    lines = [
        f"# SX maker-vs-taker screen, {time.strftime('%Y-%m-%d %H:%M UTC', time.gmtime(now))}",
        "",
    ]
    lines += traffic(bets, span_h)
    lines += screen(scored, a.theta)
    (out_dir / "summary.md").write_text("\n".join(lines) + "\n")
    print("\n".join(lines))
    print(f"\nwritten to {out_dir}")


def _bt(r: dict) -> float:
    return parse_ts(r["betTime"])


if __name__ == "__main__":
    main()
