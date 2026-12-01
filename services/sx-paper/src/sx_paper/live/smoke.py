"""sxp-live-smoke: prove the live plumbing on the real accounts without taking risk.

SX (needs SX_API_KEY, SX_PRIVATE_KEY):
  1. metadata (chain 4162), fees (makerPayoutFee must be 0), balance
  2. account stream up; post ONE minimum-size GTC postOnly maker order at maker odds 5% on
     an outcome Polymarket prices at 30-70% (no taker pays ~95% for it); check the returned
     orderId equals our EIP-712 digest, that it shows in GET /orders-v3 and on the stream
  3. cancel it by id; it must land in the "cancelled" bucket
  4. heartbeat lapse: arm a 5 s heartbeat, post a second such order, stop refreshing; after
     15 s it must be gone (SX cancelled it), then disarm (timeoutSeconds 0)
Polymarket (needs PM_PRIVATE_KEY, PM_FUNDER; run from the trading host):
  5. geoblock, API creds, wallet type, pUSD balance, trading approvals; a FAK BUY of $1 at a
     max price of 1¢ on an outcome priced 30-70% (it cannot fill) proves signing and auth.
     --pm-approve first grants missing V2 trading approvals (setup_trading_approvals: a
     gasless relayer transaction for proxy and deposit wallets; an EOA pays gas).
"""

from __future__ import annotations

import argparse
import asyncio
import time

import httpx

from ..poly import UA
from . import pm_trade, sx_trade
from .feeds import Catalog, PmBooks
from .sx_account import AccountStream
from .sx_trade import NewOrder


def ok(msg: str) -> None:
    print(f"  OK   {msg}", flush=True)


def bad(msg: str) -> None:
    print(f"  FAIL {msg}", flush=True)


async def pick_row(http) -> tuple[dict, float]:
    cat = Catalog(back_h=0, ahead_h=12)
    await cat.refresh(http)
    books = PmBooks()
    books.add(cat.tokens())
    await asyncio.sleep(8)
    for r in sorted(cat.rows.values(), key=lambda r: r["gameTime"]):
        b = books.books.get(r["token_not_x"])
        if b and b.bids and b.asks and r["gameTime"] - time.time() > 1800:
            mid = (max(b.bids) + min(b.asks)) / 2
            if 0.3 <= mid <= 0.7:
                for t in books.tasks:
                    t.cancel()
                return r, mid
    raise SystemExit("no suitable pregame market found")


async def sx_part(a) -> None:
    print("SX", flush=True)
    sx = sx_trade.from_env()
    if sx is None:
        bad("SX_API_KEY / SX_PRIVATE_KEY not set")
        return
    await sx.load_metadata()
    ok(f"metadata chain {sx.domain['chainId']} min order ${sx.min_order} step {sx.step_units}")
    fees = await sx.fees()
    (ok if float(fees.get("makerPayoutFee", 1) or 0) == 0 else bad)(f"fees {fees}")
    ok(f"balance {await sx.balance()}")
    seen: dict[str, dict] = {}
    acct = AccountStream(
        sx.address, sx.realtime_token, lambda f: None, lambda o: seen.__setitem__(o.get("id"), o)
    )
    await acct.start()
    await asyncio.sleep(3)
    (ok if acct.healthy else bad)(
        f"account stream {'up' if acct.healthy else 'DOWN'} for {sx.address}"
    )
    async with httpx.AsyncClient(headers=UA, timeout=30) as http:
        r, mid = await pick_row(http)
    # We bet not-X (PM prices it at `mid`, 30-70%) at maker odds 5%: a taker would pay 95% for
    # X, which is worth about 1 - mid (30-70%). Nobody takes it.
    n = NewOrder(
        r["marketHash"],
        not r["outcome_one"],
        0.05,
        sx.min_order,
        int(time.time() + 600),
        f"smoke{int(time.time())}",
    )
    print(
        f"  ..   {r['teams']} / maker on not-{r['label']} (PM mid {mid:.3f}) at 5%, ${sx.min_order}",
        flush=True,
    )
    res = (await sx.post([n]))[0]
    if not res.order_id:
        bad(f"post: {res.error}")
        return
    ok(f"posted {res.order_id}")
    (ok if res.digest_ok else bad)(f"orderId == local EIP-712 digest: {res.digest_ok}")
    await asyncio.sleep(3)
    listed = any(o.get("id") == res.order_id for o in await sx.open_orders())
    (ok if listed else bad)(f"in GET /orders-v3: {listed}")
    (ok if res.order_id in seen else bad)(f"on account:orders_v3 stream: {res.order_id in seen}")
    d = await sx.cancel([res.order_id])
    done = any(x.get("orderId") == res.order_id for x in d.get("cancelled", []))
    (ok if done else bad)(f"cancel by id: {d}")
    if a.skip_heartbeat:
        return
    await sx.heartbeat(5)
    res2 = (
        await sx.post(
            [
                NewOrder(
                    n.market_hash,
                    n.maker_outcome_one,
                    0.05,
                    sx.min_order,
                    int(time.time() + 600),
                    f"smokehb{int(time.time())}",
                )
            ]
        )
    )[0]
    ok(f"heartbeat armed (5 s), posted {res2.order_id}; waiting 15 s without refresh")
    await asyncio.sleep(15)
    still = any(o.get("id") == res2.order_id for o in await sx.open_orders())
    (bad if still else ok)(f"heartbeat lapse cancelled the order: {not still}")
    if still:
        await sx.cancel([res2.order_id])
    await sx.heartbeat(0)
    ok("heartbeat disarmed")


async def pm_part(a) -> None:
    print("Polymarket", flush=True)
    pm = pm_trade.from_env()
    if pm is None:
        bad("PM_PRIVATE_KEY not set")
        return
    try:
        await pm.start()
        ok(f"API creds derived; wallet {pm.client.wallet} type {pm.wallet_type}")
        if a.pm_approve:
            await pm.approve()
            ok("setup_trading_approvals done")
        chk = await pm.check()
        ok(f"{chk}")
    except Exception as e:
        bad(f"{type(e).__name__}: {e}")
        return
    if chk.get("warning"):
        print(f"  note {chk['warning']}", flush=True)
    (ok if chk["balance_pusd"] > 0 else bad)(f"pUSD balance ${chk['balance_pusd']:.2f}")
    (ok if chk["allowances_ok"] else bad)(
        "trading approvals"
        + (f" (zero for {chk['allowances_missing']})" if chk["allowances_missing"] else "")
        + ("" if chk["allowances_ok"] else ": run sxp-live-smoke --pm-only --pm-approve")
    )
    async with httpx.AsyncClient(headers=UA, timeout=30) as http:
        r, _ = await pick_row(http)
    tok = r["token_x"]
    await pm.warm(tok)
    t0 = time.perf_counter()
    await pm._sign(tok, 1.0, 0.5)
    ok(f"warm sign {(time.perf_counter() - t0) * 1000:.2f} ms (tick {pm.ticks.get(tok)})")
    f = await pm.buy(tok, 100, 0.01)
    (ok if f.status == "nomatch" and f.error is None else bad)(
        f"FAK $1 @ max 0.01 on {r['label']}: status={f.status} got={f.shares} err={f.error} {f.ms:.0f} ms"
    )


async def run(a) -> None:
    if not a.pm_only:
        await sx_part(a)
    if not a.sx_only:
        await pm_part(a)


def main() -> None:
    p = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    p.add_argument("--sx-only", action="store_true")
    p.add_argument("--pm-only", action="store_true")
    p.add_argument("--skip-heartbeat", action="store_true")
    p.add_argument(
        "--pm-approve", action="store_true", help="grant missing Polymarket trading approvals"
    )
    asyncio.run(run(p.parse_args()))


if __name__ == "__main__":
    main()
