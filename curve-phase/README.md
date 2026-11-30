# Curve-Phase Momentum replay

Standalone Rust command-line backtester for SOL-paired Pump.fun launches. The Python adapter converts pumpdata.fun Parquet files into a deterministic, slot-ordered tape. The Rust executable takes the tape and writes a fill ledger.

## Reproduce the October 15, 2026 study

Download the four trade shards from `data/` and the Parquet file from each of `events/`, `launches/` and `graduations/`, plus `receipt.json`, into a single local directory. Keep the original filenames. The archive is about 1.5 GB. The normalized tape needs about another 1.2 GB. [pumpdata.fun sample, CC BY 4.0](https://huggingface.co/datasets/pumpdatafun/pump-fun-trades-sample)

From this directory, with Rust 1.88+ and Python 3:

```sh
python3 -m venv .venv
.venv/bin/pip install duckdb==1.5.5
.venv/bin/python prepare.py /path/to/archive /path/to/replay.tsv
cargo build --release --locked
.venv/bin/python study.py target/release/curve-phase /path/to/replay.tsv /path/to/new-study
```

Use `target/release/curve-phase --help` for a single replay. The study tests entries between 12:00 and 23:50 UTC. The 10-minute tail is available to settle positions. The adapter verifies all 42,230,410 trade rows against the archive receipt and replays 3,796,661 curve rows and 3,068,628 canonical pool rows for the SOL launch cohort. Each scenario starts with 20 SOL. The start and stop bounds can be changed, including for rolling validation across multiple normalized days. For multi-day data, place consistently named day files in one directory and use an archive scope that matches any supplied receipt.

## Strategy modes

- `a` runs the specified A entry filters given causal, enriched features and a frozen out-of-sample model score. For this mode, append the six fields below to each row. The bundle cutoff defaults to 0.25 and can be set with `--max-bundle-score`; the paper leaves it unspecified.
- `a-proxy` fits a regularized logistic model using each mint’s first qualifying training observation. Labels indicate whether the mint reaches 95% in the next 600 seconds. Training labels finish before the holdout and holdout mints launch after the cutoff. Inputs are progress, net flow, acceleration, buyer breadth and trade-derived concentration. The archive lacks wallet funding and transfer data required for full A. This mode uses direct creator trade history and omits fresh-wallet and bundle gates.
- `b` enters at 90% or higher subject to positive 30-second SOL flow and a projected graduation time under 60 seconds. It starts the 40% and 30% take-profit ladder only in the canonical pool. Curve stall, price stops, flow reversal and creator or large-holder exits can close the position earlier.
- `b-progress` drops B’s flow and projected-time filters for comparison. The study also tests a 25-buyer gate on B using `--b-min-buyers 25`.

The engine uses real SOL for progress and checks the curve’s implied end against the configured standard SOL curve before signaling. This study uses 85.00536 SOL and 279.9 trillion virtual base units at completion, calibrated from standard completions in the archive. Signals are limited to one entry attempt per mint. Entry sizing uses 0.5% of current marked equity, a 0.2 SOL cap, a 150 bps impact cap, five concurrent positions, and a 2 SOL exposure limit. A 1 SOL drawdown from UTC day-opening equity locks new entries.

## Tape and ledger

The headerless TSV columns are, in order:

```text
unix_s slot tx_index instruction_seq mint_id wallet_id creator_id side
sol_lamports token_units pricing_quote pricing_base real_quote real_base
is_pool supply migration_unix_s launch_unix_s
```

Use tab separators. Side is +1 for buys, -1 for sells, and 0 for a reserve update. Numeric token quantities are in base units and `is_pool` is `true` or `false`. A zero creator or migration time indicates missing data. Rows are unique and sorted by slot, transaction index, instruction sequence and mint ID. The adapter emits a separate mint-ID mapping beside the tape.

For `a`, append point-in-time values for `fresh_buy_share`, `top10_supply_share`, `bundle_score`, `creator_initial_fraction_sold`, `model_probability` and `creator_or_top10_exit_trigger`. The five fractions/scores use 0–1 and the trigger is a Boolean. Use historical funding and transfer data for these fields, including linked creator wallets. Fit the external model before the evaluation interval.

The ledger uses integer lamports for P&L. Open rows have a blank exit timestamp and blank realized P&L. The summary reports marked inventory separately. Entry drift measures spot change from signal to entry fill, before self-impact. Exit quote delta compares actual simulated sell receipts with the net-of-venue-fee quote at the sell signal, in lamports. Network fees are charged per simulated fill.

## Replay assumptions

- Entry and exit fills require a later eligible observation for the mint at least the selected number of slots away. Entry signals expire after three seconds and reject adverse spot drift over 3%. Exits remain pending when no executable sell quote exists. Event-time stops and BOOST expiry take effect on the first subsequent executable observation, so the actual exit may occur past the nominal deadline.
- Curve snapshots are post-trade and canonical pool snapshots are pre-trade. The replay uses virtual quote liquidity for pool pricing and real reserves as the payout limit. It models counterfactual orders as small relative to the market, with integer reserve pricing and tiered fees. The product, fee rounding and the historical immutable tape approximate a real fill. [Pump fee schedule](https://pump.fun/docs/fees)
- Creator and large-holder exit flags in the public replay use observed trading balances. Transfers and linked ownership can alter the true holder ranking. The adapter retains canonical pool trades for the first 15 minutes after migration. Stream receipt lag, transaction competition, submission failures and fee bidding require finer data.
- Observed BOOST activity can affect archived reserve marks. This replay does not identify the causal effect of BOOST. It measures the specified entry and exit policy in the observed market.

## Migration-survival test

Run the same tape through the chronological survival study:

```sh
python3 survival.py target/release/curve-phase /path/to/replay.tsv /path/to/new-survival-study
```

The default study fits an L2-regularized logistic model on resolved morning Playbook B fills using pre-entry reserve progress, flow, sell share, buyer breadth, launch age, reserve peak, concentration and creator sells. Training entries stop at 11:45 UTC, with labels resolving before noon. The model scores every B signal for mints launched in the noon-to-23:50 UTC holdout. Its main acceptance threshold is the break-even pool-exit probability computed from training SOL P&L by exit venue. The script replays accepted mints using the original execution and fees and reports prediction quality on baseline fills. Top-quartile cutoffs learned from morning scores are secondary diagnostics.

For Playbook A diagnostics, replay `--mode a-proxy` over the same holdout with
`--a-min-probability` set to 0.55, 0.25, 0.13 or 0 (gate disabled). Add
`--a-scores /path/to/new-scores.csv` to the 0.55 run to export all first qualifying candidates
and their ten-minute labels, including candidates below the entry cutoff.
