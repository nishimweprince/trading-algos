# 2026 strategy backtests and intraday review specification

**Audience** — The agent reviewing the research, replay implementation, and execution assumptions.

**Scope** — Two daily-signal strategies tested in calendar 2026 and two intraday variants tested against a target of at least ten completed trades per strategy per U.S. session. The daily-strategy evaluation ends November 27, 2026. The intraday results cover 16 matched November sessions. Full year-to-date intraday execution remains open.

**Companion artifact** — [2026 Strategy Backtests HTML report](2026-strategy-backtests.html). It contains the headline results, original portfolio curves, pilot trade counts by day, and cost scenarios.

## 1. Review objective

1. Reproduce the published results from the frozen rules below. Verify data coverage, order counts, calculations, and timing independently.
2. Assess the weaknesses of the November research pilot, particularly its use of trade bars as execution references, session exclusions, and futures sizing.
3. If historical data access is available, replay the frozen variants from January 2 through November 27, 2026 using minute bars for signals and contemporaneous bid/ask quotes for fills. Report the bar-based and quote-based results side by side on common sessions before reporting the broader period.
4. Evaluate frequency and economics separately. The frequency target is **at least 10 completed round trips per strategy on each eligible session**. Report the share of qualifying sessions and the daily count distribution even when the average exceeds ten. Preserving positive performance after costs is a separate research objective. Both pilot variants had negative gross expectancy.

Treat the research reports as background sources. Prior agent results are claims to reproduce. This handoff covers research and simulated execution.

## 2. Inputs and coverage

| Input | Source and period | Use |
|---|---|---|
| Research reports | `~/Downloads/deep-research-report.md` and `~/Downloads/deep-research-report (1).md` | Selection rationale and candidate strategy definitions |
| Daily ETF history | Yahoo Finance chart endpoint, `interval=1d&range=2y`. Original download contained 500 usable daily observations per symbol from November 29, 2024 through November 27, 2026 | Daily signals, warm-up, adjusted opens and closes |
| Intraday ETF and futures bars | Yahoo Finance chart endpoint, `interval=1m`, explicit UNIX-second endpoints for November 2–7, 9–14, 16–21, and 23–28, 2026 UTC. Clip to session and evaluation dates below | Pilot signals and next-bar opening-price references |
| Historical ETF quotes for follow-up | [Alpaca historical market data API](https://docs.alpaca.markets/us/docs/historical-api), subject to credentials and feed coverage | Timestamped bid/ask for execution replay |
| Historical futures quotes for follow-up | [Databento futures market data](https://databento.com/futures), subject to credentials, coverage, and applicable cost | Contract-specific top of book for execution replay |

Yahoo endpoint pattern is `https://query1.finance.yahoo.com/v8/finance/chart/{symbol}`. Use `America/New_York` to derive sessions. Yahoo returned an error for a January one-minute request because it limits that history to the last 30 days. The original November bars may now require the cached files or an alternate vendor.

Pilot price window is **09:30–16:00 ET**, with bars timestamped by minute start. Evaluated sessions were November **2, 3, 4, 6, 9, 10, 11, 12, 13, 16, 17, 18, 19, 20, 23, and 25**. November 5, 24, and 27 had material data gaps in at least one instrument and were excluded from the common sample. November 26 was a U.S. equity holiday. The pilot uses month and day year 2026 throughout.

The initial implementation and input caches were written to temporary directories. If still available on the review machine, use:

- `/tmp/ta-2026.GwrP1J/` for `run.py`, `count.py`, `results.json`, and daily Yahoo response files.
- `/tmp/ta-intraday-2026/` for `fetch.py`, `pilot.py`, `pilot.json`, and minute Yahoo response files.
- Run the scripts from their respective directories, for example `uv run --python 3.12 pilot.py`, so relative inputs resolve.

These directories are ephemeral. If the original files are unavailable, record that constraint and distinguish an independent reconstruction or alternate-feed replication from an exact replay. Keep data manifests, hashes, and execution configuration with any new research run.

## 3. Original daily strategies

### Shared portfolio and execution rules

- Start with NAV 1 immediately before the January 2 open. End at the November 27 close, with open positions marked to market and no forced closing trades. The scored period has 228 U.S. sessions. Earlier prices initialize signals only.
- Use vendor distribution- and split-adjusted closes. Derive each adjusted open as raw open times adjusted close divided by raw close for that session.
- Apply old holdings to the previous-close-to-open price move. Compute any trade using information available through the previous close and the new session open as the fill reference. Apply new holdings to open-to-close moves. Let positions drift between allocation events.
- Charge 5 bp per side of traded notional. Calculate target positions as fractions of post-cost NAV. Model short borrow at 1% annualized on short notional, prorated by elapsed calendar days using 365. Model SGOV total return on unencumbered idle cash, with zero interest on segregated short proceeds.
- Use daily closing NAV and initial NAV for max drawdown. Annualized volatility is sample standard deviation of daily returns multiplied by √252.
- Count an order for each instrument with a nonzero net position change. Count a side reversal as one net order. Entry, exit, resize, and round-trip counts have different meanings. The intraday pilot uses completed round trips.

### A. Monthly time-series momentum

Universe is SPY, QQQ, IEF, TLT, GLD, USO, UUP, and FXE. At the first open of each month, compare each instrument’s trailing 12-calendar-month total return with SGOV over the same period, measured at the prior close. For the start endpoint, use the last common session on or before the calendar anniversary, clipping leap-day anniversaries to the last valid day. Go long if the fund’s return exceeds SGOV and short if it falls below. The original numerical sign rule treats an exact zero as long.

For each instrument, initialize variance with the mean of the first 20 squared one-day returns, then update `variance = (60/61) × previous_variance + (1/61) × daily_return²`. Use variance through the prior close. Divide direction by square root of variance, then normalize so absolute target weights sum to 100%. The paper uses futures and forwards. This implementation uses ETF proxies and a 100% gross target.

Passive controls are an initial equal-weight buy-and-hold basket and a monthly inverse-volatility long-only basket with otherwise identical sizing. Funding and borrow assumptions apply where relevant.

### B. Daily ETF crossover

Universe is SPY, QQQ, and DIA. At each close, compare each fund’s 10- and 50-session simple moving averages of adjusted closes. Target 1/3 of NAV when the fast average exceeds the slow average. Otherwise target zero and leave the allocation in cash. At the next open, rebalance all three targets whenever any signal changes. Start from the pre-period signal and let positions drift until the next change.

Passive controls are an initial equal-weight buy-and-hold basket and an initial two-thirds equity mix, split equally among the three ETFs, with one-third modeled SGOV. Both controls drift. SGOV alone is the cash reference.

### Daily-strategy reproduction targets

| Strategy | Net return | Max drawdown | Annualized volatility | Allocation dates | Net orders |
|---|---:|---:|---:|---:|---:|
| Monthly momentum | +6.84% | 3.25% | 4.60% | 11 | 88 |
| Daily crossover | +3.40% | 5.30% | 10.73% | 17 | 38 |

Additional checks:

- Momentum placed 8 initial orders, 80 later orders, and 10 reversals. Equal-weight buy-and-hold returned +11.92% with 8.35% drawdown. The inverse-volatility long-only control returned +3.57% with 3.30% drawdown.
- Crossover placed 3 initial orders. The 38 total comprise 10 openings, 10 closings, and 18 resizes. Equal-weight buy-and-hold returned +6.29% with 12.88% drawdown. The two-thirds equity mix returned +5.31% with 8.75% drawdown. SGOV buy-and-hold returned +3.30%.

## 4. Frozen intraday pilot rules

### Shared mechanics

- Start each session flat. Use the same 16 dates for both variants. Reset intraday signal history at the session boundary.
- Generate signals from completed bars. When eligible, use the following minute’s open as the reference fill. Flatten at the start of the final session minute, **15:59 ET** on a regular day. Entry and exit must occur in different minutes.
- For isolated holes, carry forward the previous close for indicators and marks. Skip entries when the intended entry minute has no bar. Queue exit signals until the next observed open. Require valid opening and final bars in included sessions.
- Use fixed fractions of the session-opening NAV for each trade. Cash earns zero intraday. Sum contributions within the day and compound daily. Mark open positions each minute, incorporating modeled entry and liquidation costs. Max drawdown uses this minute-level NAV path and initial NAV.
- Compute gross trade P&L as signed price change divided by entry price. Divide total round-trip friction by entry price to derive net trade P&L. Per-trade basis points are the arithmetic mean of trade P&L relative to its own entry notional. Win rate is the fraction with strictly positive net P&L.

### A. Five-minute futures momentum

| Group | Yahoo symbols | Tick sizes in price units | USD multipliers per price point |
|---|---|---|---|
| Equity indices | ES=F, NQ=F, RTY=F, YM=F | 0.25, 0.25, 0.10, 1 | 50, 20, 50, 5 |
| Treasuries | ZN=F, ZB=F | 1/64, 1/32 | 1,000, 1,000 |
| Gold | GC=F | 0.10 | 100 |
| Crude oil | CL=F | 0.01 | 1,000 |

1. Evaluate on five-minute boundaries starting 65 minutes after the regular session open. Allow a new entry only when at least 30 minutes remain before the planned final exit.
2. Compute the trailing 30-minute return and the root mean square of the last twelve completed five-minute returns multiplied by √6. Enter in the direction of the move if the volatility estimate is positive and the absolute move is at least one volatility unit.
3. Allow one active position per group. When multiple contracts qualify for a vacant group, prioritize the highest absolute return divided by volatility. Use 25% of session-opening NAV per position. Skip reentry in the same instrument on its exit minute. Another eligible instrument in the same group may enter at that boundary.
4. Exit after 30 minutes, at the next open following a completed five-minute close at least one entry-time volatility unit against the fill price, or at the final session minute’s open. A stop is evaluated on a completed bar close.
5. Model futures friction as `tick_size × ticks_per_side + 2.50 / multiplier` in price units per side. Scenarios use 0.5, 1, and 2 adverse ticks per side. These are modeled costs on fractional exposure to standard futures. Audit actual contract mapping, price units, fees, contract granularity, and margin separately.

### B. One-minute ETF crossover

Universe is SPY, QQQ, DIA, IWM, XLK, XLF, XLE, XLV, XLI, XLP, XLU, GLD, and TLT.

1. Compute the 10- and 50-minute SMAs of completed same-session closes. Define the gap as `SMA10 / SMA50 − 1`. Compute the first gap after 50 complete minutes and require a previous gap to qualify a crossing.
2. Enter long only on a fresh cross from at or below 2 bp to above 2 bp, using the following minute’s open. Size to 1/13 of the session-opening NAV per active ETF. Allow one position per ETF and allow concurrent positions across the universe.
3. Exit when the gap is zero or negative, at the following open, or at the final session minute’s open. The 2 bp entry threshold and zero exit threshold are fixed independently of transaction costs.
4. Model ETF friction as 1, 2, or 4 bp per side applied to each execution price. The 2 bp scenario is the base case.

## 5. Intraday reproduction targets

| Variant | Completed trades | Mean / median daily | Daily range | Days with ≥10 | Net return | Max drawdown | Gross / net per trade | Net win rate |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Futures momentum | 411 | 25.69 / 25.5 | 21–31 | 16/16 | −2.62% | 3.54% | −0.42 / −2.56 bp | 39.42% |
| ETF crossover | 804 | 50.25 / 51 | 39–63 | 16/16 | −4.43% | 5.89% | −3.29 / −7.28 bp | 23.26% |

Lower-friction and higher-friction net return checks are **−1.71% / −4.42%** for momentum and **−3.24% / −6.78%** for crossover. Position counts should be identical across cost scenarios for each strategy. Recognize small differences in rounded percentages, but reconcile any order, trade, and session count mismatches. Use the daily HTML sections to localize differences.

## 6. Full-period replay requirements

### Data integrity and timing

- Enumerate expected 2026 sessions and early closes from the relevant market calendars. Use the common U.S. equity regular-session window for direct comparison. Confirm futures availability and venue interruptions separately. Record eligibility and data availability independently, including healthy sessions with zero completed trades.
- Collect minute trade bars and time-stamped top-of-book bid, ask, and displayed sizes. Specify the ETF quote feed and distinguish consolidated and single-exchange coverage. Resolve futures to specific listed contracts using a documented, prior-information roll rule. Audit multipliers, price units, trading status, and roll-date data coverage.
- Verify timestamp conventions, UTC-to-ET conversions, delayed or out-of-order events, duplicates, gaps, and corporate actions. Verify that a minute’s final trade cannot influence a fill timestamped before the bar is complete.
- Use a defined decision-to-order latency. Execute buys against the available ask and sells against the bid at or after eligibility. Document quote age, size, locked/crossed-market handling, and order expiry. Make delayed and skipped fills visible. Model incremental slippage separately from the spread already paid at the quote. Use whole contracts and a specified capital level in a separate futures feasibility replay.
- Preserve the original simulated signals as a baseline. Audit the signal-to-order timing, bar-mark conventions, and forced final-minute exits with a sample of individual orders. Compare bar-based and quote-based executions on overlapping dates. Record differences caused by data coverage, fill prices, fill timing, and quantity constraints.

### Required outputs

- A coverage manifest with instrument/date availability, usable sessions, exclusions and reasons, quote feed, timestamp convention, and execution parameters.
- A trade ledger with strategy version, instrument, contract where relevant, signal and execution timestamps, direction, size, entry and exit quotes, fill assumptions, commissions, realized P&L, and exit reason. Preserve daily results for zero-trade sessions.
- A per-strategy summary with total and daily median/mean/min/max round trips, share of eligible sessions reaching 10, gross and net performance, gross and net expectancy per trade, turnover, win rate, and max drawdown. Include breakdowns by instrument and time of day, and show cost or latency sensitivity.
- Clear findings on reproduction, frequency, and economics. Assess how much the worst sessions, instrument concentration, and gaps drive results. Use session-level resampling if estimating uncertainty. Retain the frozen rules as the reference if testing any new parameters, and label later variants as exploratory unless evaluated on a held-out period.

## 7. Reviewer questions

- Do the rules and cached data reproduce trade counts and P&L to the precision shown, or is a particular calculation responsible for a mismatch?
- Is the negative expectancy visible across instruments and sessions, or driven by a few exposures or missing-data days?
- Are the signal windows, fill eligibility, and stop rules implemented identically in the frozen replay and the quote replay? Quantify differences when the data require a change.
- Does each strategy still clear ten completed trades on most or all eligible sessions after quote-based fills and whole-contract constraints? Disclose data coverage alongside the answer.
- Can the strategy cover modeled and observed execution friction? Frequency alone is insufficient evidence of viability.

## References

- [Moskowitz, Ooi, and Pedersen, *Time Series Momentum*](https://doi.org/10.1016/j.jfineco.2011.11.003)
- [Huang and Huang, *Testing Moving Average Trading Strategies on ETFs*](https://doi.org/10.1016/j.jempfin.2019.10.002)
- [Yahoo Finance historical prices](https://finance.yahoo.com/quote/SPY/history/)
