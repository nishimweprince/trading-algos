"""The live trader: strategy B (in-play, hedged) and C (pregame, unhedged) on SX Bet.

Frames. For a mapped SX outcome X (catalog row: marketHash, outcome_one = X is outcome one,
token_x = the Polymarket token paying when X happens) we offer X to SX takers at q. On SX
that is a maker order on not-X (isMakerBettingOutcomeOne = not X_one) at percentageOdds
1 - q, with totalBetSize = our stake = N * (1 - q) for N taker shares.

B (PLAN §2.3/2.3b rule, in-play only): q = max(floor, best SX price for X), where
  floor = ladder_up((ask_x + PM fee(ask_x) + θ) / (1 - r_sx)), θ = 1¢. The order is
  cancelled the moment Polymarket's ask makes it lock less than θ (maker.still_valid). On
  every fill, buy N shares of X on Polymarket (FAK) at once.
C (PLAN §2.6 rule, pregame only): fair = PM mid of X (both sides, spread <= 2¢);
  q = max(ladder_up(fair + 0.5¢), best SX price for X), no quote if q - fair > 5¢.
  Orders are cancelled 60 s before game time (expiry gameTime - 30 s as a backstop). Held to
  settlement; CLV = q - PM mid at game time is recorded.

Both sides of an SX market may be quoted. Every post goes through risk.allow (caps in
risk.py). A kill cancels everything and persists in <state>/KILL across restarts.
"""

from __future__ import annotations

import asyncio
import itertools
import math
import time
from collections import deque
from dataclasses import dataclass
from pathlib import Path

from ..maker import SX_STEP, min_quote, to_ladder_up
from ..sx import parse_ts
from ..units import ODDS_SCALE, USDC_SCALE, pm_taker_fee
from . import risk
from .ledger import Ledger, Position, hedge_fee
from .sx_trade import NewOrder


@dataclass
class Params:
    theta_b: float = 0.015
    theta_c: float = 0.005
    sx_maker_fee: float = 0.0
    spread_max_c: float = 0.02
    gap_max: float = 0.05
    depth_frac: float = 0.5  # B: quote at most this share of the PM ask depth
    c_cutoff_s: float = 60.0  # C: stop quoting this long before game time
    c_ahead_h: float = 8.0
    b_max_inplay_h: float = 5.0
    pm_max_age_b: float = 120.0  # a PM book silent longer than this is not trusted in-play
    pm_max_age_c: float = 900.0
    hedge_max_loss: float = 0.02  # accept a hedge that locks down to -2¢/sh on the first try
    hedge_max_loss_late: float = 0.05  # slow retries widen to -5¢/sh
    hedge_window_s: float = 3.0
    rehedge_for_s: float = 180.0
    replace_age_s: float = 3.0
    order_life_s: int = 3600
    hb_timeout_s: int = 15
    hb_every_s: float = 2.5  # a new beat every 2.5 s even while slow ones are in flight
    hb_max_inflight: int = 5
    max_loop_lag_ms: float = 500.0
    strategies: str = "BC"
    preset: str = "standard"
    min_stake: float = 0.0  # our floor per SX order (the venue minimum applies anyway)
    b_max_q: float = 0.98  # B: no quote above this q (hedge cost per $ of SX stake ~ q/(1-q))
    # Cash. Live: free USDC from the venues (polled every balance_poll_s), minus what this
    # process committed since the last poll and what resting orders could still need.
    # Shadow: these bankrolls stand in for the balances (None = unlimited).
    sx_bankroll: float | None = None
    pm_bankroll: float | None = None
    balance_poll_s: float = 15.0
    balance_max_age_s: float = 120.0


@dataclass
class Order:
    id: str
    client_id: str
    mh: str
    x_one: bool
    strat: str
    event: str
    q: float
    stake: float
    remaining: float
    posted: float
    digest_ok: bool | None = None
    cancel_pending: bool = False


def solve_limit(q: float, max_loss: float, fee_rate: float = 0.05) -> float:
    """Highest PM price p with q - p - fee(p) >= -max_loss (fee r p (1-p) rises in p < 0.5)."""
    lo, hi = 0.0, 0.999
    for _ in range(40):
        mid = (lo + hi) / 2
        if q - mid - fee_rate * mid * (1 - mid) >= -max_loss:
            lo = mid
        else:
            hi = mid
    return lo


class Engine:
    def __init__(
        self,
        *,
        mode,
        sx,
        pm,
        catalog,
        pm_books,
        sx_books,
        account,
        ledger: Ledger,
        caps: risk.Caps,
        params: Params,
        state_dir: Path,
    ) -> None:
        self.mode = mode  # "live" | "shadow"
        self.sx, self.pm = sx, pm
        self.catalog, self.pm_books, self.sx_books = catalog, pm_books, sx_books
        self.account = account  # AccountStream (live) or None
        self.ledger = ledger
        self.caps, self.p = caps, params
        self.state_dir = state_dir
        self.kill_file = state_dir / "KILL"
        self.killed = self.kill_file.exists()
        self.kill_reason = self.kill_file.read_text().strip() if self.killed else ""
        self.orders: dict[str, Order] = {}
        self.slot: dict[tuple, str] = {}  # (mh, x_one, strat) -> order id
        self.inflight: set[tuple] = set()
        self.past_orders: dict[str, Order] = {}  # dropped orders, for fills that arrive late
        self.unconfirmed: set[str] = set()  # timed-out posts: cancel until SX confirms
        # posts sent but not yet answered (client id -> Order-like hold). They count toward
        # every cap and cash reserve, so parallel posts can't all see the same free room.
        self.pending: dict[str, Order] = {}
        # SX orders we don't track (id -> first time seen): cancelled on a second sighting
        self.orphan_seen: dict[str, float] = {}
        self.cooldown: dict[tuple, float] = {}  # slot -> no post before this time
        self.positions: dict[str, Position] = {p.id: p for p in ledger.positions() if not p.settled}
        self.settled_today: list[Position] = []
        self.fill_seen: set[str] = set(self.positions)
        # key -> perf_counter() of the first book change seen since it was last processed
        # (0.0 = queued by the 1 s sweep, not timed)
        self.dirty: dict[tuple, float] = {}
        self.wake = asyncio.Event()
        # end-to-end timers, ms, measured up to the moment the request leaves our process
        self.e2e: dict[str, deque] = {
            n: deque(maxlen=2000)
            for n in (
                "move_to_cancel",  # book change -> SX cancel sent
                "move_to_new_post",  # book change -> SX order sent (no order to replace)
                "move_to_replace_post",  # book change -> SX order sent (includes the cancel RTT)
                "fill_to_hedge",  # SX fill received -> Polymarket hedge sent
                "fill_stream_lag",  # SX fill createdAt -> received here (clock-skew sensitive)
            )
        }
        self.by_token: dict[str, list[tuple]] = {}
        self.by_mh: dict[str, list[tuple]] = {}
        self.ids = itertools.count(1)
        self.healthy = False
        self.health_why = "starting"
        self.loop_lag_ms = 0.0
        self.hedge_lat: list[float] = []
        self.log_tail: list[tuple[float, str, str]] = []
        self.counts = {
            "posts": 0,
            "accepted": 0,
            "posted_usd": 0.0,
            "cancels": 0,
            "fills": 0,
            "filled_usd": 0.0,
            "hedges": 0,
            "orphans": 0,
            "blocked": {},
        }
        self.balances: dict = {}
        self.spent = {"sx": 0.0, "pm": 0.0}  # committed since the last balance poll (live)
        self.t_start = time.time()

    # ------------------------------------------------------------ utils
    def log(self, kind: str, msg: str) -> None:
        print(f"[{kind}] {msg}", flush=True)
        self.log_tail = (self.log_tail + [(time.time(), kind, msg)])[-200:]
        self.ledger.log(kind, msg)

    def index(self) -> None:
        self.by_token, self.by_mh = {}, {}
        for k, r in self.catalog.rows.items():
            self.by_token.setdefault(r["token_x"], []).append(k)
            self.by_mh.setdefault(r["marketHash"], []).append(k)

    def _mark(self, keys, timed: bool = True) -> None:
        t = time.perf_counter() if timed else 0.0
        hit = False
        for k in keys:
            if not self.dirty.get(k):
                self.dirty[k] = t
            hit = True
        if hit:
            self.wake.set()

    def on_pm_change(self, token: str) -> None:
        self._mark(self.by_token.get(token, ()))

    def on_sx_change(self, mh: str) -> None:
        self._mark(self.by_mh.get(mh, ()))

    def _timer(self, name: str, t0: float):
        """A callback that records perf_counter() - t0 into e2e[name] (no-op if untimed)."""
        if not t0:
            return None
        dq = self.e2e[name]
        return lambda: dq.append((time.perf_counter() - t0) * 1000)

    def pm_top(self, token: str):
        b = self.pm_books.books.get(token)
        return (b.best(), b.t_msg) if b else (None, 0.0)

    def mid(self, token: str) -> float | None:
        top, _ = self.pm_top(token)
        if not top or top[0] is None or top[2] is None:
            return None
        return (top[0] + top[2]) / 2

    def sx_best(self, mh: str, x_one: bool) -> float | None:
        b = self.sx_books.books.get(mh)
        if not b:
            return None
        asks = b.taker_asks(x_one)
        return asks[0][0] if asks else None

    def day_pnl(self) -> float:
        day0 = time.time() - (time.time() % 86400)
        tot = 0.0
        for p in list(self.positions.values()) + self.settled_today:
            if p.ts < day0:
                continue
            tot += p.mark(self.mid(p.token_x))
        return tot

    def exposure(self) -> risk.Exposure:
        return risk.exposure(
            [*self.orders.values(), *self.pending.values()],
            self.positions.values(),
            self.day_pnl(),
        )

    def _reserves(self) -> tuple[float, float]:
        """Cash that resting orders and pending hedges could still take: (SX, Polymarket).

        Every resting order may fill in full (its stake on SX); every resting B order then
        needs its hedge (shares x worst hedge price); unhedged B shares still need theirs."""
        sx = pm = 0.0
        for o in [*self.orders.values(), *self.pending.values()]:
            sx += o.remaining
            if o.strat == "B":
                pm += o.remaining / (1 - o.q) * solve_limit(o.q, self.p.hedge_max_loss)
        for p in self.positions.values():
            if p.strat == "B" and not p.failed:
                pm += p.unhedged_shares() * solve_limit(p.q, self.p.hedge_max_loss_late)
        return sx, pm

    def cash_room(self) -> tuple[float, float, str]:
        """(SX room, Polymarket room, source) for NEW orders."""
        sx_res, pm_res = self._reserves()
        if self.mode == "live":
            b = self.balances
            if (
                b.get("sx_available") is None
                or b.get("pm_usdc") is None
                or time.time() - b.get("t", 0) > self.p.balance_max_age_s
            ):
                return 0.0, 0.0, "balances unknown"
            return (
                b["sx_available"] - self.spent["sx"] - sx_res,
                b["pm_usdc"] - self.spent["pm"] - pm_res,
                "live balances",
            )
        if self.p.sx_bankroll is None and self.p.pm_bankroll is None:
            return math.inf, math.inf, "unlimited"
        open_pos = [p for p in self.positions.values() if not (p.settled or p.failed)]
        sx = (self.p.sx_bankroll if self.p.sx_bankroll is not None else math.inf) - sum(
            p.stake for p in open_pos
        )
        pm = (self.p.pm_bankroll if self.p.pm_bankroll is not None else math.inf) - sum(
            p.hedge_cost + p.hedge_fee for p in open_pos
        )
        return sx - sx_res, pm - pm_res, "simulated bankroll"

    # ------------------------------------------------------------ targets
    def target(self, key: tuple, strat: str, now: float):
        """(q, stake, why) for the quote we want on catalog key for strat; q None = no quote."""
        r = self.catalog.rows.get(key)
        if not r:
            return None, 0.0, "unmapped"
        gt = r["gameTime"]
        inplay = now >= gt
        if strat == "B" and (not inplay or now > gt + self.p.b_max_inplay_h * 3600):
            return None, 0.0, "phase"
        if strat == "B" and not r.get("liveEnabled", True):
            return None, 0.0, "not_live"  # SX offers no in-play betting on this game"
        if strat == "C" and (
            inplay or gt - now < self.p.c_cutoff_s or gt - now > self.p.c_ahead_h * 3600
        ):
            return None, 0.0, "phase"
        top, t_msg = self.pm_top(r["token_x"])
        if not top:
            return None, 0.0, "no_pm_book"
        max_age = self.p.pm_max_age_b if strat == "B" else self.p.pm_max_age_c
        if now - t_msg > max_age:
            return None, 0.0, "pm_stale"
        bb, _bs, ba, asz = top
        if ba is None:
            return None, 0.0, "no_ask"
        mid = (bb + ba) / 2 if bb is not None else None
        best = self.sx_best(r["marketHash"], key[1])
        if strat == "B":
            floor = to_ladder_up(min_quote(ba, self.p.theta_b, self.p.sx_maker_fee))
            q = max(floor, best) if best is not None else floor
            if mid is None or q - mid > self.p.gap_max + 1e-9:
                return None, 0.0, "gap"
            # PM ask >= 0.989 (0.001 tick) rounds the floor to q == 1.0: check the range
            # before dividing by 1 - q (a ZeroDivisionError here killed the quote loop)
            if not 0.02 <= q <= 0.98:
                return None, 0.0, "range"
            if q > self.p.b_max_q + 1e-9:
                return None, 0.0, "q_max"
            n = min(self.caps.per_order / (1 - q), self.p.depth_frac * (asz or 0.0))
            stake = n * (1 - q)
        else:
            if bb is None or ba - bb > self.p.spread_max_c + 1e-9:
                return None, 0.0, "wide"
            q = to_ladder_up(mid + self.p.theta_c)
            if best is not None:
                q = max(q, best)
            if q - mid > self.p.gap_max + 1e-9:
                return None, 0.0, "gap"
            stake = self.caps.per_order
        if not 0.02 <= q <= 0.98:
            return None, 0.0, "range"
        if strat == "B" and q > self.p.b_max_q + 1e-9:
            return None, 0.0, "q_max"
        return q, stake, "ok"

    def still_ok(self, o: Order, now: float) -> bool:
        """Does a resting order still meet its strategy's rule against the live PM book?"""
        r = self.catalog.rows.get((o.mh, o.x_one))
        if not r:
            return False
        gt = r["gameTime"]
        top, t_msg = self.pm_top(r["token_x"])
        if not top or top[2] is None:
            return False
        bb, _, ba, _ = top
        if o.strat == "B":
            if now < gt or now - t_msg > self.p.pm_max_age_b:
                return False
            return o.q >= min_quote(ba, self.p.theta_b, self.p.sx_maker_fee) - 1e-9
        if gt - now < self.p.c_cutoff_s or now - t_msg > self.p.pm_max_age_c or bb is None:
            return False
        mid = (bb + ba) / 2
        return (ba - bb) <= self.p.spread_max_c + 1e-9 and (
            self.p.theta_c - 1e-9 <= o.q - mid <= self.p.gap_max + 1e-9
        )

    # ------------------------------------------------------------ quoting
    def can_quote(self) -> bool:
        return self.healthy and not self.killed

    async def reconcile(self, key: tuple, now: float, t_det: float = 0.0) -> None:
        for strat in self.p.strategies:
            slot = (key[0], key[1], strat)
            if slot in self.inflight:
                continue
            if self.cooldown.get(slot, 0.0) > now and slot not in self.slot:
                continue
            oid = self.slot.get(slot)
            o = self.orders.get(oid) if oid else None
            if o and o.cancel_pending:
                continue
            q, stake, why = self.target(key, strat, now) if self.can_quote() else (None, 0.0, "off")
            if o:
                keep = self.can_quote() and self.still_ok(o, now)
                if (
                    keep
                    and q is not None
                    and o.q > q + SX_STEP / 2
                    and now - o.posted > self.p.replace_age_s
                ):
                    keep = False  # behind a better price we could join: requote
                if keep:
                    continue
                self.inflight.add(slot)
                asyncio.create_task(self._replace(slot, o, key, strat, q, stake, t_det))
            elif q is not None:
                self.inflight.add(slot)
                asyncio.create_task(self._replace(slot, None, key, strat, q, stake, t_det))
            elif why not in ("phase", "off", "unmapped"):
                self.counts["blocked"][why] = self.counts["blocked"].get(why, 0) + 1

    async def _replace(self, slot, old: Order | None, key, strat, q, stake, t_det=0.0) -> None:
        try:
            if old:
                await self._cancel([old], t_det)
            if q is None or not self.can_quote():
                return
            r = self.catalog.rows.get(key)
            if not r:
                return
            e = self.exposure()
            stake = min(stake, risk.fit_stake(self.caps, e, strat, r["eventId"], stake))
            sx_room, pm_room, _src = self.cash_room()
            cash_cap = sx_room
            if strat == "B":  # the fill's hedge must be payable: N * lim <= Polymarket room
                lim = solve_limit(q, self.p.hedge_max_loss)
                cash_cap = min(cash_cap, pm_room * (1 - q) / max(lim, 1e-6))
            cash_short = cash_cap < stake
            stake = min(stake, cash_cap)
            stake = math.floor(stake * 100) / 100
            need = max(self.sx.min_order, self.p.min_stake)
            if strat == "B":
                # a fill must be hedgeable: N = stake / (1 - q) shares >= Polymarket's minimum
                # size and >= $1 at the hedge price (a smaller partial fill still waits for
                # the rehedge sweep, but a whole order never starts out unhedgeable)
                lim = solve_limit(q, self.p.hedge_max_loss)
                need = max(need, (1 - q) * max(self.pm.min_shares, 1.0 / max(lim, 1e-6)))
            if stake < need - 1e-9:
                why = risk.allow(self.caps, e, strat, r["eventId"], need) or (
                    "cash" if cash_short else "small"
                )
                self.counts["blocked"][why] = self.counts["blocked"].get(why, 0) + 1
                return
            now = time.time()
            exp = int(now + self.p.order_life_s)
            if strat == "C":
                exp = min(exp, int(r["gameTime"] - 30))
                if exp - now < 60:
                    return
            cid = f"{strat}{int(now * 1000)}x{next(self.ids)}"
            # hold the stake from here (no await since the cap check) until the order is
            # booked in self.orders or the post fails
            self.pending[cid] = Order(
                cid, cid, r["marketHash"], key[1], strat, r["eventId"], q, stake, stake, now, None
            )
            try:
                res = await self.sx.post(
                    [NewOrder(r["marketHash"], not key[1], 1.0 - q, stake, exp, cid)],
                    on_sent=self._timer(
                        "move_to_replace_post" if old else "move_to_new_post", t_det
                    ),
                )
            finally:
                self.pending.pop(cid, None)
            pr = res[0]
            self.counts["posts"] += 1
            if pr.order_id and pr.error:  # post timed out: the order may be resting on SX
                o = Order(
                    pr.order_id,
                    cid,
                    r["marketHash"],
                    key[1],
                    strat,
                    r["eventId"],
                    q,
                    stake,
                    stake,
                    now,
                    None,
                )
                self.orders[o.id] = o
                self.ledger.order(o, "UNCONFIRMED")
                self.unconfirmed.add(o.id)
                self.log("post_fail", f"{strat} {r['label']} {pr.error}: cancelling {o.id[:12]}")
                self.cooldown[slot] = time.time() + 10.0
                await self._cancel([o])
                return
            if not pr.order_id:
                self.cooldown[slot] = time.time() + 10.0  # e.g. BETTING_PAUSED after a goal
                self.log("post_fail", f"{strat} {r['label']} q={q:.4f} ${stake}: {pr.error}")
                if "DUPLICATE" in str(pr.error):
                    # SX already holds an identical order that we don't track (12-03 00:36:
                    # one was filled stale 5 min later): find and cancel it now
                    self.log("orphan_suspect", f"{strat} {r['label']}: sweeping {key[0][:12]}")
                    await self.sweep_orphans(mh=r["marketHash"])
                return
            o = Order(
                pr.order_id,
                cid,
                r["marketHash"],
                key[1],
                strat,
                r["eventId"],
                q,
                stake,
                stake,
                now,
                pr.digest_ok,
            )
            if pr.digest_ok is False:
                self.log("digest", f"orderId != local EIP-712 digest for {pr.order_id}")
            self.orders[o.id] = o
            self.slot[slot] = o.id
            self.ledger.order(o, "ACTIVE")
            self.counts["accepted"] += 1
            self.counts["posted_usd"] += stake
        except Exception as ex:
            self.log("error", f"replace {strat} {key[0][:10]}: {type(ex).__name__}: {ex}")
        finally:
            self.inflight.discard(slot)

    async def _cancel(self, orders: list[Order], t_det: float = 0.0) -> None:
        if not orders:
            return
        for o in orders:
            o.cancel_pending = True
        try:
            d = await self.sx.cancel(
                [o.id for o in orders], on_sent=self._timer("move_to_cancel", t_det)
            )
        except Exception as ex:
            self.log("error", f"cancel: {type(ex).__name__}: {ex}")
            for o in orders:
                o.cancel_pending = False
            return
        self.counts["cancels"] += len(orders)
        done = {x.get("orderId") for x in d.get("cancelled", [])}
        gone = {
            x.get("orderId"): x.get("reason")
            for x in d.get("notCancelled", [])
            if x.get("reason") in ("NOT_FOUND", "NOT_ACTIVE", "CANCEL_AFTER_MATCH")
        }
        for o in orders:
            if o.id in done or o.id in gone:
                self._drop(o, "CANCELLED" if o.id in done else f"GONE:{gone[o.id]}")
            else:
                o.cancel_pending = False  # unconfirmed / pending: retried on the next sweep

    def _drop(self, o: Order, status: str) -> None:
        self.orders.pop(o.id, None)
        self.unconfirmed.discard(o.id)
        self.past_orders[o.id] = o
        if len(self.past_orders) > 5000:
            self.past_orders.pop(next(iter(self.past_orders)))
        slot = (o.mh, o.x_one, o.strat)
        if self.slot.get(slot) == o.id:
            del self.slot[slot]
        self.ledger.order(o, status)

    async def cancel_everything(self, why: str) -> None:
        self.log("cancel_all", why)
        try:
            await self.sx.cancel_all()
        except Exception as ex:
            self.log("error", f"cancel_all: {type(ex).__name__}: {ex}")
        await self._cancel(list(self.orders.values()))

    # ------------------------------------------------------------ fills and hedges
    def on_fill(self, f: dict) -> None:
        t_rx = time.perf_counter()
        fid = f.get("id")
        if not fid:
            return
        if fid in self.fill_seen:
            p = self.positions.get(fid)
            if p:
                self._status(p, f)
            return
        if f.get("isMaker") is False:
            self.log("warn", f"taker fill {fid} (we never take)")
            return
        self.fill_seen.add(fid)
        try:
            self.e2e["fill_stream_lag"].append((time.time() - parse_ts(f["createdAt"])) * 1000)
        except (KeyError, TypeError, ValueError):
            pass
        o = self.orders.get(f.get("orderId")) or self.past_orders.get(f.get("orderId"))
        live_order = f.get("orderId") in self.orders
        mh = f.get("marketHash")
        maker_one = bool(f.get("isBettingOutcomeOne"))
        x_one = not maker_one
        r = self.catalog.rows.get((mh, x_one), {})
        q = o.q if o else 1.0 - int(f.get("fillOdds", 0)) / ODDS_SCALE
        stake = int(f.get("fillAmount", 0)) / USDC_SCALE
        if stake <= 0 or not 0 < q < 1:
            return
        shares = stake / (1.0 - q)
        strat = o.strat if o else ("B" if r and time.time() >= r.get("gameTime", 0) else "C")
        top, _ = self.pm_top(r.get("token_x", "")) if r else (None, 0)
        p = Position(
            id=fid,
            order_id=f.get("orderId", ""),
            strat=strat,
            mh=mh,
            x_one=x_one,
            event=(o.event if o else r.get("eventId", "")),
            league=r.get("league", ""),
            label=r.get("label", ""),
            token_x=r.get("token_x", ""),
            game_time=r.get("gameTime", 0.0),
            q=q,
            shares=shares,
            stake=stake,
            ts=time.time(),
            status=f.get("status", "MATCHED"),
            shadow=self.mode != "live",
            ask_at_fill=top[2] if top else None,
            mid_at_fill=((top[0] + top[2]) / 2)
            if top and top[0] is not None and top[2] is not None
            else None,
        )
        self.positions[fid] = p
        self.counts["fills"] += 1
        self.counts["filled_usd"] += stake
        self.spent["sx"] += stake
        if o is None:
            p.notes.append("fill of an order this process did not post: q from fillOdds")
        elif live_order:
            o.remaining -= stake
            if o.remaining < 1.0:
                self._drop(o, "FILLED")
        self.log("fill", f"{strat} {p.label} q={q:.4f} N={shares:.2f} ${stake:.2f} ({p.league})")
        if strat == "B":
            if not p.token_x:
                p.hedge_state = "unhedged"
                p.notes.append("no mapping for hedge")
            else:
                p.hedge_state = "hedging"
                asyncio.create_task(
                    self.hedge(p, self.p.hedge_max_loss, self.p.hedge_window_s, t_rx)
                )
        else:
            p.hedge_state = "n/a"
        self.ledger.fill(p)
        self._mark(self.by_mh.get(mh, ()), timed=False)

    def _status(self, p: Position, f: dict) -> None:
        st = f.get("status", p.status)
        if st == p.status:
            return
        p.status = st
        if st == "FAILED":
            p.failed = True
            p.notes.append("SX fill FAILED")
            if p.hedged > 0:
                self.log(
                    "alert",
                    f"SX fill {p.id} FAILED with {p.hedged:.2f} PM shares hedged: naked PM leg",
                )
        if st == "SETTLED":
            s = f.get("settlement") or {}
            try:
                ret = int(s.get("settleReturnAmount") or 0) / USDC_SCALE
                fee = int(s.get("settleFeeAmount") or 0) / USDC_SCALE
                outcome = int(s.get("outcome", -1))
            except (TypeError, ValueError):
                ret, fee, outcome = 0.0, 0.0, -1
            x_won = outcome == (1 if p.x_one else 2)
            pm = (p.hedged if x_won else 0.0) - p.hedge_cost - p.hedge_fee
            p.settle_pnl = ret - fee - p.stake + pm
            p.settled = True
            self.positions.pop(p.id, None)
            self.settled_today = (self.settled_today + [p])[-2000:]
            self.log("settle", f"{p.strat} {p.label} pnl {p.settle_pnl:+.2f}")
        self.ledger.fill(p)

    async def hedge(self, p: Position, max_loss: float, window_s: float, t_rx: float = 0.0) -> None:
        limit = solve_limit(p.q, max_loss)
        t_end = time.time() + window_s
        while time.time() < t_end and not p.failed:
            need = p.shares - p.hedged
            min_sh = max(self.pm.min_shares, 1.0 / max(limit, 0.01))
            if need < min_sh:
                break
            f = await self.pm.buy(
                p.token_x, need, limit, on_sent=self._timer("fill_to_hedge", t_rx)
            )
            t_rx = 0.0  # only the first hedge order is the fill -> hedge latency
            self.counts["hedges"] += 1
            self.hedge_lat = (self.hedge_lat + [f.ms])[-500:]
            if f.shares > 0 and f.avg_price:
                self.spent["pm"] += f.shares * f.avg_price + hedge_fee(f.shares, f.avg_price)
                p.hedged += f.shares
                p.hedge_cost += f.shares * f.avg_price
                p.hedge_fee += hedge_fee(f.shares, f.avg_price)
                if f.status == "delayed" and f.order_id and hasattr(self.pm, "trade_cost"):
                    # the delayed path only knows an upper bound: book the real trades
                    asyncio.create_task(
                        self._true_cost(p, f.order_id, f.shares, f.shares * f.avg_price)
                    )
            self.ledger.hedge(
                p.id, p.token_x, need, f.shares, f.avg_price, limit, f.status, f.error, f.ms
            )
            if f.error:
                self.log("hedge_err", f"{p.label}: {f.error}")
            if p.shares - p.hedged < min_sh:
                break
            await asyncio.sleep(0.2)
        left = p.shares - p.hedged
        p.hedge_state = "hedged" if left < 0.01 else ("partial" if p.hedged > 0 else "unhedged")
        if p.hedged > 0:
            avg = p.hedge_cost / p.hedged
            self.log(
                "hedge",
                f"{p.label} {p.hedged:.2f}/{p.shares:.2f} @ {avg:.4f} lock {p.locked():+.3f}",
            )
        self.ledger.fill(p)

    async def _true_cost(self, p: Position, order_id: str, got: float, booked: float) -> None:
        """Replace a delayed hedge's booked cost with its Polymarket trades (retries ~30 s)."""
        for delay in (2, 5, 10, 15):
            await asyncio.sleep(delay)
            try:
                tc = await self.pm.trade_cost(order_id, p.token_x)
            except Exception as ex:
                self.log("error", f"trade cost {order_id[:12]}: {type(ex).__name__}: {ex}")
                continue
            if tc is None or tc[1] < got - 1e-6:
                continue
            cost, _sz, fee = tc
            book_fee = hedge_fee(got, booked / got) if got > 0 else 0.0
            p.hedge_cost += cost - booked
            p.hedge_fee += fee - book_fee
            self.ledger.fill(p)
            self.log("hedge_cost", f"{p.label}: {booked:.4f} -> {cost:.4f} (avg {cost / got:.4f})")
            return

    async def sweep_orphans(self, mh: str | None = None) -> None:
        """Live: cancel SX orders this process doesn't track.

        mh given (after a DUPLICATE): every unknown order on that market goes now, since no
        post can be in flight for the slot that just failed. Otherwise an unknown order goes on
        its second sighting >= 10 s apart, so a post still awaiting SX's answer is never hit."""
        if self.mode != "live" or not hasattr(self.sx, "open_orders"):
            return
        try:
            rows = await self.sx.open_orders()
        except Exception as ex:
            self.log("error", f"orphan sweep: {type(ex).__name__}: {ex}")
            return
        now = time.time()
        live_ids = set()
        kill = []
        for o in rows:
            oid = o.get("id")
            if not oid:
                continue
            live_ids.add(oid)
            if oid in self.orders:
                continue
            if mh is not None and o.get("marketHash") == mh:
                kill.append(oid)
                continue
            first = self.orphan_seen.setdefault(oid, now)
            if now - first >= 10.0:
                kill.append(oid)
        self.orphan_seen = {k: v for k, v in self.orphan_seen.items() if k in live_ids}
        if not kill:
            return
        try:
            d = await self.sx.cancel(kill)
        except Exception as ex:
            self.log("error", f"orphan cancel: {type(ex).__name__}: {ex}")
            return
        done = {x.get("orderId") for x in d.get("cancelled", [])}
        for oid in done:
            self.orphan_seen.pop(oid, None)
        self.counts["orphans"] += len(done)
        self.log("orphan", f"cancelled {len(done)}/{len(kill)} untracked SX orders")

    async def orphan_loop(self) -> None:
        while True:
            await asyncio.sleep(15)
            await self.sweep_orphans()

    async def rehedge_loop(self) -> None:
        """Slow retries for B shares left unhedged (small residuals, thin books)."""
        while True:
            await asyncio.sleep(5)
            now = time.time()
            for p in list(self.positions.values()):
                if p.strat != "B" or p.hedge_state not in ("partial", "unhedged") or p.failed:
                    continue
                if now - p.ts > self.p.rehedge_for_s or not p.token_x:
                    continue
                await self.hedge(p, self.p.hedge_max_loss_late, 1.0)

    # ------------------------------------------------------------ control
    async def kill(self, reason: str) -> None:
        self.killed, self.kill_reason = True, reason
        self.kill_file.write_text(
            f"{time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())} {reason}\n"
        )
        self.log("KILL", reason)
        await self.cancel_everything("kill")

    def arm(self) -> str | None:
        e = self.exposure()
        if e.day_pnl <= -self.caps.day_loss:
            return "day loss limit reached"
        self.killed, self.kill_reason = False, ""
        self.kill_file.unlink(missing_ok=True)
        self.log("ARM", "armed by operator")
        return None

    def check_health(self, now: float) -> tuple[bool, str]:
        if self.loop_lag_ms > self.p.max_loop_lag_ms:
            return False, f"loop lag {self.loop_lag_ms:.0f} ms"
        if self.pm_books.tokens:
            alive = self.pm_books.alive_age(now)
            if alive is None or alive > 25:
                return False, "polymarket feed down"
        if self.sx_books.enabled and not self.sx_books.connected:
            return False, "sx books disconnected"
        if self.mode == "live":
            if self.account is None or not self.account.healthy:
                return False, "account stream down"
            if now - self.sx.last_hb_ok > self.p.hb_timeout_s - 5:
                return False, "heartbeat stale"
        if now - self.catalog.last_ok > 600:
            return False, "catalog stale"
        return True, "ok"

    # ------------------------------------------------------------ loops
    async def _ticker(self) -> None:
        """Wakes the quote loop every 50 ms (health, sweeps) and measures event-loop lag."""
        while True:
            t0 = time.perf_counter()
            await asyncio.sleep(0.05)
            self.loop_lag_ms = max(0.0, (time.perf_counter() - t0 - 0.05) * 1000)
            self.wake.set()

    async def quote_loop(self) -> None:
        """Event-driven: a book change sets `wake`, so a key is reconciled on the next loop turn
        (no polling delay). The ticker adds a wake-up every 50 ms for health and the sweep."""
        asyncio.create_task(self._ticker())
        last_sweep = last_health = 0.0
        while True:
            await self.wake.wait()
            self.wake.clear()
            now = time.time()
            if now - last_health >= 0.05:
                last_health = now
                ok, why = self.check_health(now)
                if ok != self.healthy:
                    self.healthy, self.health_why = ok, why
                    self.log("health", why)
                    if not ok and self.orders:
                        asyncio.create_task(self._cancel(list(self.orders.values())))
                self.health_why = why
                if not self.killed:
                    e = self.exposure()
                    if e.day_pnl <= -self.caps.day_loss:
                        await self.kill(f"day loss {e.day_pnl:.2f} <= -{self.caps.day_loss}")
            if now - last_sweep > 1.0:
                last_sweep = now
                for k in self.catalog.rows:
                    self.dirty.setdefault(k, 0.0)
                for o in list(self.orders.values()):
                    self.dirty.setdefault((o.mh, o.x_one), 0.0)
                    if not o.cancel_pending and (
                        o.id in self.unconfirmed or (o.mh, o.x_one) not in self.catalog.rows
                    ):
                        asyncio.create_task(self._cancel([o]))
                self.mark_closes(now)
            keys, self.dirty = self.dirty, {}
            for k, t_det in keys.items():
                await self.reconcile(k, now, t_det)

    def mark_closes(self, now: float) -> None:
        """C: record Polymarket's mid at game time (CLV) once kick-off passes."""
        for p in self.positions.values():
            if p.strat == "C" and p.close_mid is None and now >= p.game_time and p.token_x:
                top, _ = self.pm_top(p.token_x)
                if top and top[0] is not None and top[2] is not None and top[2] - top[0] <= 0.05:
                    p.close_mid = (top[0] + top[2]) / 2
                    self.ledger.fill(p)

    async def _beat(self) -> None:
        try:
            await self.sx.heartbeat(self.p.hb_timeout_s)
        except Exception as ex:
            self.log("hb_fail", f"{type(ex).__name__}: {ex}")

    async def heartbeat_loop(self) -> None:
        """Overlapping beats: one slow SX response must not delay the next beat. Health uses
        the send time of the newest successful beat (stale after hb_timeout_s - 5 s)."""
        inflight: set[asyncio.Task] = set()
        while True:
            if len(inflight) < self.p.hb_max_inflight:
                t = asyncio.create_task(self._beat())
                inflight.add(t)
                t.add_done_callback(inflight.discard)
            await asyncio.sleep(self.p.hb_every_s)

    async def reconcile_fills_loop(self) -> None:
        """REST backstop for the account stream: replay /fills-v3 from the oldest unsettled
        position (or the run start), so settlements free capital even across restarts."""
        while True:
            await asyncio.sleep(10)
            t0 = min([p.ts for p in self.positions.values()] + [self.t_start]) - 600
            start = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(t0))
            try:
                for f in await self.sx.fills(start):
                    self.on_fill(f)
            except Exception as ex:
                self.log("error", f"fills poll: {type(ex).__name__}: {ex}")

    async def balances_loop(self) -> None:
        """Live: poll free USDC on both venues. `spent` covers fills between polls."""
        while True:
            try:
                if self.mode == "live":
                    spent0 = dict(self.spent)
                    b = await self.sx.balance()
                    rows = b.get("balances", []) if isinstance(b, dict) else []
                    sx_av = sum(int(x.get("availableAmount") or 0) for x in rows) / 1e6
                    sx_es = sum(int(x.get("escrowedAmount") or 0) for x in rows) / 1e6
                    pm = await self.pm.balance()
                    self.balances.update(sx_available=sx_av, sx_escrowed=sx_es, pm_usdc=pm)
                    # what was spent while we polled stays counted; the rest is in the balances
                    self.spent = {k: max(0.0, self.spent[k] - spent0[k]) for k in self.spent}
                self.balances["t"] = time.time()
            except Exception as ex:
                self.log("error", f"balances: {type(ex).__name__}: {ex}")
            await asyncio.sleep(self.p.balance_poll_s if self.mode == "live" else 60)

    # ------------------------------------------------------------ status
    def status(self) -> dict:
        now = time.time()
        e = self.exposure()

        def pct(xs, q):
            if not xs:
                return None
            s = sorted(xs)
            return round(s[min(len(s) - 1, int(q * len(s)))], 2)

        rows = self.catalog.rows
        orders = []
        for o in sorted(self.orders.values(), key=lambda o: -o.posted):
            r = rows.get((o.mh, o.x_one), {})
            top, _ = self.pm_top(r.get("token_x", "")) if r else (None, 0)
            edge = None
            if top and top[2] is not None:
                edge = (
                    o.q - top[2] - pm_taker_fee(top[2])
                    if o.strat == "B"
                    else (o.q - (top[0] + top[2]) / 2 if top[0] is not None else None)
                )
            orders.append(
                {
                    "strat": o.strat,
                    "label": r.get("label", ""),
                    "teams": r.get("teams", ""),
                    "league": r.get("league", ""),
                    "q": o.q,
                    "stake": o.stake,
                    "remaining": o.remaining,
                    "age_s": now - o.posted,
                    "edge": edge,
                    "cancel_pending": o.cancel_pending,
                }
            )
        allpos = sorted(list(self.positions.values()) + self.settled_today, key=lambda p: -p.ts)
        fills = []
        for p in allpos[:150]:
            m = self.mid(p.token_x) if p.token_x else None
            fills.append(
                {
                    "ts": p.ts,
                    "strat": p.strat,
                    "label": p.label,
                    "league": p.league,
                    "q": p.q,
                    "shares": p.shares,
                    "stake": p.stake,
                    "hedged": p.hedged,
                    "hedge_avg": p.hedge_cost / p.hedged if p.hedged else None,
                    "locked": p.locked(),
                    "mark": p.mark(m),
                    "clv": p.clv(),
                    "state": p.hedge_state,
                    "status": p.status,
                    "settled": p.settled,
                    "settle_pnl": p.settle_pnl,
                    "mid_at_fill": p.mid_at_fill,
                }
            )
        ev = {}
        for p in self.positions.values():
            d = ev.setdefault(
                p.event,
                {"event": p.event, "league": p.league, "fills": 0, "capital": 0.0, "mark": 0.0},
            )
            d["fills"] += 1
            d["capital"] += p.stake + p.hedge_cost
            d["mark"] += p.mark(self.mid(p.token_x) if p.token_x else None)
        b_pos = [p for p in allpos if p.strat == "B"]
        c_pos = [p for p in allpos if p.strat == "C"]
        clvs = [p.clv() for p in c_pos if p.clv() is not None]
        b_edges = [p.locked() / p.hedged for p in b_pos if p.hedged > 0]
        return {
            "now": now,
            "mode": self.mode,
            "killed": self.killed,
            "kill_reason": self.kill_reason,
            "armed": not self.killed,
            "healthy": self.healthy,
            "health": self.health_why,
            "started": self.t_start,
            "strategies": self.p.strategies,
            "caps": self.caps.__dict__,
            "preset": self.p.preset,
            "b_max_q": self.p.b_max_q,
            "theta_b": self.p.theta_b,
            "cash": {
                k: (None if isinstance(v, float) and math.isinf(v) else v)
                for k, v in zip(("sx_room", "pm_room", "source"), self.cash_room(), strict=True)
            },
            "exposure": {
                "total": e.total,
                "unhedged": e.unhedged,
                "c_liability": e.c_liability,
                "day_pnl": e.day_pnl,
                "max_event": max(e.per_event.values(), default=0.0),
            },
            "feeds": {
                "pm_tokens": len(self.pm_books.tokens),
                "pm_books": len(self.pm_books.books),
                "pm_age_s": now - self.pm_books.last_msg if self.pm_books.last_msg else None,
                "pm_alive_s": self.pm_books.alive_age(now),
                "pm_lag_p50": pct(self.pm_books.lag_ms, 0.5),
                "pm_lag_p99": pct(self.pm_books.lag_ms, 0.99),
                "sx_connected": self.sx_books.connected,
                "sx_events": len(self.sx_books.subscribed),
                "sx_pubs": self.sx_books.pubs,
                "account": None if self.account is None else self.account.healthy,
                "catalog_rows": len(rows),
                "catalog_age_s": now - self.catalog.last_ok if self.catalog.last_ok else None,
                "hb_age_s": now - self.sx.last_hb_ok if self.sx.last_hb_ok else None,
                "loop_lag_ms": round(self.loop_lag_ms, 1),
            },
            "latency": {
                "post_p50": pct(self.sx.lat_post, 0.5),
                "post_p99": pct(self.sx.lat_post, 0.99),
                "cancel_p50": pct(self.sx.lat_cancel, 0.5),
                "cancel_p99": pct(self.sx.lat_cancel, 0.99),
                "hedge_p50": pct(self.hedge_lat, 0.5),
                "hedge_p99": pct(self.hedge_lat, 0.99),
            },
            "e2e": {
                n: {"p50": pct(list(dq), 0.5), "p99": pct(list(dq), 0.99), "n": len(dq)}
                for n, dq in self.e2e.items()
            },
            "balances": self.balances,
            "counts": self.counts,
            "sx_stats": self.sx.stats,
            "summary": {
                "b_fills": len(b_pos),
                "b_hedged": sum(1 for p in b_pos if p.hedge_state == "hedged"),
                "b_locked": sum(p.locked() for p in b_pos),
                "b_edge_mean_c": (100 * sum(b_edges) / len(b_edges)) if b_edges else None,
                "c_fills": len(c_pos),
                "c_clv_mean_c": (100 * sum(clvs) / len(clvs)) if clvs else None,
                "c_clv_n": len(clvs),
                "mark_total": sum(f["mark"] for f in fills),
                "settled_pnl": sum(p.settle_pnl or 0 for p in self.settled_today),
                # fill rate since start: share of quoted dollars (every accepted post,
                # requotes included) that got filled, and fills per accepted order
                "fill_rate_usd": (self.counts["filled_usd"] / self.counts["posted_usd"])
                if self.counts["posted_usd"] > 0
                else None,
                "fill_rate_orders": (self.counts["fills"] / self.counts["accepted"])
                if self.counts["accepted"]
                else None,
            },
            "orders": orders,
            "fills": fills,
            "events": sorted(ev.values(), key=lambda d: -d["capital"]),
            "log": [{"ts": t, "kind": k, "msg": m} for t, k, m in self.log_tail[-60:]][::-1],
        }
