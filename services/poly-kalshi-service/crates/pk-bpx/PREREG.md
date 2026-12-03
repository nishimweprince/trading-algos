# pk-bpx pre-registration (DRAFT, not frozen)

**Status: draft.** Milestone M7 freezes this file in its own commit before the
7-day shadow soak (M8) starts. After that commit, thresholds change only in a
new, dated section that names the run it applies to, never in place. The
numbers below are spec §15 v1.0, adapted for the Azure Japan East host.

## What is being tested

Can a post-only maker on Backpack spot (SOL, BTC, ETH against USDC), quoting
around a fair value from Binance spot, earn more than its fees and adverse
selection at the fee tier the account will actually pay? A secondary question:
can a taker that hits stale Backpack quotes after a Binance move survive the
100 ms speed bump and the taker fee? The expected answer to the second is no.

## Fixed definitions

- **F (fair):** microprice of Binance `<A>USDT` ÷ USDC/USDT, times exp(basis
  EWMA, half-life 120 s, warm-up 300 s). Parameters as committed in
  `.env.example.bpx` at the freeze commit. The run's `config_hash` is
  journaled at start and must equal the frozen one.
- **Net bps per fill:** 30 s markout of the fill against F, signed so that
  positive means good for us, minus the fee in bps at the **expected tier**.
  `pk-bpx report` computes it: `maker.net_bps_at_fee_30s`, with `--fee-bps` at
  the expected tier.
- **Daily net P&L:** Σ notional × 30 s markout − notional × fee, per UTC day,
  from the journal (`days[].net_usd_at_fee_30s`).
- **h:** quoted half-spread in bps, from the maker `decision` records.
- **Placements:** maker orders sent. **PostOnlyTaker rate** = PostOnlyTaker
  expiries ÷ placements.
- **Taker opportunity:** a `taker_signal` scored at 5 s
  (`shadow_result.net_bps_5s`), after taker fee, speed bump and sweep slippage.
- **Expected fee tier:** what `preflight` reads from `accountQuery` at the
  freeze, written here at M7: `maker = __ bps, taker = __ bps (source: __)`.

## Gates

| Gate | Pass criteria (all must hold) | Decides |
|---|---|---|
| **G0 Venue & latency** | From the chosen Azure Japan East zone, over 24 h of `pk-bpx netprobe`: Backpack warm REST p50 ≤ 10 ms and p99 ≤ 40 ms; signed post-only ack (REST, from `probe-orders`) p50 ≤ 15 ms; Binance bookTicker → engine p50 ≤ 5 ms. Backpack origin region identified (VERIFIED.md #1). **Azure addition:** run the 24 h probe in at least two availability zones and pick the zone with the lower Backpack p99; record the cross-cloud (Azure → AWS apne1) RTT for both venues | host zone; if no Azure zone meets the thresholds, move to AWS apne1 |
| **G1 Data** | 7 days of S0 spanning US and Asia hours; zero unresolved book gaps (every Gap followed by a Synced snapshot within 5 s); crossed-book time < 0.01%; lead-lag panel: Binance leads Backpack on ≥ 70% of ≥ 3 bp moves, with p50 lag ≥ 30 ms | whether to run the maker shadow at all |
| **G2 Maker shadow** | ≥ 7 days and ≥ 1,000 simulated fills across symbols; at the expected tier: net bps per fill ≥ +0.5; daily net P&L > 0 on ≥ 5 of 7 days; mean 5 s markout vs F ≥ −h/2; PostOnlyTaker rate < 2% of placements; request-budget headroom never < 20% | maker live at minimum size |
| **G3 Maker small live** | 14 days at `PK_BPX_QUOTE_USD ≤ 100` and `PK_BPX_MAX_INV_USD_<A> ≤ 1000`: live 5 s markouts within 30% of shadow over the same period; zero `lost` orders; zero unexplained reconcile adjustments; no watchdog fire except drills; no 429 latch | scaling to default sizes |
| **G4 Taker** | ≥ 300 shadow taker opportunities over ≥ 7 days; mean net P&L per opportunity > 0 after taker fee, speed bump and slippage, with the 95% CI lower bound > 0 | taker live (expected: fail) |

Failing a gate stops the line. A fail is not retuned and rerun against the
same gate: a new hypothesis needs a new dated section here first.

## Known simulation limits (stated before the data)

- Shadow fills are queue-aware but optimistic: simulated orders are not in the
  real book and cannot change prints (`sim_optimism` on the status page).
  `PK_BPX_SIM_CANCEL_AHEAD=0.5` assumes half of the cancels happen ahead of us.
- The shadow round trip is `PK_BPX_PAPER_RTT_MS` until `probe-orders` measures
  the real one. Set it from the probe's p50 before M8 starts and record the
  value here.
- G3 exists because shadow edge does not transfer one-for-one to live.

## Evidence to attach at M8

`pk-bpx report --journal data/state-bpx/journal --days 7 --fee-bps <tier>`
(JSON), the G0 netprobe JSON from each zone, `replay` state hashes for two
tape days, and the start record's `config_hash`.
