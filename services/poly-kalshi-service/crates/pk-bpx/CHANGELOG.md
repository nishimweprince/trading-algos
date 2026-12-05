# pk-bpx changelog

The spec asks for one entry per milestone. The code for M0–M6 was built in
one pass on `feat/pk-bpx` while the Azure VM was being set up, so each entry
lists what that milestone delivers in this branch and what its acceptance
still needs on the host.

## Lead–lag and latch fixes (2026-12-05)
- Lead–lag: each k has its own Binance window, reset on every counted
  move, and "Backpack first" now means Backpack's range crossed k before
  Binance's did. Before, a Backpack-first move was recounted on every
  Binance tick for up to 1 s, and Backpack following within the same second
  counted as leading (12-03..05 panels: ~6M "moves" a day, Binance leading
  ~1%). Those panels are void for G1.
- Risk: `set_pnl` reports a daily-loss latch once. It used to report it on
  every tick while halted, which journaled, alerted and cancelled about once
  a second (78k `risk` records on 12-05).

## Streaming report (2026-12-05)
- `report` folds the journal one record at a time. It used to parse 3 days
  (~470 MB of JSON) into memory, which exhausted the 3.8 GB VM and hung it.
  RUNBOOK §9 now runs it under `systemd-run --scope -p MemoryMax=768M`.

## Public status page (2026-12-03)
- The page moves from `/bpx` to `/` and takes the design of the sx-live
  page: summaries (results, risk, maker, taker, feeds, recorder), a chart of
  Backpack's mid against fair, and tables for markets, books, fee tiers,
  markouts, lead-lag, open orders and the log.
- The page and the `GET /v1/bpx/*` reads no longer need `X-API-Key`, so
  anyone with https://bpx.nishimweprince.dev/ can watch the shadow run. The
  POST controls (kill, ack, flatten) still need it. A router test covers
  both.

## M0–M6 code, M7 draft (2026-12-03)

### M0: skeleton, config, netprobe
- Crate `pk-bpx` in the pk workspace. It depends on pk-svc, pk-venue-core,
  pk-tape and pk-stats only. `scripts/check-pk-bpx-isolation.sh` passes:
  pk-trader's tree is identical to main, pk-bpx has no pk-exec, pk-feeds or
  pk-trader, and nothing depends on pk-bpx. The only workspace addition is
  `proptest` (dev).
- Config from `.env.bpx` (mode 0600 enforced). Live needs
  `PK_BPX_LIVE_CONFIRM=yes`, plus `PK_BPX_MAKER_LIVE_CONFIRM=yes` when the
  maker is on, plus keys. The taker stays shadow without its own confirm.
  Secrets are kept out of the config fingerprint. `.env.example.bpx` is
  covered by a test that checks it parses as shadow with no confirm set.
- `/health/live`, `/health/ready`; `netprobe` (warm HTTP/2 RTT, cold
  DNS/TCP/TLS, WS handshakes, CDN headers, Azure/AWS metadata).
- *Host acceptance pending:* the 24 h netprobe in two Azure zones (G0).

### M1: signing, REST, preflight
- Ed25519 signer (`instruction=…` sorted params, batch strings, WS
  subscribe). Golden vectors in `tests/vectors/`, signed independently with
  OpenSSL.
- REST client over a warm HTTP/2 connection; weight/IP/history budget with
  429 back-off; read-only `preflight`.
- *Host acceptance pending:* preflight on the real account.

### M2: feeds, books, S0 model, status
- Generic WS feed (reconnect, silence, recycle, tape); Backpack public and
  private streams; Binance combined streams. L2 books on integer ticks
  (512-level cap, gap resnapshot ≤ 1/s, crossed-book check). Tape via
  pk-tape, written by the engine thread in consumption order.
- Fair (microprice ÷ USDC/USDT, basis EWMA), σ, directional guard, USDC
  cross-check, stablecoin guard, lead-lag panel; `/v1/bpx/*` and the `/bpx`
  page.
- Verified on public data (VERIFIED.md 4, 4b): depth snapshot path and
  bridging. **Fix:** the bookTicker cross-check now compares on the same
  update id (spec 6.5). Before the fix it resynced every ~3 s, because
  bookTicker can stall seconds behind depth. **Fix:** a snapshot that lands
  after the book has re-synced is ignored, not applied, so it can no longer
  rewind the book and fake a gap.
- *Host acceptance pending:* 72 h of S0.

### M3: instruments, order state machine, mock venue
- Decimal rounding on the venue grid (proptests); order state machine
  (pending, open, 202 cancel, unknown, lost; fill dedupe by trade id).
- `tests/mock_bpx.rs`: an h2c mock Backpack that verifies every request's
  Ed25519 signature from the bytes on the wire, and drives the real REST
  client and gateway. `tests/engine_scenarios.rs` covers spec 18.2 #1–#10 at
  engine level. **Fix:** a REST place timeout now marks the order Unknown;
  before, the timeout was only journaled.

### M4: shadow venue, strategies, replay, report
- Shadow venue (latency, queue-aware maker fills with cancel-ahead,
  speed-bumped taker sweep). Maker S1, taker S2 (shadow measurement only),
  unwind S3, markouts, ledger, fee-tier viability table.
- `replay` with a SHA-256 state hash. It is deterministic on a synthetic
  fixture (and differs at another RTT) and on a real 4-minute tape (1.06M
  lines, same hash twice). `report`: daily results, viability, G2/G4 checks.
- Deviation: spec 18.3 asks for a 10-minute fixture tape checked in under
  `tests/fixtures/`. Instead the fixture is generated deterministically in
  `tests/common` (no binary in git) and written through the real pk-tape
  recorder.

### M5: risk and safety
- BpxRisk over RiskGuard: daily loss, drawdown, open notional, orders,
  rejects, 429s, fill burst, adverse markout, reconcile drift, clock. Kill
  file and `/v1/bpx/kill`, `/kill/ack`, `/flatten`; reconcile every 15 s;
  live start sequence (clock gate, foreign-order refusal, cancel-all,
  private stream, reconcile); SIGTERM cancel-all; private-stream grace
  cancel.
- Telegram commands are not built (pk-svc alerts are send-only). Use the
  kill file or the API (RUNBOOK §10).
- *Host acceptance pending:* drills in shadow.

### M6: watchdog, units, probe-orders
- `pk-bpx-watchdog`: on a stale heartbeat while `live.flag` exists, it sets
  the kill file and cancels all orders until none remain open. It never
  places orders. Units: `pk-bpx.service`, `pk-bpx-watchdog.service`,
  `pk-unit-alert-bpx@.service` (backpack), `infra/chrony/azure-ptp.conf`,
  `scripts/deploy-pk-bpx.sh`.
- `probe-orders --confirm` (far post-only bids, ack and cancel latency).
- *Host acceptance pending:* 20 real probe orders; the kill -9 drill.

### M7 (draft)
- `PREREG.md` drafted with the spec §15 gates and the Azure G0 additions. It
  is frozen in its own commit before the shadow soak.
