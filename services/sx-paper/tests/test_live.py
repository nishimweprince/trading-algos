"""sx-live: signing, ladder, caps, strict mapping, and the engine against fake venues."""

from __future__ import annotations

import asyncio
import time

import pytest
from eth_account import Account
from eth_account.messages import encode_typed_data

from sx_paper.live import risk
from sx_paper.live.engine import Engine, Params, solve_limit
from sx_paper.live.feeds import PmBook, PmBooks
from sx_paper.live.ledger import Ledger
from sx_paper.live.pm_trade import HedgeFill
from sx_paper.live.sx_account import SimSx
from sx_paper.live.sx_trade import (
    NewOrder,
    SxTrader,
    domain_separator,
    fast_digest,
    odds_raw,
    order_digest,
    sign_order,
    typed_order,
)
from sx_paper.maker import min_quote
from sx_paper.match import PmGame, find_game, name_score
from sx_paper.sx_book import SxBook
from sx_paper.units import ODDS_SCALE

KEY = "0x" + "11" * 32
DOMAIN = {
    "name": "OBv3 Escrow",
    "version": "1",
    "chainId": 4162,
    "verifyingContract": "0x890482680C3a0116aBB003B17e7D694D13a6c1eB",
}
STEP = 125 * 10**15


# ---------------------------------------------------------------- signing / ladder
def _trader() -> SxTrader:
    t = SxTrader("k", KEY)
    t.domain = DOMAIN
    t.base_token = "0x6629Ce1Cf35Cc1329ebB4F63202F3f197b3F050B"
    return t


def test_signature_recovers_maker_and_digest_matches():
    t = _trader()
    o = t.build(NewOrder("0x" + "ab" * 32, False, 0.48875, 7.5, 1_900_000_000, "B1"))
    assert o["maker"] == Account.from_key(KEY).address
    assert o["totalBetSize"] == "7500000"
    assert int(o["percentageOdds"]) % STEP == 0
    assert o["salt"].isdigit()  # uint256 as a decimal string
    assert o["timeInForce"] == "GTC" and o["postOnly"] is True
    msg = encode_typed_data(full_message=typed_order(o, DOMAIN))
    assert Account.recover_message(msg, signature=o["orderSignature"]) == o["maker"]
    assert order_digest(o, DOMAIN).startswith("0x") and len(order_digest(o, DOMAIN)) == 66


def test_odds_ladder():
    assert odds_raw(0.40) == 40 * 10**18
    assert odds_raw(0.401) == 40125 * 10**15  # up
    assert odds_raw(0.401, up=False) == 40 * 10**18
    for p in (0.01, 0.33333, 0.5, 0.87654):
        assert odds_raw(p) % STEP == 0 and odds_raw(p, up=False) % STEP == 0
    with pytest.raises(ValueError):
        odds_raw(1.0)


def test_maker_odds_never_worse_than_q():
    t = _trader()
    for q in (0.25125, 0.5, 0.61375):
        o = t.build(NewOrder("0x" + "cd" * 32, True, 1 - q, 5, 1_900_000_000, "x"))
        assert 1 - int(o["percentageOdds"]) / ODDS_SCALE >= q - 1e-12


# ---------------------------------------------------------------- mapping
def test_strict_rejects_generic_word_match():
    # window 6 mismap: SX Tarleton St v Texas Southern -> PM Grambling St v Southern Miss
    assert name_score("Tarleton St", "Grambling St") == 0.5
    assert name_score("Tarleton St", "Grambling St", strict=True) == 0.0
    assert name_score("Texas Southern", "Southern Miss", strict=True) == 0.0
    wrong = PmGame(("Grambling St", "Southern Miss"), 1000.0, [])
    assert find_game("Tarleton St", "Texas Southern", 1000.0, [wrong]) is wrong  # old behaviour
    assert find_game("Tarleton St", "Texas Southern", 1000.0, [wrong], strict=True) is None
    right = PmGame(("Boston Celtics", "Miami Heat"), 1000.0, [])
    assert find_game("Boston Celtics", "Miami Heat", 1100.0, [right], 900, strict=True) is right
    assert find_game("Boston Celtics", "Miami Heat", 3000.0, [right], 900, strict=True) is None


# ---------------------------------------------------------------- risk
class _O:
    def __init__(self, event, strat, remaining):
        self.event, self.strat, self.remaining = event, strat, remaining


def test_caps():
    caps = risk.Caps()
    e = risk.exposure([_O("e1", "B", 10), _O("e1", "B", 10)], [], 0.0)
    assert risk.allow(caps, e, "B", "e1", 10) == "per_event"
    assert risk.allow(caps, e, "B", "e2", 10) is None
    assert risk.allow(caps, e, "B", "e2", 11) == "per_order"
    assert risk.fit_stake(caps, e, "B", "e1", 10) == pytest.approx(5)
    e = risk.exposure([_O(f"e{i}", "C", 10) for i in range(4)], [], 0.0)
    assert risk.allow(caps, e, "C", "e9", 5) == "c_liability"
    e = risk.exposure([], [], -20.0)
    assert risk.allow(caps, e, "B", "e1", 5) == "day_loss"
    e = risk.exposure([_O(f"e{i}", "B", 10) for i in range(10)], [], 0.0)
    assert risk.allow(caps, e, "B", "e99", 5) == "total"


def test_solve_limit():
    lim = solve_limit(0.5, 0.02)
    assert 0.5 - lim - 0.05 * lim * (1 - lim) == pytest.approx(-0.02, abs=1e-6)


# ---------------------------------------------------------------- engine
MH = "0x" + "aa" * 32
TOK = "tokX"


class FakePm:
    min_shares = 5.0

    def __init__(self, frac=1.0, px=None):
        self.calls, self.frac, self.px = [], frac, px

    async def buy(self, token, shares, limit, on_sent=None):
        if on_sent:
            on_sent()
        self.calls.append((token, shares, limit))
        got = shares * self.frac
        return HedgeFill(got, self.px if got else None, "pm1", "matched")


class FakeCatalog:
    def __init__(self, game_time):
        self.rows = {
            (MH, True): {
                "marketHash": MH,
                "outcome_one": True,
                "token_x": TOK,
                "token_not_x": "tokN",
                "eventId": "ev1",
                "gameTime": game_time,
                "league": "NBA",
                "label": "Celtics",
                "teams": "Celtics v Heat",
            }
        }
        self.last_ok = time.time()


class FakeSxBooks:
    enabled = True
    connected = True
    subscribed: set = set()
    pubs = 0

    def __init__(self):
        self.books = {}


def _engine(tmp_path, game_time, pm=None, strategies="BC", caps=None, **params):
    books = PmBooks()
    b = books.books[TOK] = PmBook()
    b.bids, b.asks, b.t_msg = {0.49: 100}, {0.50: 100}, time.time()
    books.tokens, books.last_msg = {TOK}, time.time()
    fills = []
    sx = SimSx(lambda f: fills.append(f))
    e = Engine(
        mode="shadow",
        sx=sx,
        pm=pm or FakePm(px=0.50),
        catalog=FakeCatalog(game_time),
        pm_books=books,
        sx_books=FakeSxBooks(),
        account=None,
        ledger=Ledger(str(tmp_path / "t.sqlite")),
        caps=caps or risk.Caps(),
        params=Params(strategies=strategies, **params),
        state_dir=tmp_path,
    )
    e.index()
    e.healthy = True
    sx.on_fill = e.on_fill
    return e, sx, b


async def _settle():
    for _ in range(20):
        await asyncio.sleep(0)


def test_b_quotes_inplay_and_cancels_when_pm_moves(tmp_path):
    async def go():
        e, sx, b = _engine(tmp_path, time.time() - 600)
        await e.reconcile((MH, True), time.time())
        await _settle()
        assert len(e.orders) == 1
        o = next(iter(e.orders.values()))
        assert o.strat == "B" and o.q >= min_quote(0.50, 0.01, 0.0) - 1e-9
        assert 5 <= o.stake <= 10
        b.asks = {0.56: 100}  # PM ask jumps: the quote no longer locks θ
        await e.reconcile((MH, True), time.time())
        await _settle()
        assert o.id not in e.orders
        assert all(x.q >= min_quote(0.56, 0.01, 0.0) - 1e-9 for x in e.orders.values())

    asyncio.run(go())


def test_b_fill_is_hedged(tmp_path):
    async def go():
        pm = FakePm(px=0.50)
        e, sx, _ = _engine(tmp_path, time.time() - 600, pm)
        await e.reconcile((MH, True), time.time())
        await _settle()
        o = next(iter(e.orders.values()))
        sx.on_tape(
            {
                "marketHash": MH,
                "isBettingOutcomeOne": True,
                "weightedAverageOdds": str(int(o.q * ODDS_SCALE)),
                "totalStake": str(int(200 * 1e6)),
                "betTime": "2100-01-01T00:00:00Z",
                "tradeId": "t1",
            }
        )
        await _settle()
        p = next(iter(e.positions.values()))
        assert pm.calls and pm.calls[0][0] == TOK
        assert pm.calls[0][1] == pytest.approx(p.shares)
        assert p.hedge_state == "hedged" and p.locked() > 0
        c = e.counts
        assert c["accepted"] == 1 and c["posted_usd"] == pytest.approx(o.stake)
        assert c["filled_usd"] == pytest.approx(p.stake)
        S = e.status()["summary"]
        assert S["fill_rate_usd"] == pytest.approx(p.stake / o.stake)
        assert S["fill_rate_orders"] == pytest.approx(1.0)

    asyncio.run(go())


def test_partial_hedge_flags_unhedged(tmp_path):
    async def go():
        e, sx, _ = _engine(tmp_path, time.time() - 600, FakePm(frac=0.0))
        e.p.hedge_window_s = 0.05
        await e.reconcile((MH, True), time.time())
        await _settle()
        o = next(iter(e.orders.values()))
        sx.on_tape(
            {
                "marketHash": MH,
                "isBettingOutcomeOne": True,
                "weightedAverageOdds": str(int(o.q * ODDS_SCALE)),
                "totalStake": str(int(200 * 1e6)),
                "betTime": "2100-01-01T00:00:00Z",
                "tradeId": "t2",
            }
        )
        await asyncio.sleep(0.4)
        p = next(iter(e.positions.values()))
        assert p.hedge_state == "unhedged" and p.unhedged_risk() > 0
        assert risk.allow(e.caps, e.exposure(), "B", "ev2", 5) in (None, "unhedged")

    asyncio.run(go())


def test_c_quotes_pregame_and_stops_near_kickoff(tmp_path):
    async def go():
        gt = time.time() + 3600
        e, sx, _ = _engine(tmp_path, gt, strategies="BC")
        await e.reconcile((MH, True), time.time())
        await _settle()
        o = next(iter(e.orders.values()))
        assert o.strat == "C" and o.q - 0.495 >= 0.005 - 1e-9
        await e.reconcile((MH, True), gt - 30)  # inside the cutoff: cancelled
        await _settle()
        assert not e.orders

    asyncio.run(go())


def test_kill_cancels_and_persists(tmp_path):
    async def go():
        e, sx, _ = _engine(tmp_path, time.time() - 600)
        await e.reconcile((MH, True), time.time())
        await _settle()
        assert e.orders
        await e.kill("test")
        assert not e.orders and (tmp_path / "KILL").exists()
        await e.reconcile((MH, True), time.time())
        await _settle()
        assert not e.orders
        e2, _, _ = _engine(tmp_path, time.time() - 600)
        assert e2.killed
        assert e2.arm() is None and not (tmp_path / "KILL").exists()

    asyncio.run(go())


def test_sx_best_joins_book(tmp_path):
    async def go():
        e, sx, _ = _engine(tmp_path, time.time() - 600, theta_b=0.01)
        bk = SxBook(MH)
        # makers on outcome two at 0.47 -> takers of outcome one pay 0.53 (above our floor 0.5225)
        bk.apply(
            {
                "version": "1",
                "outcomeOne": [],
                "outcomeTwo": [{"percentageOdds": str(47 * 10**18), "size": "50000000"}],
            }
        )
        e.sx_books.books[MH] = bk
        await e.reconcile((MH, True), time.time())
        await _settle()
        o = next(iter(e.orders.values()))
        assert o.q == pytest.approx(0.53)

    asyncio.run(go())


# ---------------------------------------------------------------- latency work
def test_fast_digest_and_signature_match_reference_encoder():
    t = _trader()
    for i in range(5):
        o = t.build(
            NewOrder(
                "0x" + f"{i:02x}" * 32, i % 2 == 0, 0.3 + i / 20, 5 + i, 1_900_000_000 + i, f"c{i}"
            )
        )
        dg = o.pop("_digest")
        assert dg == order_digest(o, DOMAIN)
        assert bytes.fromhex(dg[2:]) == fast_digest(o, domain_separator(DOMAIN))
        assert o["orderSignature"] == sign_order(o, DOMAIN, KEY)


def test_book_change_wakes_and_times_cancel(tmp_path):
    async def go():
        e, sx, b = _engine(tmp_path, time.time() - 600)
        await e.reconcile((MH, True), time.time())
        await _settle()
        assert e.orders and not e.e2e["move_to_cancel"]
        e.wake.clear()
        b.bids, b.asks = {0.55: 100}, {0.56: 100}  # the whole market moves up
        e.on_pm_change(TOK)  # what PmBooks calls on a WS update
        assert e.wake.is_set() and e.dirty[(MH, True)] > 0
        keys, e.dirty = e.dirty, {}
        for k, t_det in keys.items():
            await e.reconcile(k, time.time(), t_det)
        await _settle()
        assert len(e.e2e["move_to_cancel"]) == 1 and e.e2e["move_to_cancel"][0] < 50
        assert len(e.e2e["move_to_replace_post"]) == 1

    asyncio.run(go())


def test_fill_to_hedge_timed(tmp_path):
    async def go():
        e, sx, _ = _engine(tmp_path, time.time() - 600, FakePm(px=0.50))
        await e.reconcile((MH, True), time.time())
        await _settle()
        o = next(iter(e.orders.values()))
        sx.on_tape(
            {
                "marketHash": MH,
                "isBettingOutcomeOne": True,
                "weightedAverageOdds": str(int(o.q * ODDS_SCALE)),
                "totalStake": str(int(200 * 1e6)),
                "betTime": "2100-01-01T00:00:00Z",
                "tradeId": "t9",
            }
        )
        await _settle()
        assert len(e.e2e["fill_to_hedge"]) == 1 and e.e2e["fill_to_hedge"][0] < 50

    asyncio.run(go())


# ---------------------------------------------------------------- micro preset / cash
def test_presets_fill_unset_flags():
    from sx_paper.live.main import args

    a = args(["--preset", "micro"])
    assert (a.strategies, a.cap_order, a.cap_total, a.b_max_q, a.sx_bankroll) == (
        "B",
        5.0,
        25.0,
        0.65,
        15.0,
    )
    a = args(["--preset", "micro", "--cap-order", "7", "--strategies", "BC"])
    assert a.cap_order == 7.0 and a.strategies == "BC" and a.cap_c == 0.0
    a = args([])
    assert a.preset == "standard" and a.cap_order == 10.0 and a.sx_bankroll is None


MICRO = dict(caps=risk.Caps(25, 5, 10, 5, 0, 5), b_max_q=0.65, min_stake=5.0)


def _posted(e):
    return list(e.orders.values())


def test_micro_sizes_to_cash_and_reserves_hedge(tmp_path):
    async def go():
        e, sx, _ = _engine(
            tmp_path, time.time() - 600, strategies="B", sx_bankroll=15.0, pm_bankroll=15.0, **MICRO
        )
        await e.reconcile((MH, True), time.time())
        await _settle()
        (o,) = _posted(e)
        assert o.stake == pytest.approx(5.0)
        sx_room, pm_room, src = e.cash_room()
        assert src == "simulated bankroll"
        assert sx_room == pytest.approx(10.0)
        # a resting B order reserves its whole hedge: shares x worst hedge price
        assert pm_room == pytest.approx(15.0 - 5 / (1 - o.q) * solve_limit(o.q, 0.02))

    asyncio.run(go())


def test_micro_blocks_when_hedge_cash_short(tmp_path):
    async def go():
        e, sx, _ = _engine(
            tmp_path, time.time() - 600, strategies="B", sx_bankroll=15.0, pm_bankroll=4.0, **MICRO
        )
        await e.reconcile((MH, True), time.time())
        await _settle()
        assert not e.orders and e.counts["blocked"].get("cash") == 1

    asyncio.run(go())


def test_b_price_ceiling(tmp_path):
    async def go():
        e, sx, _ = _engine(tmp_path, time.time() - 600, strategies="B", b_max_q=0.40)
        await e.reconcile((MH, True), time.time())
        await _settle()
        assert not e.orders and e.counts["blocked"].get("q_max", 0) >= 1

    asyncio.run(go())


def test_live_without_balances_does_not_quote(tmp_path):
    async def go():
        e, sx, _ = _engine(tmp_path, time.time() - 600, strategies="B", **MICRO)
        e.mode = "live"
        assert e.cash_room()[:2] == (0.0, 0.0)
        await e.reconcile((MH, True), time.time())
        await _settle()
        assert not e.orders
        e.balances.update(sx_available=15.0, pm_usdc=15.0, t=time.time())
        await e.reconcile((MH, True), time.time())
        await _settle()
        assert len(e.orders) == 1 and e.cash_room()[0] == pytest.approx(10.0)

    asyncio.run(go())


def test_b_never_posts_an_unhedgeable_order(tmp_path):
    async def go():
        # $3 of SX room at q ~0.52: 6.3 shares would be hedgeable, but min_stake 5 blocks it
        e, sx, _ = _engine(
            tmp_path, time.time() - 600, strategies="B", sx_bankroll=3.0, pm_bankroll=15.0, **MICRO
        )
        await e.reconcile((MH, True), time.time())
        await _settle()
        assert not e.orders
        # without our floor, $3 at q ~0.52 -> 6.3 shares >= 5: allowed; $2 -> 4.2 shares: not
        for d in ("b", "c"):
            (tmp_path / d).mkdir()
        e2, _, _ = _engine(
            tmp_path / "b", time.time() - 600, strategies="B", sx_bankroll=2.0, pm_bankroll=15.0
        )
        e2.sx.min_order = 1.0
        await e2.reconcile((MH, True), time.time())
        await _settle()
        assert not e2.orders
        e3, _, _ = _engine(
            tmp_path / "c", time.time() - 600, strategies="B", sx_bankroll=3.0, pm_bankroll=15.0
        )
        e3.sx.min_order = 1.0
        await e3.reconcile((MH, True), time.time())
        await _settle()
        (o,) = e3.orders.values()
        assert o.stake / (1 - o.q) >= 5

    asyncio.run(go())


def test_geoblock_allow_list():
    from sx_paper.live.pm_trade import geoblock_ok

    assert geoblock_ok({"blocked": False, "country": "CH"})
    assert geoblock_ok({"blocked": True, "country": "IE"})
    assert geoblock_ok({"blocked": True, "country": "nl"})
    assert not geoblock_ok({"blocked": True, "country": "US"})
    assert not geoblock_ok({"blocked": True, "country": "FR"})
    assert not geoblock_ok({"blocked": True})


# --- Polymarket hedge leg on polymarket-client (fake SDK client, no network) ---


class _FakePm:
    """Stands in for polymarket.AsyncSecureClient."""

    wallet = "0xabc"
    wallet_type = "DEPOSIT_WALLET"

    def __init__(self, resp=None, order=None, exc=None, balance=15_000_000, allowances=None):
        self.resp, self.order, self.exc = resp, order, exc
        self.bal = balance
        self.allow = {"0xex": 1} if allowances is None else allowances
        self.events: list = []
        self.signed: list = []

    async def create_market_order(self, **kw):
        self.events.append("sign")
        self.signed.append(kw)
        return ("signed", kw)

    async def post_order(self, signed):
        self.events.append("post")
        if self.exc:
            raise self.exc
        return self.resp

    async def get_order(self, *, order_id):
        return self.order

    async def get_balance_allowance(self, *, asset_type):
        from types import SimpleNamespace

        if self.bal is None:
            raise RuntimeError("down")
        return SimpleNamespace(balance=self.bal, allowances=self.allow)


def _pmt(fake, sig_type=None):
    from sx_paper.live.pm_trade import PmTrader

    t = PmTrader("0x" + "1" * 64, "0xabc", sig_type=sig_type, client=fake)
    t.wallet_type = fake.wallet_type
    t.ticks["tok"] = 0.01
    return t


def _accepted(status="matched", making="4.80", taking="10"):
    from decimal import Decimal

    from polymarket.models.clob.order_response import AcceptedOrder

    return AcceptedOrder(
        order_id="0xo1",
        status=status,
        making_amount=Decimal(making),
        taking_amount=Decimal(taking),
        trade_ids=(),
        transactions_hashes=(),
    )


def _rejected(code, msg="x"):
    from polymarket.models.clob.order_response import RejectedOrder

    return RejectedOrder(code=code, message=msg)


def test_pm_hedge_matched_fills_and_on_sent_between_sign_and_post():
    fake = _FakePm(resp=_accepted())
    t = _pmt(fake)
    f = asyncio.run(t.buy("tok", 10, 0.537, on_sent=lambda: fake.events.append("sent")))
    assert fake.events == ["sign", "sent", "post"]
    assert f.status == "matched" and f.shares == 10 and abs(f.avg_price - 0.48) < 1e-9
    kw = fake.signed[0]
    # limit floored to the 0.01 tick; spend = 10 x 0.53 floored to the cent; FAK BUY
    assert str(kw["max_price"]) == "0.53" and str(kw["amount"]) == "5.30"
    assert kw["side"] == "BUY" and kw["order_type"] == "FAK" and kw["token_id"] == "tok"
    assert t.stats == {"orders": 1, "errors": 0, "delayed": 0} and len(t.lat) == 1


def test_pm_hedge_spends_what_the_book_says_not_shares_x_limit():
    # 12-03 live: a 6.35-share fill hedged with 6.35 x 0.2525 = $1.61 at 0.22 -> 7.32 shares
    from sx_paper.live.pm_trade import spend_for

    asks = {0.22: 100.0}
    assert spend_for(6.35, 0.25, asks) == pytest.approx(1.39)  # 6.35 x 0.22, not 1.58
    # depth short of N: the rest priced at the limit
    assert spend_for(10, 0.30, {0.20: 4.0}) == pytest.approx(0.8 + 1.8)
    # no book: the old upper bound
    assert spend_for(10, 0.30, None) == pytest.approx(3.0)
    # never below Polymarket's $1 minimum when N x limit reaches it
    assert spend_for(5, 0.25, {0.10: 100.0}) == pytest.approx(1.0)

    fake = _FakePm(resp=_accepted())
    t = _pmt(fake)
    books = PmBooks()
    books.books["tok"] = PmBook()
    books.books["tok"].asks = {0.48: 100.0}
    t.books = books
    asyncio.run(t.buy("tok", 10, 0.537))
    assert str(fake.signed[0]["amount"]) == "4.80" and str(fake.signed[0]["max_price"]) == "0.53"


def test_parallel_posts_cannot_breach_caps(tmp_path):
    # 12-03 live: 25 x $5 resting under a $25 cap; each slow post saw the same free room
    async def go():
        caps = risk.Caps(total=25, per_order=5, per_event=10, unhedged=5, day_loss=5)
        e, sx, _ = _engine(tmp_path, time.time() - 600, strategies="B", caps=caps)
        base = e.catalog.rows[(MH, True)]
        keys = []
        for i in range(12):
            mh = "0x" + f"{i:02x}" * 32
            ev = f"ev{i % 3}"
            for x in (True, False):
                e.catalog.rows[(mh, x)] = {**base, "marketHash": mh, "eventId": ev}
                keys.append((mh, x))
        e.index()
        post = sx.post

        async def slow_post(orders, on_sent=None):
            await asyncio.sleep(0.05)
            return await post(orders, on_sent)

        sx.post = slow_post
        now = time.time()
        for k in keys:
            await e.reconcile(k, now)
        await asyncio.sleep(0.3)
        ex = e.exposure()
        assert e.orders and not e.pending
        assert ex.total <= caps.total + 1e-9
        assert max(ex.per_event.values()) <= caps.per_event + 1e-9
        assert e.counts["blocked"].get("total", 0) + e.counts["blocked"].get("per_event", 0) > 0

    asyncio.run(go())


def test_pm_hedge_fak_zero_fill_is_nomatch_not_error():
    t = _pmt(_FakePm(resp=_rejected("fak_not_filled")))
    f = asyncio.run(t.buy("tok", 10, 0.5))
    assert f.status == "nomatch" and f.shares == 0 and f.error is None
    assert t.stats["errors"] == 0


def test_pm_hedge_rejected_and_exception_count_as_errors():
    from polymarket.errors import PolymarketError

    t = _pmt(_FakePm(resp=_rejected("not_enough_balance", "not enough balance / allowance")))
    f = asyncio.run(t.buy("tok", 10, 0.5))
    assert f.status == "not_enough_balance" and f.error and t.stats["errors"] == 1
    t2 = _pmt(_FakePm(exc=PolymarketError("tick size mismatch")))
    f2 = asyncio.run(t2.buy("tok", 10, 0.5))
    assert f2.status == "error" and t2.stats["errors"] == 1
    assert "tok" not in t2.ticks  # a tick error drops the cached tick


def test_pm_hedge_zero_fill_raised_as_http_400_is_nomatch():
    from polymarket.errors import RequestRejectedError

    msg = "no orders found to match with FAK order. FAK orders are partially filled or killed if no match is found."
    try:
        exc = RequestRejectedError(msg, status=400)
    except TypeError:
        exc = RequestRejectedError(msg)
    t = _pmt(_FakePm(exc=exc))
    f = asyncio.run(t.buy("tok", 10, 0.5))
    assert f.status == "nomatch" and f.error is None and t.stats["errors"] == 0


def test_pm_hedge_delayed_polls_get_order():
    from types import SimpleNamespace

    fake = _FakePm(
        resp=_accepted("delayed", "0", "0"),
        order=SimpleNamespace(size_matched="7.5", status="MATCHED"),
    )
    t = _pmt(fake)
    f = asyncio.run(t.buy("tok", 10, 0.5))
    assert f.shares == 7.5 and f.avg_price == 0.5 and t.stats["delayed"] == 1


def test_pm_hedge_skips_unpriceable_sizes():
    fake = _FakePm(resp=_accepted())
    t = _pmt(fake)
    assert asyncio.run(t.buy("tok", 0.001, 0.5)).status == "skip"
    assert asyncio.run(t.buy("tok", 10, 0.004)).status == "skip"  # below one tick
    assert fake.signed == []
    asyncio.run(t.buy("tok", 10, 0.999))
    assert str(fake.signed[0]["max_price"]) == "0.99"  # capped at 1 - tick


def test_pm_balance_check_and_sig_type_warning(monkeypatch):
    from sx_paper.live import pm_trade

    t = _pmt(_FakePm(allowances={"0xa": 0, "0xb": 5}), sig_type=1)
    assert asyncio.run(t.balance()) == 15.0
    assert asyncio.run(_pmt(_FakePm(balance=None)).balance()) is None

    class _G:
        async def __aenter__(self):
            return self

        async def __aexit__(self, *a):
            return False

        async def get(self, url):
            from types import SimpleNamespace

            return SimpleNamespace(json=lambda: {"blocked": True, "country": "IE"})

    monkeypatch.setattr(pm_trade.httpx, "AsyncClient", lambda **kw: _G())
    chk = asyncio.run(t.check())
    assert chk["balance_pusd"] == 15.0 and chk["allowances_ok"]
    assert chk["allowances_missing"] == ["0xa"]
    assert "DEPOSIT_WALLET" in chk["warning"]  # PM_SIG_TYPE=1 but the wallet is type 3
    t0 = _pmt(_FakePm(allowances={"0xa": 0}))
    assert not asyncio.run(t0.check())["allowances_ok"] and "warning" not in asyncio.run(t0.check())


def test_pm_warm_signs_without_posting_and_swallows_errors():
    fake = _FakePm(resp=_accepted())
    t = _pmt(fake)
    asyncio.run(t.warm("tok"))
    assert fake.events == ["sign"]
    t2 = _pmt(_FakePm())
    t2.ticks.clear()  # the fake has no _ctx: the tick read fails, warm must not raise
    asyncio.run(t2.warm("tok"))


def test_pm_from_env(monkeypatch):
    from sx_paper.live import pm_trade

    monkeypatch.delenv("PM_PRIVATE_KEY", raising=False)
    assert pm_trade.from_env() is None
    monkeypatch.setenv("PM_PRIVATE_KEY", "0x" + "2" * 64)
    monkeypatch.setenv("PM_FUNDER", "0xfund")
    monkeypatch.delenv("PM_SIG_TYPE", raising=False)
    t = pm_trade.from_env()
    assert t.wallet == "0xfund" and t.sig_type_env is None
    monkeypatch.setenv("PM_SIG_TYPE", "3")
    assert pm_trade.from_env().sig_type_env == 3


def test_b_near_certain_ask_does_not_crash(tmp_path):
    """PM ask 0.989 (0.001 tick) puts the B floor at q == 1.0; target must not divide by 0."""

    async def go():
        e, sx, b = _engine(tmp_path, time.time() - 600, strategies="B")
        b.bids, b.asks = {0.985: 100}, {0.989: 100}
        q, stake, why = e.target((MH, True), "B", time.time())
        assert q is None and why == "range"
        await e.reconcile((MH, True), time.time())
        await _settle()
        assert not e.orders

    asyncio.run(go())


def test_catalog_reuses_match_until_games_change(monkeypatch):
    from sx_paper.live import feeds
    from sx_paper.match import PmGame

    calls = []

    def fake_map(m, games, strict=False, max_dt_s=0):
        calls.append(m["marketHash"])
        return [{"marketHash": m["marketHash"], "outcome_one": True}]

    monkeypatch.setattr(feeds, "map_sx_market", fake_map)
    c = feeds.Catalog()
    g1 = [PmGame(("a", "b"), 100.0, [{"id": "1", "clobTokenIds": "[1,2]"}])]
    g2 = [PmGame(("a", "b"), 100.0, [{"id": "1", "clobTokenIds": "[1,2]"}, {"id": "2"}])]
    m = {"marketHash": "0xm", "gameTime": 100}
    assert c._map(m, g1, feeds.games_sig(g1)) == (
        [{"marketHash": "0xm", "outcome_one": True}],
        False,
    )
    assert c._map(m, g1, feeds.games_sig(g1))[1] is True  # same games: cached
    assert c._map(m, g2, feeds.games_sig(g2))[1] is False  # PM added a market: rematch
    assert c._map({**m, "gameTime": 160}, g2, feeds.games_sig(g2))[1] is False  # moved game
    assert calls == ["0xm", "0xm", "0xm"]


def test_heartbeat_freshness_is_send_time_and_beats_overlap(tmp_path):
    async def go():
        e, sx, _ = _engine(tmp_path, time.time() - 600, strategies="B", hb_every_s=0.01)
        started = []

        async def slow_hb(timeout_s):
            t_sent = time.time()
            started.append(t_sent)
            await asyncio.sleep(0.05)
            sx.last_hb_ok = max(sx.last_hb_ok, t_sent)

        sx.last_hb_ok = 0.0
        sx.heartbeat = slow_hb
        task = asyncio.create_task(e.heartbeat_loop())
        await asyncio.sleep(0.03)
        assert len(started) >= 2  # a slow beat does not block the next one
        await asyncio.sleep(0.1)
        task.cancel()
        assert 0 < sx.last_hb_ok <= max(started)

    asyncio.run(go())


def test_timed_out_post_is_tracked_and_cancelled(tmp_path):
    """A post that times out may still rest on SX: track it under its digest and cancel it."""
    from sx_paper.live.sx_trade import PostResult as PR

    async def go():
        e, sx, _ = _engine(tmp_path, time.time() - 600, strategies="B")
        cancelled = []

        async def post(orders, on_sent=None):
            return [PR(n.client_id, "0xdigest", "UNCONFIRMED ReadTimeout") for n in orders]

        async def cancel(ids, on_sent=None):
            cancelled.extend(ids)
            return {
                "cancelled": [],
                "notCancelled": [{"orderId": i, "reason": "NOT_FOUND"} for i in ids],
            }

        sx.post, sx.cancel = post, cancel
        await e.reconcile((MH, True), time.time())
        await _settle()
        assert cancelled == ["0xdigest"]
        assert not e.orders and not e.unconfirmed

    asyncio.run(go())


def test_b_skips_games_without_sx_live_betting(tmp_path):
    """SX answers BETTING_PAUSED to in-play orders when the market has liveEnabled False."""

    async def go():
        e, sx, _ = _engine(tmp_path, time.time() - 600, strategies="B")
        e.catalog.rows[(MH, True)]["liveEnabled"] = False
        q, _, why = e.target((MH, True), "B", time.time())
        assert q is None and why == "not_live"
        await e.reconcile((MH, True), time.time())
        await _settle()
        assert not e.orders and sx.stats["posts"] == 0

    asyncio.run(go())


# ---------------------------------------------------------------- 12-03 review fixes
class _OrphanSx:
    """open_orders / cancel / post for the orphan sweep (live mode)."""

    min_order = 5.0

    def __init__(self, resting, post_error=None):
        self.resting = list(resting)  # dicts with id, marketHash
        self.cancelled: list = []
        self.post_error = post_error

    async def open_orders(self):
        return list(self.resting)

    async def cancel(self, ids, on_sent=None):
        self.cancelled += ids
        self.resting = [o for o in self.resting if o["id"] not in ids]
        return {"cancelled": [{"orderId": i} for i in ids], "notCancelled": []}

    async def post(self, orders, on_sent=None):
        from sx_paper.live.sx_trade import PostResult

        return [PostResult(n.client_id, None, self.post_error) for n in orders]


def test_duplicate_cancels_untracked_order_on_that_market_only(tmp_path):
    async def go():
        e, _, _ = _engine(tmp_path, time.time() - 600, strategies="B")
        e.mode = "live"
        e.cash_room = lambda: (100.0, 100.0, "test")
        other = "0x" + "bb" * 32
        e.sx = _OrphanSx(
            [{"id": "0xorphan", "marketHash": MH}, {"id": "0xelse", "marketHash": other}],
            post_error="DUPLICATE",
        )
        await e.reconcile((MH, True), time.time())
        await _settle()
        assert e.sx.cancelled == ["0xorphan"] and e.counts["orphans"] == 1
        assert "0xelse" in e.orphan_seen  # left for the periodic sweep's second sighting

    asyncio.run(go())


def test_periodic_sweep_needs_two_sightings_and_spares_tracked(tmp_path):
    async def go():
        e, sx, _ = _engine(tmp_path, time.time() - 600, strategies="B")
        await e.reconcile((MH, True), time.time())
        await _settle()
        mine = next(iter(e.orders))
        e.mode = "live"
        e.sx = _OrphanSx([{"id": mine, "marketHash": MH}, {"id": "0xstray", "marketHash": MH}])
        await e.sweep_orphans()
        assert e.sx.cancelled == []  # first sighting
        e.orphan_seen["0xstray"] -= 11  # seen 11 s ago
        await e.sweep_orphans()
        assert e.sx.cancelled == ["0xstray"] and mine in e.orders
        e.mode = "shadow"
        e.sx.resting.append({"id": "0xx", "marketHash": MH})
        await e.sweep_orphans()  # shadow: never touches SX
        assert e.sx.cancelled == ["0xstray"]

    asyncio.run(go())


def test_delayed_hedge_cost_is_amount_not_shares_x_limit_and_trades_correct_it():
    from types import SimpleNamespace

    from sx_paper.live.pm_trade import PmTrader

    # 12-03 fill 1: 6.35 shares, limit 0.22 -> spend 1.39; SX said "delayed", 7.316 matched
    fake = _FakePm(resp=_accepted(status="delayed", making="0", taking="0"))
    fake.order = SimpleNamespace(size_matched="7.31579", status="MATCHED")
    t = _pmt(fake)
    f = asyncio.run(t.buy("tok", 6.349206, 0.2238))
    assert f.status == "delayed" and f.shares == pytest.approx(7.31579)
    assert f.shares * f.avg_price == pytest.approx(1.39)  # not 7.316 x 0.22 = 1.61

    class _Pages:
        def __init__(self, items):
            self.items = items

        async def iter_items(self):
            for x in self.items:
                yield x

    tr = [
        SimpleNamespace(taker_order_id="0xo1", price="0.19", size="7.31579"),
        SimpleNamespace(taker_order_id="0xother", price="0.50", size="3"),
    ]
    fake.list_account_trades = lambda **kw: _Pages(tr)
    cost, size, fee = asyncio.run(PmTrader.trade_cost(t, "0xo1", "tok"))
    assert cost == pytest.approx(1.39, abs=1e-3) and size == pytest.approx(7.31579)
    assert fee > 0


def test_over_hedge_is_not_locked_profit():
    from sx_paper.live.ledger import Position

    p = Position(
        id="f", order_id="o", strat="B", mh=MH, x_one=True, event="e", league="L",
        label="Over", token_x=TOK, game_time=0.0, q=0.2125, shares=6.349, stake=5.0, ts=0.0,
    )  # fmt: skip
    p.hedged, p.hedge_cost, p.hedge_fee = 7.316, 1.39, 0.0
    # locked on the 6.349 matched shares only: 6.349 x (0.2125 - 0.19)
    assert p.locked() == pytest.approx(6.349 * (0.2125 - 1.39 / 7.316), abs=1e-6)
    # the 0.967 extra shares are long X at 0.19: at mid 0.19 they mark flat
    assert p.mark(1.39 / 7.316) == pytest.approx(p.locked(), abs=1e-6)
    assert p.mark(0.0) < p.locked()


def test_pm_liveness_uses_any_frame_not_book_changes():
    b = PmBooks()
    b.shards = [["a"], ["b"]]
    now = 1000.0
    assert b.alive_age(now) is None  # never connected
    b.connected = {0, 1}
    b.on_msg("PONG", now - 3, 0)
    b.on_msg("PONG", now - 5, 1)
    assert b.alive_age(now) == pytest.approx(5)  # quiet books, live sockets
    assert b.last_msg == 0.0  # PONG is not a book change
    b.connected.discard(1)
    assert b.alive_age(now) is None


def test_health_quiet_books_ok_dead_shard_not(tmp_path):
    e, _, _ = _engine(tmp_path, time.time() - 600)
    now = time.time()
    e.pm_books.shards = [["x"]]
    e.pm_books.connected = {0}
    e.pm_books.last_msg = now - 3600  # no book change for an hour
    e.pm_books.shard_seen = {0: now - 4}
    assert e.check_health(now)[1] != "polymarket feed down"
    e.pm_books.shard_seen = {0: now - 30}
    assert e.check_health(now) == (False, "polymarket feed down")


def test_new_pm_shard_gets_grace_but_a_dropped_one_does_not():
    b = PmBooks()
    now = 1000.0
    b.shards = [["a"], ["b"]]
    b.connected = {0}
    b.on_msg("PONG", now - 2, 0)
    b.shard_born = {0: now - 600, 1: now - 5}  # shard 1 added by the catalog 5 s ago
    assert b.alive_age(now) == pytest.approx(2)  # not "down" while it connects
    b.shard_born[1] = now - 25
    assert b.alive_age(now) is None  # never connected after the grace
    b.connected.add(1)
    b.on_msg("PONG", now - 1, 1)
    assert b.alive_age(now) == pytest.approx(2)
    b.connected.discard(1)  # an established shard drops: down at once
    assert b.alive_age(now) is None
