# pk-bpx: verified venue facts

The spec's **[VERIFY]** list (§20) and what has been checked, how, and when.
Code that depends on an open item fails closed. Update this file whenever a
check runs on the Azure host. "Laptop" means a 1–3 minute smoke run from a
laptop in Nairobi on public data only. Its latencies mean nothing; its
protocol facts do.

| # | Item | Status | Evidence | Code consequence |
|---|---|---|---|---|
| 1 | Backpack origin region / CDN | **partly verified (laptop, 2026-12-03)** | `api.backpack.exchange` is CloudFront (`via: … cloudfront.net`, `x-amz-cf-pop: NBO50-P2` from Nairobi, addresses 3.164.195.x). `ws.backpack.exchange` resolves straight to AWS ap-northeast-1 EC2 ranges (13.192.x, 52.68.x, 18.182.x, 35.73.x, 16.76.x), the same as `stream.binance.com`. Points to the matching engine being in AWS Tokyo. **Still to do:** the 24 h netprobe from Azure Japan East (G0), plus a CloudFront POP check from there | Azure Japan East is the right metro. Cross-cloud transit (Azure → AWS apne1) is the G0 risk, so probe more than one Azure AZ |
| 2 | MM rebates apply to spot | open | ask Backpack support | the viability table shows mm1–mm5 rows; nothing assumes them |
| 3 | Spot fee tier from `accountQuery` | open (needs the key) | `preflight` prints every fee/tier field it finds | fees default to tier 1 (8/10 bps) unless the account or `PK_BPX_FEE_*` says otherwise |
| 4 | Depth snapshot path and bridging rule | **verified (laptop)** | `GET /api/v1/depth?symbol=` returns `lastUpdateId`, `bids`, `asks`, µs `timestamp`. Not cached: `cache-control: private, no-store`, `x-cache: Miss`, `lastUpdateId` advances between calls. 120+ snapshots bridged with `U <= lastUpdateId+1 <= u` over the buffered diffs, with no "snapshot older than buffer" | rule kept as coded |
| 4b | bookTicker vs depth sequence | **verified (laptop)** | bookTicker `u` is on the depth `u` sequence (tick u − depth u: p10 −1, p50 +1, p90 +2 over 3,976 ticks). bookTicker can stall seconds behind depth (episodes with tick u 900–5,200 behind) | the L1 cross-check compares a ticker only with the book at the same `u` (spec 6.5). Comparing against the current book caused a resync every ~3 s |
| 5 | Cheap uncached warm route | **verified (laptop)** | `/api/v1/status` and `/api/v1/ping` answer through CloudFront with `x-cache: Miss` | `PK_BPX_WARM_PATH=/api/v1/status` |
| 6 | Crossing post-only order → `orderExpired` with `PostOnlyTaker` | open (needs `probe-orders`) | — | modelled in the shadow venue; the state machine handles both expired and rejected |
| 7 | Amend endpoint | open | — | v1 uses cancel + new |
| 8 | Cancel-on-disconnect | open; not found in docs | — | our own dead-man: in-process private-stream grace + `pk-bpx-watchdog` |
| 9 | WS ping cadence, lifetime, deflate | **partly verified (laptop)** | stock tokio-tungstenite connects and subscribes with no permessage-deflate. The public socket was reset ("Connection reset without closing handshake") twice in ~3 min from Nairobi; reconnect + resnapshot handled it | silence timeout, reconnect, and resnapshot on reconnect are in place. Measure the reset rate from Azure |
| 10 | Fee asset on spot buys | open (needs fills) | — | the ledger handles either (`fee_symbol` base or quote) |
| 11 | Trade-only key without withdrawal | open (needs the key) | `preflight` reads only; it never calls a withdrawal route | create the key without withdrawal permission |
| 12 | `X-Window` 1000 ms on `orderExecute` | open (needs `probe-orders`) | — | `PK_BPX_ORDER_WINDOW_MS=1000`; a timestamp/window rejection latches a halt |
| 13 | User Agreement on automated MM | open | read the agreement | — |
| 14 | Withdrawal limit at the KYC level | open | — | — |
| 15 | Binance eligibility (M12 only) | n/a for v1 | — | — |

## Laptop smoke run, 2026-12-03 (public data, no key)

- `netprobe --minutes 1`: completed. Warm REST p50 ~330–350 ms (Nairobi; meaningless for G0). The JSON format is what G0 reads.
- Shadow `run`, 3 × ~3 min: books for SOL/BTC/ETH synced, fair, basis and lead-lag ran, shadow quotes and fills appeared, and the `/bpx` page served. SIGTERM ran the shutdown sequence.
- Found and fixed: (a) the bookTicker cross-check (row 4b). After the fix, a replay of the 4-minute tape counted 45,946 same-`u` agreements and no mismatch resyncs. (b) A snapshot that arrived after its book had re-synced rewound the book and faked a sequence gap; it is now ignored. (c) A REST place timeout journaled the order without marking it Unknown.
- `replay` on that real tape (1.06M lines) gave the same state hash twice.
