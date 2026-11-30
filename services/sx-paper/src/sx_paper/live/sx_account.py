"""Our own SX orders and fills: the live account stream, and the shadow (simulated) venue.

Live: Centrifugo channels account:fills_v3_#{address} and account:orders_v3_#{address}
(checksummed EOA; token from GET /user/realtime-token-v3/api-key). Messages are
{"fill": {...}} and {"order": {...}}. A fill row is one match: id = matchId:orderId:marketHash,
orderId, marketHash, fillAmount (base units), fillOdds, isBettingOutcomeOne, isMaker, status
(MATCHED, LOCKED, SETTLED, FAILED), settlement {outcome, settleReturnAmount, ...}. The same id
comes back on every status change.

Shadow: SimSx takes the same calls as SxTrader but sends nothing. A resting simulated order
is filled from the public tape: a taker who bought outcome X at t >= our q (X is the outcome
we offer) fills `capture` of the taker's shares, up to our remaining size. This is M5's
queue-free approximation; capture is the probe's 25%.
"""

from __future__ import annotations

import itertools
import time
from collections.abc import Callable

from centrifuge import (
    Client,
    ClientEventHandler,
    ConnectedContext,
    DisconnectedContext,
    PublicationContext,
    SubscribedContext,
    SubscriptionEventHandler,
)

from ..sx import parse_ts
from ..units import ODDS_SCALE, USDC_SCALE
from .sx_trade import NewOrder, PostResult

WS_SX = "wss://realtime.sx.bet/connection/websocket"


class _CEv(ClientEventHandler):
    def __init__(self, owner) -> None:
        self.owner = owner

    async def on_connected(self, ctx: ConnectedContext) -> None:
        self.owner.connected = True

    async def on_disconnected(self, ctx: DisconnectedContext) -> None:
        self.owner.connected = False
        print(f"account stream disconnected: {ctx.code} {ctx.reason}", flush=True)


class _Sub(SubscriptionEventHandler):
    def __init__(self, owner, kind: str) -> None:
        self.owner, self.kind = owner, kind

    async def on_subscribed(self, ctx: SubscribedContext) -> None:
        self.owner.subscribed.add(self.kind)

    async def on_publication(self, ctx: PublicationContext) -> None:
        d = ctx.pub.data
        if isinstance(d, (bytes, str)):
            import json

            try:
                d = json.loads(d)
            except ValueError:
                return
        if not isinstance(d, dict):
            return
        if self.kind == "fills":
            f = d.get("fill", d)
            self.owner.on_fill(f)
        else:
            o = d.get("order", d)
            self.owner.on_order(o)


class AccountStream:
    def __init__(self, address: str, get_token, on_fill: Callable, on_order: Callable) -> None:
        self.address = address
        self.get_token = get_token
        self.on_fill, self.on_order = on_fill, on_order
        self.connected = False
        self.subscribed: set[str] = set()
        self.client: Client | None = None

    @property
    def healthy(self) -> bool:
        return self.connected and {"fills", "orders"} <= self.subscribed

    async def start(self) -> None:
        self.client = Client(
            WS_SX,
            events=_CEv(self),
            get_token=self.get_token,
            name="sx-live-account",
            max_reconnect_delay=5.0,
        )
        await self.client.connect()
        for kind, ch in (
            ("fills", f"account:fills_v3_#{self.address}"),
            ("orders", f"account:orders_v3_#{self.address}"),
        ):
            sub = self.client.new_subscription(ch, events=_Sub(self, kind), recoverable=True)
            await sub.subscribe()


class SimSx:
    """Shadow SX venue: same interface as SxTrader for the engine; fills from the tape."""

    def __init__(
        self, on_fill: Callable[[dict], None], capture: float = 0.25, react_s: float = 0.25
    ) -> None:
        self.on_fill = on_fill
        self.capture, self.react_s = capture, react_s
        self.orders: dict[str, dict] = {}
        self.ids = itertools.count(1)
        self.min_order = 5.0
        self.address = "shadow"
        self.stats = {"posts": 0, "post_fail": 0, "cancels": 0, "hb": 0, "hb_fail": 0, "r429": 0}
        self.lat_post: list[float] = []
        self.lat_cancel: list[float] = []
        self.last_hb_ok = time.time()
        self.hb_expires = ""

    async def post(self, orders: list[NewOrder], on_sent=None) -> list[PostResult]:
        if on_sent:
            on_sent()
        out = []
        for n in orders:
            oid = f"sim{next(self.ids)}"
            self.orders[oid] = {
                "id": oid,
                "mh": n.market_hash,
                "maker_one": n.maker_outcome_one,
                "q": 1.0 - n.odds,
                "remaining": n.stake_usdc,
                "posted": time.time(),
            }
            self.stats["posts"] += 1
            out.append(PostResult(n.client_id, oid, None, True))
        return out

    async def cancel(self, order_ids: list[str], on_sent=None) -> dict:
        if on_sent:
            on_sent()
        done = [i for i in order_ids if self.orders.pop(i, None) is not None]
        self.stats["cancels"] += len(done)
        return {
            "cancelled": [{"orderId": i} for i in done],
            "notCancelled": [
                {"orderId": i, "reason": "NOT_FOUND"} for i in order_ids if i not in done
            ],
            "unconfirmed": [],
        }

    async def cancel_all(self) -> dict:
        n = len(self.orders)
        self.orders.clear()
        return {"cancelledSubmitted": n}

    async def heartbeat(self, timeout_s: int) -> dict:
        self.last_hb_ok = time.time()
        return {}

    def on_tape(self, row: dict) -> None:
        if row.get("isParlay") or not row.get("marketHash"):
            return
        taker_one = bool(row.get("isBettingOutcomeOne"))
        t = int(row["weightedAverageOdds"]) / ODDS_SCALE
        if t <= 0:
            return
        bt = parse_ts(row["betTime"])
        taker_shares = int(row["totalStake"]) / USDC_SCALE / t
        for o in list(self.orders.values()):
            if o["mh"] != row["marketHash"] or o["maker_one"] == taker_one:
                continue
            if t < o["q"] - 1e-9 or bt < o["posted"] + self.react_s:
                continue
            our_shares = o["remaining"] / (1.0 - o["q"])
            sh = min(self.capture * taker_shares, our_shares)
            if sh <= 0:
                continue
            stake = sh * (1.0 - o["q"])
            o["remaining"] -= stake
            fid = f"{row['tradeId']}:{o['id']}:{o['mh']}"
            self.on_fill(
                {
                    "id": fid,
                    "orderId": o["id"],
                    "marketHash": o["mh"],
                    "fillAmount": str(int(stake * USDC_SCALE)),
                    "fillOdds": str(int(round((1.0 - o["q"]) * ODDS_SCALE))),
                    "isBettingOutcomeOne": o["maker_one"],
                    "isMaker": True,
                    "status": "MATCHED",
                    "createdAt": row["betTime"],
                }
            )
            if o["remaining"] < 1.0:
                self.orders.pop(o["id"], None)
