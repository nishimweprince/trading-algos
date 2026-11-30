"""SX Bet in the venues service: catalog + public taker tape (the book needs a key).

SX outcomes join the cross-venue catalog (so coverage counts them) but carry no quotes.
Each new taker fill is scored as a maker hedge against every other venue that lists the
same canonical contract (recorder.hedge_quality).
"""

from __future__ import annotations

import time

import httpx

from ..guarantee import REFUND, Contract
from ..match import SOCCER, SX_LEAGUE_SPORT, SX_LEAGUE_TO_PM_SERIES, name_score, parse_sx
from ..sx import BASE, parse_ts
from .base import FEE_PROFIT, Health, VenueMarket

SPORT_NAME = {1: "basketball", 2: "hockey", 8: "football", 5: "soccer"}


def _side(team: str, t1: str, t2: str) -> str | None:
    s1, s2 = name_score(team, t1), name_score(team, t2)
    if max(s1, s2) < 0.5 or s1 == s2:
        return None
    return "home" if s1 > s2 else "away"


def sx_contract(row: dict, sport: str) -> Contract | None:
    """Canonical-ish contract for an SX outcome (sides relative to teamOne/teamTwo)."""
    leg = parse_sx(row)
    if leg is None:
        return None
    t1, t2 = row.get("teamOneName", ""), row.get("teamTwoName", "")
    if leg.kind == "draw":
        return Contract("draw", neg=leg.neg)
    side = _side(leg.team, t1, t2) if leg.team else None
    if leg.kind in ("win", "ml", "spread") and not side:
        return None
    if leg.kind == "win":
        return Contract("win", side=side, neg=leg.neg)
    if leg.kind == "ml":
        # SX "12 incl. OT" voids on a tie where ties exist (football).
        return Contract("ml", side=side, void_on_tie=sport == "football")
    if leg.kind == "spread":
        return Contract("spread", side=side, line=leg.line)
    if leg.kind == "total":
        return Contract("total", line=leg.line, over=leg.over)
    return None


class SxTape:
    name = "sx"
    tick_s = 2.0

    def __init__(self) -> None:
        self.health = Health(note="tradable; catalog + public taker tape (book needs an API key)")
        self.league_ids: dict[int, tuple[str, str]] = {}  # id -> (label, sport)
        self.seen: dict[str, None] = {}
        self.fills: list[dict] = []  # drained by the recorder
        self.t_start = time.time()

    async def _get(self, http: httpx.AsyncClient, path: str, **params) -> dict:
        r = await http.get(
            f"{BASE}{path}", params={k: v for k, v in params.items() if v is not None}
        )
        self.health.requests += 1
        r.raise_for_status()
        self.health.last_ok = time.time()
        return r.json()["data"]

    async def discover(self, http: httpx.AsyncClient, t0: float, t1: float) -> list[VenueMarket]:
        out: list[VenueMarket] = []
        try:
            if not self.league_ids:
                for lg in await self._get(http, "/leagues"):
                    want = SX_LEAGUE_SPORT.get(lg.get("label"), SOCCER)
                    if lg.get("label") in SX_LEAGUE_TO_PM_SERIES and lg.get("sportId") == want:
                        self.league_ids[lg["leagueId"]] = (lg["label"], SPORT_NAME[want])
            for lid, (_label, sport) in self.league_ids.items():
                key = None
                while True:
                    d = await self._get(
                        http, "/markets/active", leagueId=lid, pageSize=100, paginationKey=key
                    )
                    for m in d.get("markets", []):
                        gt = float(m.get("gameTime") or 0)
                        if not (t0 <= gt <= t1):
                            continue
                        for one, lab in (
                            (True, m.get("outcomeOneName")),
                            (False, m.get("outcomeTwoName")),
                        ):
                            row = {**m, "outcomeLabel": lab, "isParlay": False}
                            c = sx_contract(row, sport)
                            if c is None:
                                continue
                            out.append(
                                VenueMarket(
                                    venue="sx",
                                    sport=sport,
                                    team1=m.get("teamOneName", ""),
                                    team2=m.get("teamTwoName", ""),
                                    start=gt,
                                    contract=c,
                                    key=f"{m['marketHash']}:{1 if one else 2}",
                                    ref=m["marketHash"],
                                    label=lab or "",
                                    fee_kind=FEE_PROFIT,
                                    fee_rate=0.0,
                                    cancel_pay=REFUND,
                                    tradable=True,
                                )
                            )
                    key = d.get("nextKey")
                    if not key or not d.get("markets"):
                        break
        except Exception as e:
            self.health.errors += 1
            self.health.last_error = type(e).__name__
        self.health.markets = len({vm.ref for vm in out})
        return out

    async def poll(self, http: httpx.AsyncClient, now: float) -> dict:
        try:
            rows = (await self._get(http, "/trades-v3/public", perPage=100))["trades"]
        except Exception as e:
            self.health.errors += 1
            self.health.last_error = type(e).__name__
            return {}
        for r in reversed(rows):
            if r["tradeId"] in self.seen:
                continue
            self.seen[r["tradeId"]] = None
            if r.get("isParlay") or parse_ts(r["betTime"]) < self.t_start + 10:
                continue
            self.fills.append({**r, "t_rx": now})
        while len(self.seen) > 20000:
            self.seen.pop(next(iter(self.seen)))
        return {}
