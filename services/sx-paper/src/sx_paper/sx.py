"""Minimal read-only SX Bet client. Public routes only: no API key, no orders."""

from __future__ import annotations

import datetime as dt
from collections.abc import Iterator

import httpx

BASE = "https://api.sx.bet"
UA = {"User-Agent": "sx-paper-research"}


def parse_ts(s: str) -> float:
    """ISO-8601 'Z' timestamp -> unix seconds."""
    return dt.datetime.fromisoformat(s.replace("Z", "+00:00")).timestamp()


class SxClient:
    def __init__(self, base: str = BASE, timeout: float = 30.0) -> None:
        self.http = httpx.Client(base_url=base, headers=UA, timeout=timeout)

    def _get(self, path: str, **params) -> dict:
        r = self.http.get(path, params={k: v for k, v in params.items() if v is not None})
        r.raise_for_status()
        return r.json()["data"]

    def metadata(self) -> dict:
        return self._get("/metadata/obv3")

    def betting_delay_ms(
        self, sport_id: int | None, league_id: int | None, live: bool, meta: dict | None = None
    ) -> int:
        """Taker delay as SX resolves it.

        Live: league, then sport, then the live default. Pregame: the pregame default.
        """
        bd = (meta or self.metadata())["bettingDelay"]
        if not live:
            return int(bd.get("pregameMsDefault", 0))
        if league_id is not None and str(league_id) in bd.get("leagueIdToMs", {}):
            return int(bd["leagueIdToMs"][str(league_id)])
        if sport_id is not None and str(sport_id) in bd.get("sportIdToMs", {}):
            return int(bd["sportIdToMs"][str(sport_id)])
        return int(bd.get("liveMsDefault", 0))

    def active_markets(self, league_id: int) -> list[dict]:
        out, key = [], None
        while True:
            d = self._get("/markets/active", leagueId=league_id, pageSize=100, paginationKey=key)
            out += d.get("markets", [])
            key = d.get("nextKey")
            if not key or not d.get("markets"):
                return out

    def leagues(self) -> list[dict]:
        return self._get("/leagues")

    def tape(self, since_unix: float | None = None, max_pages: int = 10_000) -> Iterator[dict]:
        """Public taker tape, newest first, until a row older than `since_unix`."""
        key = None
        for _ in range(max_pages):
            d = self._get("/trades-v3/public", perPage=100, nextKey=key)
            for t in d["trades"]:
                if since_unix is not None and parse_ts(t["betTime"]) < since_unix:
                    return
                yield t
            key = d.get("nextKey")
            if not key:
                return

    def tape_page(self) -> list[dict]:
        """The newest 100 taker bets (live polling)."""
        return self._get("/trades-v3/public", perPage=100)["trades"]
