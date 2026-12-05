# pk-bpx runbook (Azure Japan East host)

Backpack spot maker referenced to Binance spot. It is shadow by default; live
needs confirm flags that a person sets by hand on the host. Spec:
`pk-bpx-spot-spec.md` v1.0. Gates: `PREREG.md`. Venue facts: `VERIFIED.md`.

All commands run on the VM as `backpack` from
`~/trading-algos/services/poly-kalshi-service` unless noted.

## Host

- Host (2026-12-03): `backpack@52.246.164.45`, Azure Japan East (regional,
  no availability zone), Standard_D2als_v7 (2 vCPU, 3.8 GB), Ubuntu 24.04,
  29 GB OS disk, `/dev/ptp_hyperv` present. SSH:
  `ssh -i backpack_key.pem backpack@52.246.164.45`. VERIFIED.md #1 suggests
  Backpack's WS origin is AWS ap-northeast-1, so expect a cross-cloud hop.
- CPU: 2 vCPU. To pin, uncomment `CPUAffinity=` in
  `infra/systemd/pk-bpx*.service` (engine 1, watchdog 0).
- Disk: the tape runs about 300 MB/hour for 3 symbols at full depth (about
  7 GB/day), so the 29 GB OS disk fills in about 3 days. Attach a data disk
  for `data/`, or set `PK_BPX_RAW_DEPTH=l1`, and prune old tape days.
- Inbound: SSH only. The API listens on 127.0.0.1:8058, and a Cloudflare
  Tunnel (`cloudflared`, token in `/etc/cloudflared/token`) publishes it at
  https://bpx.nishimweprince.dev/. The page (`/`) and every `GET /v1/bpx/*`
  read are public. Only the controls (`POST /v1/bpx/kill`, `/kill/ack`,
  `/flatten`) need `X-API-Key: $PK_BPX_API_KEY`. Before going live, put
  Cloudflare Access in front of the hostname or make the reads private
  again (`src/api.rs`).

## 1. Install (once)

```bash
sudo apt-get update && sudo apt-get install -y build-essential pkg-config libssl-dev chrony git zstd
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
# Clock: the Hyper-V PTP clock, not the internet pool.
ls -l /dev/ptp_hyperv          # must exist on current Azure images
# (deploy-pk-bpx.sh installs infra/chrony/azure-ptp.conf into /etc/chrony/conf.d/)
```

From the laptop (it ships committed HEAD as a git bundle, builds on the host,
installs the units and the chrony config, and never touches `.env.bpx`):

```bash
services/poly-kalshi-service/scripts/deploy-pk-bpx.sh backpack@<vm> -i ~/.ssh/<key>
```

Then on the VM:

```bash
sudo systemctl restart chrony && chronyc sources -v && chronyc tracking   # PHC0 selected, offset in µs
cp .env.example.bpx .env.bpx && chmod 0600 .env.bpx
```

## 2. The Backpack key (on the VM only)

1. On backpack.exchange create an API key with **trade + read**, and **no
   withdrawal** permission (VERIFIED.md #11).
2. `nano .env.bpx` and fill `BPX_API_KEY` (the base64 public key) and
   `BPX_API_SECRET` (the base64 32-byte seed). Set `PK_BPX_API_KEY` to a
   random local string: `openssl rand -hex 16`.
3. `stat -c %a .env.bpx` must print `600`; the service refuses anything else.
4. The key never leaves the VM: no copy to a laptop, no paste into chat, never
   into git. `.env.*` is gitignored except `.env.example.*`.

Rotation: create the new key, edit `.env.bpx`, `sudo systemctl restart
pk-bpx-watchdog pk-bpx`, run `preflight`, then delete the old key on Backpack.

## 3. Preflight (read-only)

```bash
./target/release/pk-bpx --profile bpx preflight
```

It reads status, markets, balances, open orders, recent fills and the account.
It prints fee and tier fields and checks that the key matches the secret. It
never calls a withdrawal route. No read-only route that exposes key
permissions is known yet, so preflight reports `withdrawal_permission:
unknown`: confirm in the Backpack key UI that the key cannot withdraw.
Record the results in VERIFIED.md (#3, #10, #11).

## 4. G0: netprobe (24 h, in two availability zones)

```bash
nohup ./target/release/pk-bpx --profile bpx netprobe --minutes 1440 \
  --out research/data/bpx-netprobe > logs/netprobe.out 2>&1 &
```

The JSON gives warm HTTP/2 RTT p50/p99 per path (`/api/v1/status`, `/ping`,
`/time`), cold DNS/TCP/TLS, WS handshakes, CloudFront POP and cache headers
over time, and the Azure IMDS zone and VM size. Run it on a second VM in
another zone at the same time. G0: Backpack warm p50 ≤ 10 ms and p99 ≤ 40 ms.
If no Azure zone passes, the host moves to AWS apne1.

## 5. Units

```bash
sudo systemctl enable --now pk-bpx-watchdog pk-bpx
systemctl status pk-bpx pk-bpx-watchdog
journalctl -u pk-bpx -f
curl -s 127.0.0.1:8058/health/ready
```

`pk-bpx.service` refuses to start unless `.env.bpx` is mode 600 and
`chronyc waitsync 10 0.1` passes. Failures page through
`pk-unit-alert-bpx@`. A restart is safe: shutdown cancels all orders and
writes the ledger, and start reconciles with the venue.

## 6. S0 soak (M2, 72 h, shadow)

With the units running in shadow, check:
- The page (`/`, Books table): every market `Synced`. Gaps resolve within seconds (`book.gaps`
  grows while `state` returns to Synced). The lead-lag panel fills in.
- Tape: `ls data/tape-bpx/$(date -u +%Y%m%d)/` grows hourly. A replay must
  read it: `./target/release/pk-bpx --profile bpx replay --tape data/tape-bpx --from $(date -u +%Y%m%d)`.
- `counters.l1_agree` keeps rising and `book_state` records with
  `reason: "bookTicker mismatch"` stay rare (VERIFIED.md 4b).

## 7. probe-orders (M6, real orders)

```bash
./target/release/pk-bpx --profile bpx probe-orders --confirm --n 20 --symbol SOL_USDC
```

This places 20 minimum-size post-only bids far below the touch and cancels
each one. It records the REST ack, the WS `orderAccepted` and the cancel
latency to `research/data/bpx-probe/`. Set `PK_BPX_PAPER_RTT_MS` to the
measured p50 before the M8 soak. Also record VERIFIED.md #6 and #12 here
(send one crossing post-only by hand if needed).

## 8. Watchdog drill (shadow, then once live at minimum size)

1. Leave one probe order resting (`probe-orders --confirm --n 1` and stop it
   before it cancels, or place one by hand on the website).
2. `touch data/state-bpx/live.flag` (the live service creates it itself).
3. `sudo kill -9 $(pgrep -x pk-bpx)`.
4. Within 4 s the watchdog log shows `watchdog_fired` and
   `watchdog_cancel_done open_left=0`. `data/KILL.bpx` exists,
   `data/state-bpx/watchdog_fired.json` is written, and the website shows no
   open orders.
5. Clean up: remove the flag if you created it, then do the ack (§10).

Other drills (spec 18.4): block Backpack for 10 s
(`sudo iptables -I OUTPUT -d <ws ip> -j DROP`, then `-D`), stop Binance
(same), inject a clock offset, fill `data/` (journal failure must halt), and
send SIGTERM during an in-flight batch.

## 9. Shadow soak and reports (M8)

M7 first: freeze PREREG.md in its own commit. Then run 7 days of shadow.

```bash
sudo systemd-run --scope -p MemoryMax=768M -p CPUQuota=50% --uid=backpack \
  nice ./target/release/pk-bpx report --journal data/state-bpx/journal --days 7 --fee-bps <expected maker bps> > report.json
```

Always run analysis on the host inside a memory-capped scope. The VM has
3.8 GB and no swap headroom: on 2026-12-05 an uncapped report (which then
loaded every journal record into memory) hung the VM, the engine and the
tunnel until a restart. The report now streams the journal.

The output has per-day fills, markouts, net at the fee, PostOnlyTaker rate,
429s, lost orders and halts; the fee-tier viability table; and the G2/G4
checks. G1 gaps and crossed time come from the `book_state` journal records
and the status page. Attach the JSON to the PR; a person makes the go/no-go.

## 10. Kill, ack, flatten

- **Kill:** `touch data/KILL.bpx`, or
  `curl -XPOST -H "X-API-Key: $KEY" 127.0.0.1:8058/v1/bpx/kill`. The engine
  latches a halt and cancels everything within 250 ms. The latch persists
  across restarts.
- **Ack:** `curl -XPOST -H "X-API-Key: $KEY" 127.0.0.1:8058/v1/bpx/kill/ack`.
  This removes the kill file and clears the latch. A latch whose cause
  persists (loss limit, clock) latches again on the next check.
- **Flatten:** `curl -XPOST … /v1/bpx/flatten` stops quoting and unwinds
  inventory to target in capped IOC chunks. Offline:
  `pk-bpx --profile bpx flatten --confirm --max-slip-bps 20` (needs
  `PK_BPX_TARGET_BASE_<A>`).
- **Cancel everything now, service down:**
  `pk-bpx --profile bpx cancel-all --confirm`.
- Telegram: alerts only. Telegram `/kill_bpx` and `/ack_bpx` are not built,
  because pk-svc alerts are send-only; use the kill file or the API.

## 11. Going live (M9; only after G2 passed and a person decided)

1. `.env.bpx`: `PK_BPX_MODE=live`, `PK_BPX_LIVE_CONFIRM=yes`,
   `PK_BPX_MAKER_LIVE_CONFIRM=yes`, `PK_BPX_QUOTE_USD=100`,
   `PK_BPX_MAX_INV_USD_<A>=1000`. Leave `PK_BPX_TAKER_LIVE_CONFIRM=no`.
   Edit these by hand on the host only, never in git.
2. `sudo systemctl restart pk-bpx-watchdog pk-bpx`. The start sequence:
   clock gate, markets, fees, balances, refusal on foreign open orders,
   cancel-all, private stream up, then the first reconcile. Only then does it
   quote.
3. Disable: set `PK_BPX_MODE=shadow` and restart. Shutdown cancels all
   orders.

## Logs and files

| What | Where |
|---|---|
| service log | `journalctl -u pk-bpx`, `logs/pk-bpx.jsonl` |
| watchdog | `journalctl -u pk-bpx-watchdog` |
| journal (orders, fills, markouts, guards, daily) | `data/state-bpx/journal/<day>.jsonl` |
| ledger, risk latch, client-id counter, heartbeat, live.flag | `data/state-bpx/` |
| tape (raw frames, zstd, hourly) | `data/tape-bpx/<day>/` |
| netprobe and probe output | `research/data/bpx-netprobe/`, `research/data/bpx-probe/` |

Tape size: `du -sh data/tape-bpx/*`. Compress or move days older than 14 off
the host, and keep the days a PREREG replay needs.

## Reading the status page

Markets: fair (F), basis, σ, the Backpack touch, the half-spread h, our
quotes, inventory x, and why a side is blocked. Ledger: P&L at fair and at
the Backpack mid, fees, volume. Viability: net bps per maker fill at each fee
tier; this table decides whether fees kill the strategy. Risk: budget
headroom, 429s, PostOnlyTaker expiries, lost orders, measured RTT. Taker:
shadow signals and their net. Lead–lag: who moves first, and by how much.
