# Review of the 2026 strategy backtest spec (2026-11-30)

## Reproduction (exact, from the original /tmp caches; copies + sha256 in this scratchpad)
- Daily: momentum +6.84% / DD 3.25% / vol 4.60% / 11 allocation dates / 88 net orders (8 initial, 80 later, 10 reversals); crossover +3.40% / 5.30% / 10.73% / 17 / 38 (10 openings, 10 closings, 18 resizes). Controls match. All exact.
- Intraday pilot: all six cost scenarios match to the last printed digit (411 / 804 trades, −2.62% / −4.43%, etc.).
- engine.py re-implements pilot.py with a trade ledger and reproduces it exactly.

## Defects and weaknesses found
1. **Bad print.** QQQ and TLT 2026-11-10 13:00 ET closes are +1.4% / +1.6% outliers that revert at the next open. They feed SMA10 for ten minutes. Effect on crossover is small (gross −3.29 → −3.28 bp), but the pipeline needs a print filter.
2. **Yahoo "open" is not a fill.** Opens equal the previous close on 7–65% of bars (ES 55%, ZN 63%, ZB 65%; ZB also has 26% flat OHLC bars and 5 short sessions). The "next-minute open" fill is a trade-bar artefact, not a quote.
3. **Futures sizing is fictional at small NAV.** 25% of NAV per position needs about $2.0M for one NQ lot, $1.4M for ES/GC and $0.33–0.99M for the rest. Below roughly $2M the strategy cannot be traded as specified without micros, and micros don't exist for every contract.
4. **ETF cost is one flat number.** 2 bp per side overstates SPY/QQQ (about 0.2 bp half-spread) and may understate XLx/XLU/XLP. That doesn't change the verdict: gross is ≤ 0.
5. **Sample size.** 16 sessions cannot separate a ±2 bp/trade effect from zero. The dev-hour split (crossover morning +4–5 bp gross) is exactly the kind of pattern that vanished out of sample (see C2).
6. Not done (not possible here): bid/ask replay (no Alpaca or Databento keys on this machine), YTD 1-minute replay (Yahoo keeps 30 days of 1-minute data), and contract-specific rolls. CL=F and GC=F showed no intraday roll jumps in November.

## New backtest: 5-minute bars, pre-registered variants, holdout Sep 21 – Oct 30 (30 sessions, none excluded)
The 5-minute momentum replay reproduces the 1-minute pilot on November (411 trades / −2.62% aggregated; 415 / −2.63% on native 5-minute bars).
Pass rule: holdout net > 0, session-bootstrap lower bound > 0 at α = 0.05/9, and ≥10 trades on ≥90% of sessions.

| Variant | Dev net bp | Holdout trades/day (≥10) | Holdout gross / net bp | Holdout return | Verdict |
|---|---:|---:|---:|---:|---|
| M0 frozen momentum | −2.56 | 25.9 (30/30) | +0.43 / −1.65 | −3.17% | fail |
| M1 no stop | −2.66 | 24.9 (30/30) | +0.66 / −1.46 | −2.69% | fail |
| M2 fade | −2.91 | 27.0 (30/30) | −1.04 / −3.21 | −6.32% | fail |
| M3 z≥1.5, 60-minute hold | −0.56 | 11.9 (23/30) | −0.44 / −2.58 | −2.29% | fail |
| M4 ex-rates | −1.83 | 19.7 (30/30) | +0.29 / −0.90 | −1.33% | fail |
| C0 frozen crossover (5-minute proxy) | −5.72 | 48.8 (30/30) | −0.05 / −4.05 | −4.47% | fail |
| C1 fade (short) | −2.28 | 48.8 (30/30) | +0.05 / −3.95 | −4.36% | fail |
| C2 entries before noon | **+2.45** | 13.5 (26/30) | +1.92 / −2.08 | −0.65% | fail |
| C3 20/100-minute windows | −7.53 | 21.6 (30/30) | +0.89 / −3.11 | −1.54% | fail |

## Verdict
**Frequency: easy. Economics: no edge in either signal.** Every variant has holdout gross expectancy within ±2 bp of zero. Signal and fade are mirror images at about 0 bp, so the cost per trade is the loss per trade. The only dev-positive variant (C2) fails out of sample. Quote replay would only add spread cost to a zero-gross signal, so it isn't worth buying data for these rules. The daily strategies reproduce, but neither beats its passive control: momentum +6.84% vs equal-weight buy-and-hold +11.92%, crossover +3.40% vs SGOV +3.30%.
