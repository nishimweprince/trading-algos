"""SX Bet trading client (orders-v3). Signs maker orders with EIP-712; cancels; heartbeat.

From docs.sx.bet (read 2026-11-30) and GET /metadata/obv3 (mainnet):
- POST /orders-v3 {"orders": [...]} (1-10 orders, one maker). Order fields: marketHash, maker
  (the EOA, not the proxy), totalBetSize (base units), percentageOdds (1e20 scale, maker
  frame), salt, expiry (unix s), baseToken, isMakerBettingOutcomeOne, timeInForce,
  orderSignature; optional postOnly (GTC only), clientOrderId.
- The signature is EIP-712 over Order(marketHash bytes32, baseToken address, totalBetSize
  uint256, percentageOdds uint256, salt uint256, expiry uint256, maker address,
  isMakerBettingOutcomeOne bool); domain = metadata "domain" ("OBv3 Escrow", "1", 4162,
  0x8904…c1eB). The returned orderId is the EIP-712 digest, which `order_digest` checks.
- percentageOdds must be a multiple of oddsLadderStepSize * 1e15 (125 -> 0.125%).
- Mainnet minimum order 5 USDC (limits.orderSizeMinimumBaseUnits, read at start).
- Cancels need only the API key: DELETE /orders-v3 {"orders": [{"orderId"}]} (sync, buckets
  cancelled / notCancelled / unconfirmed, HTTP 200 regardless), DELETE /orders-v3/all,
  /orders-v3/event?eventId=, /orders-v3/market?marketHash= (async).
- POST /heartbeat/v3 {"timeoutSeconds": n}: if not refreshed in n s, SX cancels every open
  order of the account. 0 disarms.
- Header x-sx-api-key. 429 carries Retry-After.
"""

from __future__ import annotations

import asyncio
import os
import secrets
import time
from dataclasses import dataclass

import httpx
from eth_account import Account
from eth_account.messages import _hash_eip191_message, encode_typed_data
from eth_hash.auto import keccak

from ..units import ODDS_SCALE, USDC_SCALE

BASE = "https://api.sx.bet"
MAINNET_CHAIN = 4162
# SX's authenticated endpoints answer in 0.2-12 s at times (2026-12-02), so a beat may be slow
# and still refresh the timer: beats overlap (engine), each may take up to 12 s, and the
# freshness of a success is its SEND time (SX can only have refreshed after we sent it).
HB_HTTP_TIMEOUT_S = 12.0

ORDER_TYPES = [
    {"name": "marketHash", "type": "bytes32"},
    {"name": "baseToken", "type": "address"},
    {"name": "totalBetSize", "type": "uint256"},
    {"name": "percentageOdds", "type": "uint256"},
    {"name": "salt", "type": "uint256"},
    {"name": "expiry", "type": "uint256"},
    {"name": "maker", "type": "address"},
    {"name": "isMakerBettingOutcomeOne", "type": "bool"},
]
DOMAIN_TYPES = [
    {"name": "name", "type": "string"},
    {"name": "version", "type": "string"},
    {"name": "chainId", "type": "uint256"},
    {"name": "verifyingContract", "type": "address"},
]


def odds_raw(p: float, step_units: int = 125, up: bool = True) -> int:
    """Probability p -> percentageOdds on the SX ladder (step = step_units * 1e15).

    Integer arithmetic. up=True rounds toward a higher maker probability.
    """
    step = step_units * 10**15
    x = round(p * 10**12) * (ODDS_SCALE // 10**12)  # exact to 1e-12 first
    k, r = divmod(x, step)
    if r and up:
        k += 1
    v = k * step
    if not 0 < v < ODDS_SCALE:
        raise ValueError(f"odds out of range: {p}")
    return v


def _uint(x) -> int:
    if isinstance(x, str):
        return int(x, 16) if x.startswith("0x") else int(x)
    return int(x)


def typed_order(o: dict, domain: dict) -> dict:
    msg = {
        "marketHash": bytes.fromhex(o["marketHash"].removeprefix("0x")),
        "baseToken": o["baseToken"],
        "totalBetSize": int(o["totalBetSize"]),
        "percentageOdds": int(o["percentageOdds"]),
        "salt": _uint(o["salt"]),
        "expiry": int(o["expiry"]),
        "maker": o["maker"],
        "isMakerBettingOutcomeOne": bool(o["isMakerBettingOutcomeOne"]),
    }
    return {
        "types": {"EIP712Domain": DOMAIN_TYPES, "Order": ORDER_TYPES},
        "primaryType": "Order",
        "domain": {
            "name": domain["name"],
            "version": domain["version"],
            "chainId": int(domain["chainId"]),
            "verifyingContract": domain["verifyingContract"],
        },
        "message": msg,
    }


def order_digest(o: dict, domain: dict) -> str:
    """The EIP-712 digest of an order: SX returns it as the orderId."""
    return "0x" + _hash_eip191_message(encode_typed_data(full_message=typed_order(o, domain))).hex()


_ORDER_TYPEHASH = keccak(
    b"Order(bytes32 marketHash,address baseToken,uint256 totalBetSize,uint256 percentageOdds,"
    b"uint256 salt,uint256 expiry,address maker,bool isMakerBettingOutcomeOne)"
)
_DOMAIN_TYPEHASH = keccak(
    b"EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)"
)


def _addr(a: str) -> bytes:
    return bytes(12) + bytes.fromhex(a.removeprefix("0x"))


def domain_separator(domain: dict) -> bytes:
    return keccak(
        _DOMAIN_TYPEHASH
        + keccak(domain["name"].encode())
        + keccak(domain["version"].encode())
        + int(domain["chainId"]).to_bytes(32, "big")
        + _addr(domain["verifyingContract"])
    )


def fast_digest(o: dict, dom_sep: bytes) -> bytes:
    """EIP-712 digest with the type hash and domain separator precomputed (same bytes as
    encode_typed_data; checked in tests). About 10 us instead of about 150 us."""
    struct = keccak(
        _ORDER_TYPEHASH
        + bytes.fromhex(o["marketHash"].removeprefix("0x")).rjust(32, b"\0")
        + _addr(o["baseToken"])
        + int(o["totalBetSize"]).to_bytes(32, "big")
        + int(o["percentageOdds"]).to_bytes(32, "big")
        + _uint(o["salt"]).to_bytes(32, "big")
        + int(o["expiry"]).to_bytes(32, "big")
        + _addr(o["maker"])
        + int(bool(o["isMakerBettingOutcomeOne"])).to_bytes(32, "big")
    )
    return keccak(b"\x19\x01" + dom_sep + struct)


def sign_order(o: dict, domain: dict, key: str) -> str:
    signed = Account.sign_message(encode_typed_data(full_message=typed_order(o, domain)), key)
    return "0x" + signed.signature.hex().removeprefix("0x")


@dataclass
class NewOrder:
    """A maker order. stake = what WE risk (totalBetSize), odds = our implied prob (maker frame)."""

    market_hash: str
    maker_outcome_one: bool
    odds: float  # maker frame: 1 - q, where q is the taker's price for the other outcome
    stake_usdc: float
    expiry: int
    client_id: str


@dataclass
class PostResult:
    client_id: str
    order_id: str | None
    error: str | None
    digest_ok: bool | None = None


class SxError(Exception):
    pass


class SxTrader:
    """Async client. Construct with the API key and the signer key (the maker EOA)."""

    def __init__(self, api_key: str, private_key: str, base: str = BASE) -> None:
        self.base = base
        self.key = api_key
        self.acct = Account.from_key(private_key)
        self.dom_sep = b""
        self.address = self.acct.address
        self.http = httpx.AsyncClient(
            base_url=base,
            headers={"x-sx-api-key": api_key, "User-Agent": "sx-live"},
            timeout=httpx.Timeout(10.0, connect=5.0),
            http2=False,
        )
        self.meta: dict = {}
        self.domain: dict = {}
        self.base_token = ""
        self.step_units = 125
        self.min_order = 5.0
        self.stats = {"posts": 0, "post_fail": 0, "cancels": 0, "hb": 0, "hb_fail": 0, "r429": 0}
        self.last_hb_ok = 0.0
        self.hb_expires = ""
        self.lat_post: list[float] = []
        self.lat_cancel: list[float] = []

    async def aclose(self) -> None:
        await self.http.aclose()

    async def _req(self, method: str, path: str, **kw) -> dict:
        for _attempt in range(3):
            r = await self.http.request(method, path, **kw)
            if r.status_code == 429:
                self.stats["r429"] += 1
                await asyncio.sleep(min(float(r.headers.get("Retry-After", "1")), 5.0))
                continue
            if r.status_code >= 400:
                raise SxError(f"{method} {path} {r.status_code}: {r.text[:300]}")
            return r.json()
        raise SxError(f"{method} {path}: rate limited")

    # ---------- setup ----------
    async def load_metadata(self, require_mainnet: bool = True) -> None:
        d = (await self._req("GET", "/metadata/obv3"))["data"]
        self.meta = d
        self.domain = d["domain"]
        self.dom_sep = domain_separator(self.domain)
        if require_mainnet and int(self.domain["chainId"]) != MAINNET_CHAIN:
            raise SxError(f"unexpected chainId {self.domain['chainId']}")
        self.base_token = d["activeAsset"]["baseToken"]
        self.step_units = int(d.get("oddsLadderStepSize", 125))
        lim = d.get("limits", {})
        self.min_order = int(lim.get("orderSizeMinimumBaseUnits", 5 * USDC_SCALE)) / USDC_SCALE

    async def fees(self) -> dict:
        return (await self._req("GET", "/user/fees-v3"))["data"]

    async def balance(self) -> dict:
        return (await self._req("GET", "/user/balance-v3"))["data"]

    async def open_orders(self) -> list[dict]:
        out, key = [], None
        while True:
            params = {"perPage": 100}
            if key:
                params["nextKey"] = key
            d = (await self._req("GET", "/orders-v3", params=params))["data"]
            out += d.get("orders", [])
            key = d.get("nextKey")
            if not key:
                return out

    async def fills(self, start_iso: str | None = None, max_pages: int = 20) -> list[dict]:
        out, key = [], None
        for _ in range(max_pages):
            params: dict = {"perPage": 100, "sortAsc": "true"}
            if start_iso:
                params["startDate"] = start_iso
            if key:
                params["nextKey"] = key
            d = (await self._req("GET", "/fills-v3", params=params))["data"]
            out += d.get("fills", [])
            key = d.get("nextKey")
            if not key:
                break
        return out

    async def positions(self, status: str = "MATCHED,LOCKED") -> list[dict]:
        out, key = [], None
        for _ in range(20):
            params = {"status": status, "perPage": 100}
            if key:
                params["nextKey"] = key
            d = (await self._req("GET", "/positions-v3", params=params))["data"]
            out += d.get("positions", [])
            key = d.get("nextKey")
            if not key:
                break
        return out

    # ---------- orders ----------
    def build(self, n: NewOrder) -> dict:
        size = int(round(n.stake_usdc * USDC_SCALE))
        o = {
            "marketHash": n.market_hash,
            "maker": self.address,
            "totalBetSize": str(size),
            "percentageOdds": str(odds_raw(n.odds, self.step_units, up=False)),
            # uint256 as a decimal string, as in the docs' Python posting example
            "salt": str(int.from_bytes(secrets.token_bytes(32), "big")),
            "expiry": int(n.expiry),
            "baseToken": self.base_token,
            "isMakerBettingOutcomeOne": bool(n.maker_outcome_one),
        }
        if not self.dom_sep:
            self.dom_sep = domain_separator(self.domain)
        digest = fast_digest(o, self.dom_sep)
        o["_digest"] = "0x" + digest.hex()
        o["orderSignature"] = "0x" + bytes(self.acct.unsafe_sign_hash(digest).signature).hex()
        o["timeInForce"] = "GTC"
        o["postOnly"] = True
        o["clientOrderId"] = n.client_id
        return o

    async def post(self, orders: list[NewOrder], on_sent=None) -> list[PostResult]:
        """on_sent(): called right before the request leaves (after signing), for timers."""
        if not orders:
            return []
        built = [self.build(n) for n in orders]
        digests = [b.pop("_digest") for b in built]
        if on_sent:
            on_sent()
        t = time.perf_counter()
        try:
            d = await self._req("POST", "/orders-v3", json={"orders": built})
        except SxError as e:
            self.stats["post_fail"] += len(orders)
            return [PostResult(n.client_id, None, str(e)) for n in orders]
        except httpx.TransportError as e:
            # Timed out / dropped: SX may still have placed the orders. Their ids are our
            # EIP-712 digests (orderId == digest, checked by the smoke test), so the engine can
            # track them as UNCONFIRMED and cancel them; NOT_FOUND then just drops them.
            self.stats["post_fail"] += len(orders)
            err = f"UNCONFIRMED {type(e).__name__}"
            return [PostResult(n.client_id, dg, err) for n, dg in zip(orders, digests, strict=True)]
        self.lat_post = (self.lat_post + [(time.perf_counter() - t) * 1000])[-500:]
        res = d.get("data", {}).get("orders", [])
        out = []
        for n, dg, r in zip(orders, digests, res, strict=False):
            self.stats["posts"] += 1
            if r.get("status") == "SUBMITTED" and r.get("orderId"):
                oid = r["orderId"]
                ok = oid.lower() == dg.lower()
                out.append(PostResult(n.client_id, oid, None, ok))
            else:
                self.stats["post_fail"] += 1
                out.append(PostResult(n.client_id, None, r.get("failureReason") or str(r)[:200]))
        return out

    async def cancel(self, order_ids: list[str], on_sent=None) -> dict:
        if not order_ids:
            return {"cancelled": [], "notCancelled": [], "unconfirmed": []}
        if on_sent:
            on_sent()
        t = time.perf_counter()
        d = await self._req(
            "DELETE", "/orders-v3", json={"orders": [{"orderId": i} for i in order_ids[:100]]}
        )
        self.lat_cancel = (self.lat_cancel + [(time.perf_counter() - t) * 1000])[-500:]
        self.stats["cancels"] += len(order_ids)
        return d.get("data", {})

    async def cancel_all(self) -> dict:
        return (await self._req("DELETE", "/orders-v3/all")).get("data", {})

    async def cancel_event(self, event_id: str) -> dict:
        return (await self._req("DELETE", "/orders-v3/event", params={"eventId": event_id})).get(
            "data", {}
        )

    async def heartbeat(self, timeout_s: int, http_timeout_s: float = HB_HTTP_TIMEOUT_S) -> dict:
        t_sent = time.time()
        try:
            d = (
                await self._req(
                    "POST",
                    "/heartbeat/v3",
                    json={"timeoutSeconds": timeout_s},
                    timeout=httpx.Timeout(http_timeout_s, connect=min(http_timeout_s, 5.0)),
                )
            )["data"]
        except Exception:
            self.stats["hb_fail"] += 1
            raise
        self.stats["hb"] += 1
        self.last_hb_ok = max(self.last_hb_ok, t_sent)
        self.hb_expires = d.get("expiresAt", "")
        return d

    async def realtime_token(self) -> str:
        r = await self.http.get("/user/realtime-token-v3/api-key")
        if r.status_code in (401, 403):
            from centrifuge import UnauthorizedError

            raise UnauthorizedError()
        r.raise_for_status()
        j = r.json()
        return j.get("token") or j.get("data", {}).get("token")


def from_env() -> SxTrader | None:
    k, pk = os.environ.get("SX_API_KEY"), os.environ.get("SX_PRIVATE_KEY")
    return SxTrader(k, pk) if k and pk else None
