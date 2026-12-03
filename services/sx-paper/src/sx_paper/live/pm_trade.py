"""Polymarket (international CLOB) hedge leg: FAK buys through `polymarket-client`.

Polymarket V2 (late 2026) moved collateral to pUSD, changed the signed order format and added
the Deposit Wallet type; py-clob-client orders are refused ("invalid order version"). The
unified SDK (`polymarket-client`, import `polymarket`) signs for whichever exchange a market
lives on and derives the wallet type (EOA, POLY_PROXY, GNOSIS_SAFE, DEPOSIT_WALLET) from the
`wallet` address, so `PM_SIG_TYPE` is no longer needed.

Orders are geoblocked from the US and France, so this runs on the Dublin host; `check()`
asks polymarket.com/api/geoblock before anything is armed.

A hedge is the SDK's FAK market BUY with `max_price`: spend `shares * limit` pUSD (2 dp, the
exchange's FAK precision), never paying above `limit`; what does not match is cancelled. At a
better ask it buys a few more shares than asked (at most about one tick's worth). Sports
markets can hold orders (secondsDelay, 1 s on soccer): such an order answers status
"delayed", and its matched size is read back with get_order. Tick size, neg-risk and fees are
cached by the SDK for 10 min per market; `warm()` fills that cache so a hedge's only network
call is its POST.
"""

from __future__ import annotations

import asyncio
import math
import os
import time
from dataclasses import dataclass
from decimal import Decimal
from typing import Any, Protocol

import httpx

from ..units import pm_taker_fee

GEOBLOCK_URL = "https://polymarket.com/api/geoblock"
# The geoblock endpoint answers blocked=true for these too, but Polymarket's docs
# (docs.polymarket.com/developers/CLOB/geoblock) list them as close-only on the frontend
# only: API orders are accepted. Malta is sports-only, which is all this trades.
API_OK_COUNTRIES = frozenset({"IE", "JP", "KR", "MT", "NL"})
SIG_TYPES = {"EOA": 0, "POLY_PROXY": 1, "GNOSIS_SAFE": 2, "DEPOSIT_WALLET": 3}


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


def hedge_amount(shares: float, limit: float) -> float:
    """pUSD to spend for `shares` at `limit`, floored to the cent (FAK BUY precision)."""
    return math.floor(shares * limit * 100 + 1e-9) / 100


def book_cost(asks: dict | None, shares: float, limit: float) -> tuple[float, float]:
    """Walk `asks` (price -> size) up to `limit`: (shares available, pUSD they cost)."""
    got = cost = 0.0
    for px in sorted(asks or {}):
        if px > limit + 1e-9 or got >= shares:
            break
        take = min(asks[px], shares - got)
        got += take
        cost += take * px
    return got, cost


def spend_for(shares: float, limit: float, asks: dict | None) -> float:
    """pUSD for a FAK market BUY of `shares`.

    A market BUY is sized in pUSD, so spending shares x limit buys MORE than `shares` whenever
    the book is below the limit (12-03: 7.32 bought for a 6.35-share fill). Spend what the
    book we hold says `shares` cost; shares past the book's depth up to the limit are priced
    at the limit. A book that moved up since gives fewer shares (the hedge loop retries the
    rest); one that moved down gives a few too many. Never below $1 (Polymarket's minimum)
    when shares x limit itself reaches $1."""
    full = hedge_amount(shares, limit)
    if not asks:
        return full
    got, cost = book_cost(asks, shares, limit)
    cost += (shares - got) * limit
    amt = math.floor(cost * 100 + 1e-9) / 100
    if full >= 1.0:
        amt = max(amt, 1.0)
    return min(full, amt)


class PmTrader:
    def __init__(
        self,
        private_key: str,
        wallet: str | None,
        min_shares: float = 5.0,
        sig_type: int | None = None,
        client: Any = None,
    ) -> None:
        self._pk = private_key
        self.wallet = wallet
        self.min_shares = min_shares
        self.sig_type_env = sig_type  # PM_SIG_TYPE, only compared with the derived type
        self.client = client  # polymarket.AsyncSecureClient (or a test fake)
        self.wallet_type: str | None = None
        self.ready = False
        self.stats = {"orders": 0, "errors": 0, "delayed": 0}
        self.lat: list[float] = []
        self.sign_ms: list[float] = []
        self.ticks: dict[str, float] = {}  # token -> tick size; max_price must sit on the grid
        self.books: Any = None  # live.feeds.PmBooks, set by main: sizes the pUSD spend

    async def start(self) -> None:
        if self.client is None:
            from polymarket import AsyncSecureClient

            self.client = await AsyncSecureClient.create(
                private_key=self._pk, wallet=self.wallet or None
            )
        self.wallet_type = str(self.client.wallet_type)
        self.ready = True

    def sig_type_warning(self) -> str | None:
        want = SIG_TYPES.get(self.wallet_type or "")
        if self.sig_type_env is None or want is None or want == self.sig_type_env:
            return None
        return (
            f"PM_SIG_TYPE={self.sig_type_env} but the wallet is {self.wallet_type} "
            f"(type {want}); the SDK uses {want}"
        )

    async def check(self) -> dict:
        """Geoblock, wallet, pUSD balance and allowances. Raises if orders would be refused."""
        async with httpx.AsyncClient(timeout=10) as h:
            g = (await h.get(GEOBLOCK_URL)).json()
        if not geoblock_ok(g):
            raise RuntimeError(f"Polymarket geoblocked from this host: {g.get('country')}")
        out: dict[str, Any] = {
            "geoblock": g,
            "wallet": str(self.client.wallet),
            "wallet_type": self.wallet_type,
        }
        ba = await self.client.get_balance_allowance(asset_type="COLLATERAL")
        out["balance_pusd"] = int(ba.balance) / 1e6
        out["allowances_missing"] = sorted(k for k, v in ba.allowances.items() if int(v) <= 0)
        # Some spenders may not matter for this market type; none approved means unapproved.
        out["allowances_ok"] = any(int(v) > 0 for v in ba.allowances.values())
        w = self.sig_type_warning()
        if w:
            out["warning"] = w
        return out

    async def balance(self) -> float | None:
        try:
            ba = await self.client.get_balance_allowance(asset_type="COLLATERAL")
            return int(ba.balance) / 1e6
        except Exception:
            return None

    async def approve(self) -> None:
        """Grant the missing V2 trading approvals (gasless relayer for proxy/deposit wallets;
        an EOA pays gas). Already-granted ones are skipped. Never called by the trader."""
        await self.client.setup_trading_approvals()

    async def _sign(self, token: str, amount: float, limit: float):
        t0 = time.perf_counter()
        signed = await self.client.create_market_order(
            token_id=token,
            side="BUY",
            amount=Decimal(f"{amount:.2f}"),
            max_price=Decimal(str(limit)),
            order_type="FAK",
        )
        self.sign_ms = (self.sign_ms + [(time.perf_counter() - t0) * 1000])[-500:]
        return signed

    async def _tick(self, token: str) -> float:
        t = self.ticks.get(token)
        if t is None:  # network once per token; the SDK caches the market for 10 min
            ctx = self.client._ctx  # pinned polymarket-client 0.20.x internals
            info = await ctx.order_metadata.resolve_market(ctx, token_id=token)
            t = self.ticks[token] = float(info.tick_size)
        return t

    async def warm(self, token: str) -> None:
        """Read the tick and sign (never post) a throwaway order, which fills the SDK's
        market cache for `token`, so a hedge's only network call is its POST."""
        try:
            await self._tick(token)
            await self._sign(token, 1.0, 0.5)
        except Exception:
            pass

    async def buy(self, token: str, shares: float, limit: float, on_sent=None) -> HedgeFill:
        f = await self._buy(token, shares, limit, on_sent)
        self.lat = (self.lat + [f.ms])[-500:]
        return f

    async def _buy(self, token: str, shares: float, limit: float, on_sent=None) -> HedgeFill:
        from polymarket.errors import PolymarketError

        t0 = time.perf_counter()

        def ms() -> float:
            return (time.perf_counter() - t0) * 1000

        try:
            tick = await self._tick(token)
        except Exception as e:
            self.stats["errors"] += 1
            return HedgeFill(0.0, None, status="error", error=f"tick: {e}"[:300], ms=ms())
        px = min(tick_floor(limit, tick), round(1 - tick, 6))
        b = self.books.books.get(token) if self.books is not None else None
        amount = spend_for(shares, px, b.asks if b else None)
        if px < tick or amount <= 0:
            return HedgeFill(0.0, None, status="skip", error="size/price")

        try:
            signed = await self._sign(token, amount, px)
            if on_sent:
                on_sent()
            r = await self.client.post_order(signed)
        except PolymarketError as e:
            if "no orders found to match" in str(e).lower():  # HTTP 400 form of a zero fill
                self.stats["orders"] += 1
                return HedgeFill(0.0, None, status="nomatch", ms=ms())
            self.stats["errors"] += 1
            if "tick" in str(e).lower():
                self.ticks.pop(token, None)  # tick changed: re-read next time
            return HedgeFill(
                0.0, None, status="error", error=f"{type(e).__name__}: {e}"[:300], ms=ms()
            )
        except Exception as e:  # never let a hedge raise into the engine
            self.stats["errors"] += 1
            return HedgeFill(
                0.0, None, status="error", error=f"{type(e).__name__}: {e}"[:300], ms=ms()
            )
        self.stats["orders"] += 1
        if not r.ok:
            if r.code == "fak_not_filled":  # a plain zero fill
                return HedgeFill(0.0, None, status="nomatch", ms=ms())
            self.stats["errors"] += 1
            return HedgeFill(0.0, None, status=r.code, error=r.message[:300], ms=ms())
        oid = str(r.order_id)
        got, cost = float(r.taking_amount), float(r.making_amount)
        if r.status == "delayed" or got <= 0:
            self.stats["delayed"] += r.status == "delayed"
            got = await self._wait(oid)
            # avg unknown here. A FAK BUY spends at most `amount`, and all of it when it
            # matches in full (12-03: exact on all 3 live hedges); got x px over-states it
            # whenever the book was below the limit. engine.hedge books the trades later.
            cost = min(amount, got * px)
        avg = cost / got if got > 0 else None
        return HedgeFill(got, avg, oid, r.status, None, ms())

    async def trade_cost(self, order_id: str, token: str) -> tuple[float, float, float] | None:
        """(pUSD paid, shares, fee) from our trades as taker for `order_id`; None if none yet."""
        cost = size = fee = 0.0
        async for t in self.client.list_account_trades(token_id=token).iter_items():
            if str(t.taker_order_id).lower() != order_id.lower():
                continue
            px, sz = float(t.price), float(t.size)
            cost += px * sz
            size += sz
            fee += sz * pm_taker_fee(px)
        return (cost, size, fee) if size > 0 else None

    async def _wait(self, oid: str, max_s: float = 4.0) -> float:
        t_end = time.time() + max_s
        got = 0.0
        while time.time() < t_end:
            try:
                o = await self.client.get_order(order_id=oid)
                got = float(o.size_matched or 0)
                if str(o.status).upper() not in ("DELAYED", "LIVE", ""):
                    break
            except Exception:
                pass
            await asyncio.sleep(0.25)
        return got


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
        got, cost = book_cost(b.asks, shares, limit)
        return HedgeFill(got, cost / got if got else None, "sim", "sim")


def from_env() -> PmTrader | None:
    pk = os.environ.get("PM_PRIVATE_KEY")
    if not pk:
        return None
    st = os.environ.get("PM_SIG_TYPE")
    return PmTrader(
        pk,
        os.environ.get("PM_FUNDER") or None,
        float(os.environ.get("PM_MIN_SHARES", "5")),
        int(st) if st not in (None, "") else None,
    )
