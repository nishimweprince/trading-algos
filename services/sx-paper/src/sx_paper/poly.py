"""Read-only Polymarket (international) access: Gamma events, CLOB price history.

Reads work from any host; the geoblock applies to orders only. Gamma serves
/events pages with limit > 50 gzip-only, which httpx handles.
"""

from __future__ import annotations

import datetime as dt
import json

import httpx

GAMMA = "https://gamma-api.polymarket.com"
CLOB = "https://clob.polymarket.com"
WS_MARKET = "wss://ws-subscriptions-clob.polymarket.com/ws/market"
UA = {"User-Agent": "sx-paper-research", "Accept-Encoding": "gzip"}

GAME_TYPES = ("moneyline", "spreads", "totals")


def iso(ts: float) -> str:
    return dt.datetime.fromtimestamp(ts, dt.UTC).strftime("%Y-%m-%dT%H:%M:%SZ")


class PmClient:
    def __init__(self, timeout: float = 30.0) -> None:
        self.http = httpx.Client(headers=UA, timeout=timeout)

    def events(self, series_id: int, t0: float, t1: float) -> list[dict]:
        """Game events in a series whose game time (Gamma endDate) is in [t0, t1]."""
        out: list[dict] = []
        offset = 0
        while True:
            r = self.http.get(
                f"{GAMMA}/events",
                params={
                    "series_id": series_id,
                    "end_date_min": iso(t0),
                    "end_date_max": iso(t1),
                    "limit": 100,
                    "offset": offset,
                },
            )
            r.raise_for_status()
            page = r.json()
            out += page
            if len(page) < 100:
                return out
            offset += 100

    def price_history(self, token_id: str, t0: float, t1: float) -> list[tuple[int, float]]:
        """CLOB price points at 1-minute fidelity: [(unix_s, p)], sorted."""
        r = self.http.get(
            f"{CLOB}/prices-history",
            params={"market": token_id, "startTs": int(t0), "endTs": int(t1), "fidelity": 1},
        )
        r.raise_for_status()
        return sorted((int(h["t"]), float(h["p"])) for h in r.json().get("history", []))


def game_markets(event: dict) -> list[dict]:
    """The moneyline / spread / total markets of an event, normalised.

    Each row: {type, line, outcomes[2], tokens[2], question, group, delay_s, condition_id}.
    `group` is Gamma's groupItemTitle (the team, or "Draw (...)", on soccer 3-way rows).
    First-half and team-total variants are excluded.
    """
    rows = []
    for m in event.get("markets", []):
        smt = m.get("sportsMarketType")
        if smt not in GAME_TYPES:
            continue
        q = m.get("question", "")
        if any(s in q for s in ("1H", "1st Half", "First Half", "Team Total")):
            continue
        try:
            outcomes = (
                json.loads(m["outcomes"]) if isinstance(m["outcomes"], str) else m["outcomes"]
            )
            tokens = (
                json.loads(m["clobTokenIds"])
                if isinstance(m["clobTokenIds"], str)
                else m["clobTokenIds"]
            )
        except (KeyError, TypeError, ValueError):
            continue
        if len(outcomes) != 2 or len(tokens) != 2:
            continue
        rows.append(
            {
                "type": smt,
                "line": float(m["line"]) if m.get("line") is not None else None,
                "outcomes": outcomes,
                "tokens": tokens,
                "question": q,
                "group": m.get("groupItemTitle") or "",
                "delay_s": float(m.get("secondsDelay") or 0),
                "condition_id": m.get("conditionId"),
            }
        )
    return rows
