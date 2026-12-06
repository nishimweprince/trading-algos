# pk-endgame

In the last minute of a Polymarket 15-minute Up/Down window, most of the
number it settles on is already printed. Polymarket resolves Up when the mean
of the Chainlink prices in the 60 s before the close is at least the mean of
those in the 60 s before the open (RESULTS.md: 99.7% of 24,321 windows). Since
epoch 4 the bot tracks those averages on exchange spot (Coinbase, Binance
fallback), not on Chainlink. With 40 of those 60 seconds printed, only 20 are uncertain. This process prices
what is left and buys the side the book still underprices.

PLAN 4.3 tested this fair value and found it lost, but its scan stopped 60 s
before the close (`EARLY..=900 − LATE`, `LATE = 60`), so the endgame itself
was never tested. This is that test, forward and on live data.

## The rule (epoch 2, PREREG.md)

| | Default (`PK_EG_*`) |
|---|---|
| Window open average K: price seconds `[open − 60, open − 1]`, ≥ 45 of 60 seen | `MIN_OPEN_TICKS` |
| Fair P(Up): seen seconds of the closing average plus a driftless walk for the rest (model.rs); sd ×1.5 while more than 30 s remain | `SIGMA_WINDOW_S` 300, `SD_FLOOR`, `SD_MULT_EARLY`, `SD_MULT_FROM_S` |
| Entries from 60 s to 2 s before the close, newest tick ≤ 3 s old | `ENTRY_FROM_S`, `ENTRY_UNTIL_S`, `MAX_TICK_AGE_MS` |
| Buy the side with P − ask − taker fee between 4¢ and 12¢, ask within 0.05–0.70 | `MIN_EDGE`, `MAX_EDGE`, `MIN_PX`, `MAX_PX` |
| Kalshi agrees: its mid for the same side − ask − fee ≥ 0, book ≤ 3 s old, spread ≤ 0.05 | `KALSHI_FILTER`, `KALSHI_MIN_MARGIN`, `KALSHI_MAX_AGE_MS`, `KALSHI_MAX_SPREAD` |
| FAK at ask + 0.01, never past the price leaving 0.02 of edge | `LIMIT_OFFSET`, `MIN_NET_EDGE` |
| 10 shares, one entry per window and coin | `SHARES`, `MAX_ENTRIES_PER_WINDOW` |
| Open cost ≤ $50; realised −$15 today halts until the next UTC day or `ACK` | `MAX_OPEN_COST_USD`, `DAILY_LOSS_USD` |

Epoch 1 (the first 16 h) used edges ≥ 4¢ with no cap, asks to 0.97, no
Kalshi, ≥ 55 opening ticks: 57 settled, +2.42¢/share, t 0.42. Why each rule
changed is in PREREG.md. The page and `eg_review.py --epoch N` read one
epoch at a time.

The fee is each market's own (Gamma `feeSchedule`): BTC 0.05, the others 0.01
as of 2026-11-24.

## Epoch 3: feed hygiene (2026-11-26)

The 11-26 review found no edge: on 12,640 paired seconds, Polymarket's own Up mid had a
lower Brier score than the model, the spot-adjusted model and Kalshi in every
seconds-left band. Epoch 2 lost −20.6¢/share (t −4.2). Epoch 3 changes no rule; it makes
the data trustworthy:

- **Paper halts are record-only.** In paper a daily-loss breach is journaled
  (`eg_halt.record_only`) and entries continue; it gated 455 of 672 closes in a day.
  Live always enforces it (`PK_EG_ENFORCE_HALT`, default yes in live, no in paper).
- **No decisions on frozen books.** Gates `poly_silent` (no Polymarket frame for
  `PK_EG_MAX_POLY_SILENCE_MS`, 2 s; the socket's own silence check takes 30 s) and
  `stale_book` (the side's book unchanged for `PK_EG_MAX_BOOK_AGE_MS`, 10 s). A reconnect
  still waits for a new snapshot. `eg_decision` carries `book_age_ms`, `poly_silence_ms`
  and `trigger`.
- **Readers never wait on the engine.** Polymarket, Kalshi and spot frames are queued by
  their socket readers and applied in batches by one task (Polymarket closed us 33 times
  a day with 1013 "slow consumer").
- **Evaluated on arrival.** A book change (`trigger` "book") or a spot frame
  ("spot") evaluates its asset at once; the 100 ms clock ("tick") remains.
- **Outages journaled.** `eg_feed` records each Polymarket, Kalshi and spot
  reconnect or error, so affected windows can be left out of scoring.
- **Contabo host.** The unit ran at `Nice=10` with `CPUQuota=100%` beside Wine/MT5; a
  drop-in (`/etc/systemd/system/pk-endgame.service.d/priority.conf`) sets `Nice=0` and
  removes the quota.

## Feeds

- **Price (epoch 4)**: exchange spot, one point per coin per second. The
  Coinbase `ticker` mid when ≤ 3 s old, else the Binance `bookTicker` mid
  scaled by a running Coinbase/Binance ratio (EWMA, updated while both are
  fresh; Binance quotes USDT, ~10 bp above). A second with no frame for the
  coin carries its last quote (Coinbase's `ticker` speaks only on trades, so
  quiet coins went whole seconds without one), for at most 60 s and only while
  that venue is still sending frames; otherwise the price goes stale.
  `PK_EG_SPOT=yes` is required.
  No Chainlink feed is used: the public RTDS topic stopped on 2026-11-30
  13:49Z and its PolyBolt successor needs a Chainlink Data Streams key.
  Polymarket still settles on Chainlink, so `eg_resolution.agree` (our spot
  averages vs Polymarket's outcome) measures the basis risk; the page shows it.
- **Books**: the CLOB market channel, through `pk-feeds`.
- **Kalshi**: the authenticated `orderbook_delta` channel (read-only key,
  `pk-feeds`' Kalshi socket with sequence-gap resync) on each window's
  `KX<ASSET>15M` market. Kalshi settles on CF Benchmarks' BRTI with the same
  60 s averages, so it is a fast, informed second opinion, not the fair value.
- **Spot mids**: each `eg_sec` line and decision carries both venues' mids,
  the venue in use (`price_src`) and the ratio.
- **Windows and outcomes**: Gamma, and Kalshi's market result for the hedge
  leg. Positions settle on Polymarket's own outcome; ours is journaled beside
  it (`eg_resolution.agree`).

The process must be up at a window's open to trade that window (it needs the
opening average). Polymarket publishes `eventMetadata.priceToBeat` only after
the close.

## Paper and live

- **Paper (default).** An entry fills `PK_EG_PAPER_LATENCY_MS` (250) after the
  decision against the book as it is then, so makers that reprice in the
  meantime are counted. The instant fill is journaled beside it.
- **Live.** `PK_EG_MODE=live` and `PK_EG_LIVE_CONFIRM=yes`, plus a wallet.
  Orders are FAK buys through the trader's `LiveExec`; settled winners are
  redeemed through the relayer (deposit wallet) or on-chain (EOA). Give it a
  wallet of its own, not pkm's.

**Gate before live:** ≥ 150 settled positions over ≥ 3 days including US
hours; net ¢/share > 0 with t ≥ 2 (window-clustered); TWAP agreement ≥ 99%;
calibration within a few points in the bands that trade.

## Run

```sh
cargo build --release -p pk-endgame
cp crates/pk-endgame/endgame.example.env /etc/pk-endgame.env   # chmod 600
target/release/pk-endgame --env /etc/pk-endgame.env run
python3 crates/pk-endgame/eg_review.py data/state/endgame/journal
```

As a service on the Dublin host: `crates/pk-endgame/pk-endgame.service`
(user `poly`, cores 0-1, off pkm's hot cores).

| | |
|---|---|
| `touch data/state/endgame/KILL` | no new entries (remove to resume) |
| `touch data/state/endgame/ACK` | clear today's loss halt and any Kalshi-lead halt |
| `pk-endgame --env FILE check` | live settings: authenticate and read the cash, send nothing |

## Monitoring page

`http://127.0.0.1:8095/` (`PK_EG_UI_ADDR`), behind HTTP Basic auth with
`PK_EG_UI_TOKEN` as the password. It shows the P&L after fees (hero number
and cumulative chart), progress against each go-live condition, results by
coin, by seconds before the close and by model probability (calibration),
why windows did not trade, feed health, and the latest decisions. It
refreshes every 10 s. `GET /api/summary` is the same data as JSON; `/health`
needs no password.

The summary is rebuilt from the journal at start (skipping `eg_sec`), so a
restart loses nothing.

## The Contabo dry run (France: paper only)

Polymarket blocks opening positions from France (`/api/geoblock` answers
`"blocked": true` for the VM), and live mode checks that answer and refuses
to start there. Paper sends nothing, so it runs there until the dedicated VM
exists.

| | |
|---|---|
| Unit | `pk-endgame.contabo.service` → `/etc/systemd/system/pk-endgame.service`, user `pkeg`, nice 10, one core, 512 MB |
| Binary | `/opt/pk-endgame/bin/pk-endgame` |
| Settings | `/etc/pk-endgame.env` (paper, no wallet keys) |
| State and journal | `/opt/pk-endgame/data/state/endgame` |
| Page | `127.0.0.1:8095`, password in `/etc/pk-endgame.env` (`PK_EG_UI_TOKEN`) |

Moving to the dedicated VM: copy `data/state/endgame` across and the run
continues where it stopped.

## Journal (`data/state/endgame/journal/YYYY-MM-DD.jsonl`)

| Record | |
|---|---|
| `eg_window` | a window found on Gamma, with its tokens and fee |
| `eg_sec` | each second of the last 90: the model and both books |
| `eg_decision` | an entry, with everything it saw |
| `eg_fill`, `eg_no_fill` | what the order got (`held_ms`, `instant_*`) |
| `eg_close` | K, the closing TWAP, our outcome, the last gate, the best edge seen |
| `eg_resolution` | Polymarket's outcome against ours |
| `eg_settle` | a position's P&L |
| `eg_halt`, `eg_ack`, `eg_kill`, `eg_redeem`, `eg_status` | risk and housekeeping |

## The weekly re-fit

`eg_refit.py <state>/journal --days 7 --out <state>/refit.json` fits the sd
multiplier per seconds-left band from `eg_sec` and writes what it finds; the
page shows it. On the VM it runs Mondays (`pk-endgame-refit.timer`). It only
reports: adopting a new multiplier starts a new epoch.

`eg_sec` is a forward tape of the closing stretch: thresholds can be re-scored
from it later without a new run.

## Shadow rules (epoch 3, PREREG)

`edge9` (9¢ minimum edge), `fav40` (asks ≥ 0.40), `sd11` (early sd ×1.1) and
`spread10` (bid–ask ≤ 10¢) are the traded rule with one setting changed. They
fire once per coin-window, fill on paper 250 ms later, and settle on
Polymarket (`eg_shadow_decision`, `eg_shadow_fill` / `eg_shadow_no_fill`,
`eg_shadow_settle`), never traded and never in open cost, P&L or halts. The
page's "Shadow rules" table sets each beside the traded rule.

## Kalshi hedge in the paper P&L (epoch 4, PREREG)

- Each paper fill of the endgame rule and the four shadow rules buys the
  opposite side on Kalshi's book at the fill (an Up position takes Yes bids as
  No at 1 − bid), level by level while each share locks ≥ 1¢ after both fees
  (Kalshi 0.07·p(1 − p), rounded up to the cent). `eg_fill` /
  `eg_shadow_fill` carry `hedge` (got, usd, fee, lock).
- P&L = Polymarket leg + Kalshi leg; the Kalshi leg settles on Kalshi's own
  result. A hedged window waits up to 30 min after the close for it, then
  settles on Polymarket's (`kalshi_fallback`). `eg_settle` carries `pnl_pm`,
  `k_pnl`, `kalshi_outcome`, `hedged_shares`; open cost and the daily halt
  include the Kalshi leg. The page shows hedged and Polymarket-only P&L.
- Paper only: there is no Kalshi order path, so `PK_EG_MODE=live` refuses
  `PK_EG_HEDGE=yes`. Needs the Kalshi key (read-only is enough). `kg` is not
  hedged (its P&L is exit-based). `PK_EG_HEDGE=no` restores unhedged P&L.

## Sizing and Kalshi-hedge study (epoch 4, PREREG)

Beside every strategy (endgame, the four shadows, `kg`), never traded:

- **Sizing.** The nine rules of the Polymarket US sizing study (`pk_core::hedge`):
  `flat`, `tiers`, `kelly_q` (¼), `kelly_t` (1/10), `kelly_s` (⅛, shrunk 0.5),
  `kelly_c` (Kalshi's near side, the gap halving per 10 s of book age),
  `kelly_cal` (β fit on this strategy's settled positions), `usd_flat` ($5),
  `usd_tiers` ($5 × 1/2/3). Bankroll $1,000; Kelly caps $50 a trade / $100 a
  window, the rest 2% / 5%. Each size walks the Polymarket book at the paper
  fill (250 ms) up to the strategy's limit.
- **Kalshi hedge.** Each rule's fill bought on Kalshi's opposite side (an Up
  position takes Yes bids as No at 1 − bid) while each share locks ≥ 1¢ after
  both fees, priced on Kalshi's book **at the decision** and **at the fill**.
  The Kalshi leg settles on Kalshi's own result (`kalshi_outcome`).
- **Journal:** `st_fill` (both Kalshi books, each rule's fill and both
  hedges with their lock per share) and `st_settle` (each rule's P&L
  unhedged and hedged both ways). Page section "Sizing rules and Kalshi
  hedge", one strategy at a time.
- `PK_EG_STUDY=no` turns it off; knobs `PK_EG_BANKROLL_USD`, `PK_EG_KELLY_*`,
  `PK_EG_STAKE_USD`, `PK_EG_*_RISK_FRAC`, `PK_EG_KALSHI_FEE`,
  `PK_EG_HEDGE_MIN_LOCK`, `PK_EG_CONS_AGE_HALF_MS`, `PK_EG_CAL_PRIOR_N`.

## Kalshi-lead rule (`kg`, PREREG KG-1)

The Polymarket US pattern on Polymarket: from 60 s after the open to 60 s
before the close, on every Kalshi or Polymarket book change, buy the side 5–15¢
under Kalshi's mid for the same window after the fee, once per coin-window, 10
shares on paper; sell it into the bids 2 s after the fill. Holding to
settlement and exits at 1, 5 and 10 s are scored on the same fills. Its own
positions and P&L (`kg_decision`, `kg_fill` / `kg_no_fill`, `kg_exit`,
`kg_settle`; `kg_gate` in `eg_close`), never the endgame rule's, and paper
even in live mode. `PK_EG_KG=no` turns it off; it needs the Kalshi key.
The page's "Kalshi lead" section shows it.

### Live Kalshi lead (`PK_EG_KG_LIVE=yes`, epochs 6 and 7)

Real FAK buys on Polymarket (`PK_EG_KG_LIVE_CONFIRM=yes`, a wallet, IE via
`PK_EG_GEO_ALLOW`); everything else stays paper. After each fill, either:

- **epoch 6** (`PK_EG_KG_HEDGE=yes`, the default): an IOC hedge on Kalshi
  (needs `KALSHI_TRADE_KEY_ID` / `KALSHI_TRADE_KEY_PATH`), held to settlement;
- **epoch 7** (`PK_EG_KG_HEDGE=no`, `PK_EG_KG_LIVE_EXIT=yes`): a real FAK sell
  `PK_EG_KG_EXIT_MS` after the fill, `PK_EG_KG_EXIT_TICKS` under the best bid,
  never under the entry less `PK_EG_KG_EXIT_MAX_LOSS`, retried for
  `PK_EG_KG_EXIT_RETRY_MS` while the shares are not credited yet; what stays
  unsold is held to settlement. Journal: `kg_live_exit_sent`, `kg_live_exit`
  (`slip` = live exit average − paper exit average on the same fill).

`PK_EG_KG_ASSETS` limits the coins the rule trades. `PK_EG_KG_TRADE_USD`
caps a trade (both legs when hedged), `PK_EG_KG_MAX_OPEN_COST_USD` the open
cost, `PK_EG_KG_DAY_LOSS_USD` the day's realized loss. `pk-endgame --env FILE
check-kg` checks the wallet without sending an order; `go-live-epoch7.sh` is
the epoch 7 switch on the Dublin VM.


## Simulated order path (`PK_EG_EXEC=sim`, epoch 5, Dublin)

A paper mode that uses the real wallet. Every decision's FAK buy is signed
(never sent; `eg_sign`). Post-only probe orders that cannot fill (30 ticks
under the bid, minimum size, ≤ `PK_EG_PROBE_MAX_USD`, cancelled at once,
through pk-exec's `probe_spec` guard; `eg_probe`) time the round trip.

Paper fills land at decision + sign p50 + round-trip p50 +
`PK_EG_TAKER_HOLD_MS` (the venue's taker hold, which probes can't measure),
checked every 5 ms. Kalshi-lead decisions are also filled at the fixed
`PK_EG_PAPER_LATENCY_MS` (`kg_ref_fill`). `PK_EG_KG_SIZE` picks the
Kalshi-lead traded size from the study's rules (default `flat`).

The geoblock is checked at start and every 10 minutes (`eg_geoblock`).
`PK_EG_GEO_ALLOW` lists countries whose flag is the website's only (IE).
`pk-endgame --env FILE check` signs three orders and runs one probe.

| Setting | Default | |
|---|---|---|
| `PK_EG_EXEC` | `paper` | `sim` needs `POLY_PRIVATE_KEY` (+ `POLY_FUNDER` unless an EOA) |
| `PK_EG_TAKER_HOLD_MS` | 200 | |
| `PK_EG_PROBE_EVERY_S` | 15 | 0 = no probes |
| `PK_EG_PROBE_MAX_USD` | 1.0 | at most 3 |
| `PK_EG_PROBE_BACK_TICKS` | 30 | at least 10 |
| `PK_EG_GEO_ALLOW` | `IE` | |
| `PK_EG_KG_SIZE` | `flat` | any of the nine study rules |

The page's "Order path (simulation)" section shows the components and the
probe counts. Probe fills must stay 0.
