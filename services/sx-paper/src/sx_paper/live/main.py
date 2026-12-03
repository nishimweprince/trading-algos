"""sxp-live: run strategies B and C live (or in shadow) with the panel on 127.0.0.1:8093.

  sxp-live --mode shadow            no orders; fills simulated from the public tape
  sxp-live --mode live              real orders (needs the env below and an unblocked host)

Environment (/etc/sx-live.env, root 600):
  SX_API_KEY        SX API key of the trading account (x-sx-api-key)
  SX_PRIVATE_KEY    the account's EOA key (signs orders; must own the deployed proxy)
  PM_PRIVATE_KEY    Polymarket signer key
  PM_FUNDER         Polymarket proxy / funder address (holds the USDC)
  PM_SIG_TYPE       optional; the wallet type is derived from PM_FUNDER (warned on mismatch)
  SX_LIVE_UI_TOKEN  secret for the panel's Kill / Arm buttons

On start (live): metadata and fees are checked, the Polymarket geoblock is checked, and every
open SX order of the account is cancelled. On SIGTERM: cancel all, then exit. If the process
dies, SX's heartbeat (15 s) cancels everything.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import signal
import time
import traceback
from pathlib import Path

import httpx

from ..memory import collect_forever
from ..poly import UA
from ..sx import BASE as SX_BASE
from . import pm_trade, sx_trade
from .engine import Engine, Params
from .feeds import Catalog, PmBooks, SxBooks, Tape
from .ledger import Ledger
from .risk import Caps
from .sx_account import AccountStream, SimSx
from .ui import PAGE

# Presets fill every setting the command line leaves unset.
PRESETS: dict[str, dict] = {
    # $100 account, both strategies (owner, 2026-11-30)
    "standard": {
        "strategies": "BC",
        "cap_total": 100.0,
        "cap_order": 10.0,
        "cap_event": 25.0,
        "cap_unhedged": 10.0,
        "cap_c": 40.0,
        "day_loss": 20.0,
        "b_max_q": 0.98,
        "min_stake": 0.0,
        "sx_bankroll": None,
        "pm_bankroll": None,
    },
    # $15 on each venue (owner, 2026-11-30): B only, $5 orders (SX's own minimum is $1). The total cap
    # bounds SX stakes + hedge cost together, so neither $15 balance can be overrun;
    # q <= 0.65 keeps one fill's hedge (about $5 x q/(1-q)) under ~$10. Shadow simulates
    # the two $15 bankrolls; live sizes from the real balances.
    "micro": {
        "strategies": "B",
        "cap_total": 25.0,
        "cap_order": 5.0,
        "cap_event": 10.0,
        "cap_unhedged": 5.0,
        "cap_c": 0.0,
        "day_loss": 5.0,
        "b_max_q": 0.65,
        "min_stake": 5.0,
        "sx_bankroll": 15.0,
        "pm_bankroll": 15.0,
    },
}


def args(argv: list[str] | None = None) -> argparse.Namespace:
    a = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    a.add_argument("--mode", choices=["shadow", "live"], default="shadow")
    a.add_argument("--preset", choices=sorted(PRESETS), default="standard")
    a.add_argument("--strategies", help="B, C or BC (preset)")
    a.add_argument("--state", default="/var/lib/sx-live")
    a.add_argument("--host", default="127.0.0.1")
    a.add_argument("--port", type=int, default=8093)
    for flag in ("cap-total", "cap-order", "cap-event", "cap-unhedged", "cap-c", "day-loss"):
        a.add_argument(f"--{flag}", type=float, help="(preset)")
    a.add_argument("--b-max-q", type=float, help="B: highest q quoted (preset)")
    a.add_argument("--min-stake", type=float, help="floor per SX order in USDC (preset)")
    a.add_argument("--sx-bankroll", type=float, help="shadow: simulated SX USDC (preset)")
    a.add_argument("--pm-bankroll", type=float, help="shadow: simulated Polymarket USDC (preset)")
    # 12-03: 1c -> 2c (3 live fills), then 1.5c by the owner after the review showed the
    # hedges fill at the ask and 2c got 0 fills overnight
    a.add_argument("--theta-b", type=float, default=0.015)
    a.add_argument("--theta-c", type=float, default=0.005)
    a.add_argument("--ahead-h", type=float, default=8.0)
    a.add_argument("--catalog-s", type=float, default=60.0)
    a.add_argument(
        "--capture", type=float, default=0.25, help="shadow fill share of each taker bet"
    )
    a.add_argument(
        "--start-killed", action="store_true", help="start with quoting off (arm on the panel)"
    )
    ns = a.parse_args(argv)
    for k, v in PRESETS[ns.preset].items():
        if getattr(ns, k) is None:
            setattr(ns, k, v)
    return ns


async def serve(engine: Engine, host: str, port: int) -> None:
    token = os.environ.get("SX_LIVE_UI_TOKEN", "")

    async def handle(reader, writer) -> None:
        try:
            line = (await asyncio.wait_for(reader.readline(), 5)).decode(errors="replace")
            headers = {}
            while True:
                h = await asyncio.wait_for(reader.readline(), 5)
                if h in (b"\r\n", b"\n", b""):
                    break
                k, _, v = h.decode(errors="replace").partition(":")
                headers[k.strip().lower()] = v.strip()
            parts = line.split(" ")
            method, path = (parts[0], parts[1]) if len(parts) > 1 else ("GET", "/")
            path = path.split("?")[0].rstrip("/") or "/"
            code, ctype, body = 200, "application/json", b""
            if method == "GET" and path.endswith("/api/state"):
                body = json.dumps(engine.status(), default=str).encode()
            elif method == "POST" and (path.endswith("/api/kill") or path.endswith("/api/arm")):
                if not token or headers.get("x-token") != token:
                    code, body = 403, b'{"error":"bad or missing control token"}'
                elif path.endswith("/api/kill"):
                    await engine.kill("operator (panel)")
                    body = b'{"ok":true}'
                else:
                    err = engine.arm()
                    code, body = (
                        (409, json.dumps({"error": err}).encode()) if err else (200, b'{"ok":true}')
                    )
            elif method == "GET" and path in ("/", "/index.html"):
                ctype, body = "text/html; charset=utf-8", PAGE.encode()
            else:
                code, body = 404, b'{"error":"not found"}'
            writer.write(
                f"HTTP/1.1 {code} X\r\nContent-Type: {ctype}\r\nContent-Length: {len(body)}\r\n"
                f"Cache-Control: no-store\r\nConnection: close\r\n\r\n".encode()
                + body
            )
            await writer.drain()
        except Exception:
            pass
        finally:
            writer.close()

    srv = await asyncio.start_server(handle, host, port)
    async with srv:
        await srv.serve_forever()


async def run(a: argparse.Namespace) -> None:
    state = Path(a.state)
    state.mkdir(parents=True, exist_ok=True)  # noqa: ASYNC240 (once, at start)
    caps = Caps(a.cap_total, a.cap_order, a.cap_event, a.cap_unhedged, a.cap_c, a.day_loss)
    params = Params(
        theta_b=a.theta_b,
        theta_c=a.theta_c,
        c_ahead_h=a.ahead_h,
        strategies=a.strategies.upper(),
        preset=a.preset,
        b_max_q=a.b_max_q,
        min_stake=a.min_stake,
        sx_bankroll=a.sx_bankroll,
        pm_bankroll=a.pm_bankroll,
    )
    ledger = Ledger(str(state / f"{a.mode}.sqlite"))
    api_key = os.environ.get("SX_API_KEY", "")
    if not api_key and a.mode == "live":
        raise SystemExit("SX_API_KEY is required")
    if not api_key:
        print(
            "no SX_API_KEY: shadow runs without SX books (q ignores the SX best price)", flush=True
        )
    http = httpx.AsyncClient(headers={**UA, "x-sx-api-key": api_key}, timeout=30)

    async def token() -> str:
        r = await http.get(f"{SX_BASE}/user/realtime-token-v3/api-key")
        if r.status_code in (401, 403):
            from centrifuge import UnauthorizedError

            raise UnauthorizedError()
        r.raise_for_status()
        j = r.json()
        return j.get("token") or j.get("data", {}).get("token")

    holder: dict = {}

    def on_fill(f: dict) -> None:
        if "engine" in holder:
            holder["engine"].on_fill(f)

    account = None
    tape = None
    if a.mode == "live":
        sx = sx_trade.from_env()
        pm = pm_trade.from_env()
        if sx is None or pm is None:
            raise SystemExit("live needs SX_API_KEY, SX_PRIVATE_KEY and PM_PRIVATE_KEY")
        await sx.load_metadata()
        fees = await sx.fees()
        print(f"sx fees: {fees}", flush=True)
        if float(fees.get("makerPayoutFee", 0) or 0) > 0:
            raise SystemExit(
                f"makerPayoutFee is {fees.get('makerPayoutFee')}: the edge model assumes 0; refusing"
            )
        await pm.start()
        chk = await pm.check()
        print(f"polymarket: {chk}", flush=True)
        if not chk["allowances_ok"]:
            raise SystemExit("Polymarket: no trading approvals; run sxp-live-smoke --pm-approve")
        await sx.cancel_all()
        account = AccountStream(sx.address, sx.realtime_token, on_fill, lambda o: None)
        print(f"live as {sx.address}; min order ${sx.min_order}", flush=True)
    else:
        sx = SimSx(on_fill, capture=a.capture)
        meta = (await http.get(f"{SX_BASE}/metadata/obv3")).json()["data"]
        sx.min_order = int(meta["limits"]["orderSizeMinimumBaseUnits"]) / 1e6
        pm = None
        tape = Tape(sx.on_tape)

    catalog = Catalog(ahead_h=a.ahead_h)
    pm_books = PmBooks()
    sx_books = SxBooks(http, token)
    sx_books.enabled = bool(api_key)
    if pm is None:
        pm = pm_trade.SimPm(pm_books)
    else:
        pm.books = pm_books  # a hedge spends what the book says its shares cost
    engine = Engine(
        mode=a.mode,
        sx=sx,
        pm=pm,
        catalog=catalog,
        pm_books=pm_books,
        sx_books=sx_books,
        account=account,
        ledger=ledger,
        caps=caps,
        params=params,
        state_dir=state,
    )
    holder["engine"] = engine
    pm_books.on_change = engine.on_pm_change
    sx_books.on_change = engine.on_sx_change
    if a.start_killed and not engine.killed:
        await engine.kill("started with --start-killed")
    engine.log(
        "start",
        f"mode={a.mode} preset={a.preset} strategies={params.strategies} caps={caps.__dict__} b_max_q={a.b_max_q} bankrolls(shadow)={a.sx_bankroll}/{a.pm_bankroll}",
    )

    await catalog.refresh(http)
    engine.index()
    if sx_books.enabled:
        await sx_books.start()

    async def catalog_loop() -> None:
        warmed: dict[str, float] = {}  # token -> last warm; the SDK cache lasts 10 min
        while True:
            try:
                if time.time() - catalog.last_ok > a.catalog_s - 1:
                    await catalog.refresh(http)
                    engine.index()
                pm_books.add(catalog.tokens())
                evs: dict[str, set[str]] = {}
                for r in catalog.rows.values():
                    evs.setdefault(r["eventId"], set()).add(r["marketHash"])
                if sx_books.enabled:
                    await sx_books.sync(evs)
                if isinstance(pm, pm_trade.PmTrader):
                    soon = [
                        r["token_x"]
                        for r in catalog.rows.values()
                        if r["gameTime"] - time.time() < 3600
                        and time.time() - warmed.get(r["token_x"], 0.0) > 300
                    ]
                    for tok in soon[:40]:
                        await pm.warm(tok)
                        warmed[tok] = time.time()
            except Exception as e:
                engine.log("error", f"catalog: {type(e).__name__}: {e}")
            await asyncio.sleep(5)

    stop = asyncio.Event()
    crashed: list[str] = []

    def supervise(t: asyncio.Task) -> None:
        # A background loop that raises would otherwise die silently (the task list holds
        # the reference, so asyncio never logs it): log it, cancel orders and exit non-zero
        # so systemd restarts the unit.
        if t.cancelled() or t.exception() is None:
            return
        ex = t.exception()
        tb = "".join(traceback.format_exception(ex)).rstrip()
        print(f"task {t.get_name()} crashed:\n{tb}", flush=True)
        engine.log("error", f"task {t.get_name()} crashed: {type(ex).__name__}: {ex}")
        crashed.append(t.get_name())
        stop.set()

    tasks = [
        asyncio.create_task(catalog_loop(), name="catalog"),
        asyncio.create_task(engine.quote_loop(), name="quote_loop"),
        asyncio.create_task(engine.rehedge_loop(), name="rehedge_loop"),
        asyncio.create_task(engine.balances_loop(), name="balances_loop"),
        asyncio.create_task(serve(engine, a.host, a.port), name="panel"),
        asyncio.create_task(collect_forever({}), name="gc"),
    ]
    if account is not None:
        await account.start()
        tasks += [
            asyncio.create_task(engine.heartbeat_loop(), name="heartbeat"),
            asyncio.create_task(engine.reconcile_fills_loop(), name="fills_poll"),
            asyncio.create_task(engine.orphan_loop(), name="orphans"),
        ]
    if tape is not None:
        tasks.append(asyncio.create_task(tape.run(http), name="tape"))
    for t in tasks:
        t.add_done_callback(supervise)

    loop = asyncio.get_running_loop()
    for sig in (signal.SIGTERM, signal.SIGINT):
        loop.add_signal_handler(sig, stop.set)
    print(f"panel on http://{a.host}:{a.port}/", flush=True)
    await stop.wait()
    engine.log("stop", ("crash" if crashed else "signal") + ": cancelling everything")
    await engine.cancel_everything("shutdown")
    for t in tasks:
        t.cancel()
    # Orders are cancelled and the ledger is written (autocommit). Exit now rather than wait
    # for every WebSocket close handshake (up to 10 s per Polymarket shard).
    print("stopped" + (f" after crash of {', '.join(crashed)}" if crashed else ""), flush=True)
    os._exit(1 if crashed else 0)


def main() -> None:
    asyncio.run(run(args()))


if __name__ == "__main__":
    main()
