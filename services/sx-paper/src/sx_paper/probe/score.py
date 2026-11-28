"""One scoring rule for the maker-vs-taker probe, shared by the live UI and the offline report."""

from __future__ import annotations

import math
import statistics as st
from collections import defaultdict
from collections.abc import Callable
from dataclasses import dataclass

from ..units import maker_hedge_edge, sx_prob, sx_usdc, taker_arb_edge
from .common import US_SPORTS

SOCCER = 5

# PRE-REGISTERED (PLAN.md §2.3). Changing these after seeing data voids the run.
GATE_FILLS, GATE_EVENTS, GATE_MEAN_C, GATE_T = 300, 50, 0.50, 2.0


@dataclass(frozen=True)
class Params:
    react_ms: float = 250.0
    theta: float = 0.005
    sx_maker_fee: float = 0.0
    sx_taker_fee: float = 0.0
    capture: float = 0.25


# top(token, unix_s) -> (t_ns, best_bid, best_ask, bid_size, ask_size) | None
TopFn = Callable[[str, float], tuple | None]


def delay_ms(meta: dict, sport_id, league_id, live: bool) -> int:
    bd = meta.get("bettingDelay", {})
    if not live:
        return int(bd.get("pregameMsDefault", 0))
    if str(league_id) in bd.get("leagueIdToMs", {}):
        return int(bd["leagueIdToMs"][str(league_id)])
    if str(sport_id) in bd.get("sportIdToMs", {}):
        return int(bd["sportIdToMs"][str(sport_id)])
    return int(bd.get("liveMsDefault", 0))


def tstat(xs: list[float]) -> float:
    if len(xs) < 3:
        return float("nan")
    sd = st.pstdev(xs)
    return st.mean(xs) / (sd / math.sqrt(len(xs))) if sd > 0 else float("nan")


def needs_until(bet_ts: float, m: dict, p: Params) -> float:
    """Latest instant the core score reads (markouts excluded)."""
    return bet_ts + p.react_ms / 1000 + m["delay_s"]


def score_bet(
    row: dict,
    m: dict,
    meta: dict,
    top: TopFn,
    p: Params,
    bet_ts: float,
    live: bool,
    fill_time: str = "bet",
    with_marks: bool = True,
) -> dict | None:
    """Score one SX taker bet on a mapped market. None if a needed PM book is missing."""
    d = delay_ms(meta, m["sportId"], m["leagueId"], live) / 1000
    T = bet_ts + (d if fill_time == "bet+delay" else 0.0)
    react = p.react_ms / 1000
    t = sx_prob(row["weightedAverageOdds"])
    before = top(m["token_x"], T - react)
    hedge = top(m["token_x"], T + react + m["delay_s"])
    notx = top(m["token_not_x"], T)
    if not before or not hedge:
        return None
    stake = sx_usdc(row["totalStake"])
    shares = stake / t
    e_before = maker_hedge_edge(t, before[2], p.sx_maker_fee)
    e_real = maker_hedge_edge(t, hedge[2], p.sx_maker_fee)
    rec = {
        "tradeId": row["tradeId"],
        "eventId": m.get("eventId"),
        "league": m["league"],
        "type": m["type"],
        "label": row.get("outcomeLabel"),
        "live": live,
        "class": "soccer" if m["sportId"] == SOCCER else US_SPORTS.get(m["sportId"], "other"),
        "t": t,
        "stake": stake,
        "shares": shares,
        "T": T,
        "sx_delay_s": d,
        "pm_delay_s": m["delay_s"],
        "ask_before": before[2],
        "ask_hedge": hedge[2],
        "ask_size_hedge": hedge[4],
        "edge_before": e_before,
        "edge_real": e_real,
        "quote_ok": e_before >= p.theta,
        "depth_ok": (hedge[4] or 0) >= shares * p.capture,
        "taker_edge": taker_arb_edge(t, notx[2], p.sx_taker_fee) if notx and notx[2] else None,
    }
    if with_marks:
        for h in (5, 30, 60):
            r = top(m["token_x"], T + h)
            rec[f"mark{h}"] = ((r[1] + r[2]) / 2 - t) if r and r[1] is not None else None
    return rec


class Tally:
    """Running aggregates by (phase, class) plus the pre-registered gate."""

    def __init__(self, p: Params) -> None:
        self.p = p
        self.rows: dict[tuple, list[dict]] = defaultdict(list)

    def add(self, rec: dict) -> None:
        ph = "in-play" if rec["live"] else "pregame"
        for k in ((ph, rec["class"]), (ph, "all"), ("both", "all")):
            self.rows[k].append(rec)

    def group(self, key: tuple) -> dict:
        rs = self.rows.get(key, [])
        ok = [r for r in rs if r["quote_ok"]]
        e = [100 * r["edge_real"] for r in ok]
        tk = [r for r in rs if r["taker_edge"] is not None]
        return {
            "phase": key[0],
            "class": key[1],
            "fills": len(rs),
            "quote_up": len(ok),
            "mean_c": st.mean(e) if e else None,
            "t": tstat(e) if len(e) >= 3 else None,
            "neg_share": (sum(x < 0 for x in e) / len(e)) if e else None,
            "depth_ok": (sum(r["depth_ok"] for r in ok) / len(ok)) if ok else None,
            "profit": sum(r["edge_real"] * r["shares"] * self.p.capture for r in ok),
            "events": len({r["eventId"] for r in ok}),
            "taker_hits": sum(r["taker_edge"] >= self.p.theta for r in tk),
            "taker_n": len(tk),
        }

    def groups(self) -> list[dict]:
        return [self.group(k) for k in sorted(self.rows)]

    def gate(self) -> dict:
        g = self.group(("both", "all"))
        mean, t = g["mean_c"], g["t"]
        passed = (
            g["quote_up"] >= GATE_FILLS
            and g["events"] >= GATE_EVENTS
            and mean is not None
            and mean >= GATE_MEAN_C
            and t is not None
            and t >= GATE_T
        )
        return {
            "quote_up": g["quote_up"],
            "need_fills": GATE_FILLS,
            "events": g["events"],
            "need_events": GATE_EVENTS,
            "mean_c": mean,
            "need_mean_c": GATE_MEAN_C,
            "t": t,
            "need_t": GATE_T,
            "pass": passed,
        }
