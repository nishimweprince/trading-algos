"""Polymarket (international CLOB) hedge leg: FAK buys through py-clob-client.

Orders are geoblocked from the US and France, so this runs on the Dublin host; `check()`
asks polymarket.com/api/geoblock before anything is armed. py-clob-client is synchronous
(requests), so calls run in a worker thread.

A hedge is a FAK (fill-and-kill) BUY of outcome X at a limit price: it takes what rests at
or below the limit and cancels the rest. Sports markets can hold orders (secondsDelay, 1 s
on soccer): such an order answers status "delayed", and its matched size is read back with
get_order.
"""

from __future__ import annotations

import asyncio
import math
import os
import time
from dataclasses import dataclass
from typing import Protocol

import httpx

from ..poly import CLOB

POLYGON = 137
GEOBLOCK_URL = "https://polymarket.com/api/geoblock"
# The geoblock endpoint answers blocked=true for these too, but Polymarket's docs
# (docs.polymarket.com/developers/CLOB/geoblock) list them as close-only on the frontend
# only: API orders are accepted. Malta is sports-only, which is all this trades.
API_OK_COUNTRIES = frozenset({"IE", "JP", "KR", "MT", "NL"})


def geoblock_ok(g: dict) -> bool:
    """True if API orders are accepted from the host the geoblock answer describes."""
    return not g.get("blocked") or str(g.get("country") or "").upper() in API_OK_COUNTRIES


@dataclass
class HedgeFill:
    shares: float  # shares of X bought
    avg_price: float | None  # USDC per share (None if nothing filled)
    order_id: str | None = None
    status: str = ""
    error: str | None = None
    ms: float = 0.0


class PmVenue(Protocol):
    min_shares: float

    async def buy(self, token: str, shares: float, limit: float, on_sent=None) -> HedgeFill: ...


def tick_floor(p: float, tick: float) -> float:
    return round(math.floor(p / tick + 1e-9) * tick, 6)


class PmTrader:
    def __init__(
        self, private_key: str, funder: str | None, sig_type: int, min_shares: float = 5.0
    ) -> None:
        from py_clob_client.client import ClobClient

        self.client = ClobClient(
            CLOB, chain_id=POLYGON, key=private_key, signature_type=sig_type, funder=funder
        )
        self.sig_type = sig_type
        self.min_shares = min_shares
        self.ready = False
        self.stats = {"orders": 0, "errors": 0, "delayed": 0}
        self.lat: list[float] = []
        # token -> (tick size str, neg_risk, fee bps). Orders are built from this cache so a
        # hedge makes no network call before its POST (client.create_order re-fetches the
        # tick size every 5 min).
        self.meta: dict[str, tuple[str, bool, int]] = {}

    def _init_creds(self) -> None:
        creds = self.client.create_or_derive_api_creds()
        self.client.set_api_creds(creds)
        self.ready = True

    async def start(self) -> None:
        await asyncio.to_thread(self._init_creds)

    async def check(self) -> dict:
        """Geoblock + balance. Raises if orders would be refused from this host."""
        async with httpx.AsyncClient(timeout=10) as h:
            g = (await h.get(GEOBLOCK_URL)).json()
        if not geoblock_ok(g):
            raise RuntimeError(f"Polymarket geoblocked from this host: {g.get('country')}")
        return {"geoblock": g, "balance_usdc": await self.balance()}

    async def balance(self) -> float | None:
        from py_clob_client.clob_types import AssetType, BalanceAllowanceParams

        def _b():
            return self.client.get_balance_allowance(
                BalanceAllowanceParams(
                    asset_type=AssetType.COLLATERAL, signature_type=self.sig_type
                )
            )

        try:
            r = await asyncio.to_thread(_b)
            return int(r.get("balance", 0)) / 1e6
        except Exception:
            return None

    def _meta(self, token: str) -> tuple[str, bool, int]:
        m = self.meta.get(token)
        if m is None:  # network: only for a token that was never warmed
            m = (
                str(self.client.get_tick_size(token)),
                bool(self.client.get_neg_risk(token)),
                int(self.client.get_fee_rate_bps(token) or 0),
            )
            self.meta[token] = m
        return m

    async def warm(self, token: str) -> None:
        """Cache tick size, neg-risk flag and fee rate so a hedge never waits on them."""
        try:
            await asyncio.to_thread(self._meta, token)
        except Exception:
            pass

    def _buy(self, token: str, shares: float, limit: float, on_sent=None) -> HedgeFill:
        from py_clob_client.clob_types import CreateOrderOptions, OrderArgs, OrderType

        t0 = time.perf_counter()
        tick, neg_risk, fee = self._meta(token)
        px = tick_floor(limit, float(tick))
        size = math.floor(shares * 100) / 100
        if px <= 0 or size <= 0:
            return HedgeFill(0.0, None, status="skip", error="size/price")
        try:
            order = self.client.builder.create_order(
                OrderArgs(token_id=token, price=px, size=size, side="BUY", fee_rate_bps=fee),
                CreateOrderOptions(tick_size=tick, neg_risk=neg_risk),
            )
            if on_sent:
                on_sent()
            r = self.client.post_order(order, OrderType.FAK)
        except Exception as e:  # "no orders found to match" is a plain zero fill
            msg = str(e)
            zero = "no orders found" in msg.lower() or "no match" in msg.lower()
            if not zero:
                self.stats["errors"] += 1
                if "tick" in msg.lower() or "fee" in msg.lower():
                    self.meta.pop(token, None)  # stale market params: re-read next time
            return HedgeFill(
                0.0,
                None,
                status="nomatch" if zero else "error",
                error=None if zero else msg[:300],
                ms=(time.perf_counter() - t0) * 1000,
            )
        self.stats["orders"] += 1
        oid = r.get("orderID") or r.get("orderId")
        status = str(r.get("status", "")).lower()
        if not r.get("success", True) and r.get("errorMsg"):
            return HedgeFill(
                0.0, None, oid, status, r.get("errorMsg"), (time.perf_counter() - t0) * 1000
            )
        shares_got, cost = _amounts(r)
        if status == "delayed" or (shares_got is None and oid):
            self.stats["delayed"] += status == "delayed"
            shares_got, cost = self._wait(oid, px)
        avg = cost / shares_got if shares_got and cost else (px if shares_got else None)
        return HedgeFill(
            shares_got or 0.0, avg, oid, status, None, (time.perf_counter() - t0) * 1000
        )

    def _wait(self, oid: str, px: float, max_s: float = 4.0) -> tuple[float, float]:
        t_end = time.time() + max_s
        got = 0.0
        while time.time() < t_end:
            try:
                o = self.client.get_order(oid)
                got = float(o.get("size_matched") or 0)
                if str(o.get("status", "")).upper() not in ("DELAYED", "LIVE", ""):
                    break
            except Exception:
                pass
            time.sleep(0.25)
        return got, got * px  # avg unknown: the limit is an upper bound

    async def buy(self, token: str, shares: float, limit: float, on_sent=None) -> HedgeFill:
        f = await asyncio.to_thread(self._buy, token, shares, limit, on_sent)
        self.lat = (self.lat + [f.ms])[-500:]
        return f


def _amounts(r: dict) -> tuple[float | None, float | None]:
    """BUY response: makingAmount = USDC paid, takingAmount = shares received."""
    try:
        mk, tk = r.get("makingAmount"), r.get("takingAmount")
        if mk in (None, "") or tk in (None, ""):
            return None, None
        return float(tk), float(mk)
    except (TypeError, ValueError):
        return None, None


class SimPm:
    """Shadow hedge: walks the live Polymarket asks we hold, up to the limit. No orders."""

    def __init__(self, books, min_shares: float = 5.0) -> None:
        self.books = books  # live.feeds.PmBooks
        self.min_shares = min_shares
        self.lat: list[float] = []

    async def buy(self, token: str, shares: float, limit: float, on_sent=None) -> HedgeFill:
        if on_sent:
            on_sent()
        b = self.books.books.get(token)
        if not b:
            return HedgeFill(0.0, None, status="nobook")
        got, cost = 0.0, 0.0
        for px in sorted(b.asks):
            if px > limit + 1e-9 or got >= shares:
                break
            take = min(b.asks[px], shares - got)
            got += take
            cost += take * px
        return HedgeFill(got, cost / got if got else None, "sim", "sim")


def from_env() -> PmTrader | None:
    pk = os.environ.get("PM_PRIVATE_KEY")
    if not pk:
        return None
    return PmTrader(
        pk,
        os.environ.get("PM_FUNDER") or None,
        int(os.environ.get("PM_SIG_TYPE", "1")),
        float(os.environ.get("PM_MIN_SHARES", "5")),
    )
