# Intraday improvement pre-registration (written 2026-11-30 before any holdout run)

Dev = 16 November pilot sessions (already seen). Holdout = every Yahoo 5-minute session from
2026-09-21 to 2026-10-30 that passes the pilot's inclusion rule (opening and final bar present
for every instrument in the universe). Nothing below is changed after the holdout is run.

Both strategies run on 5-minute bars. The validation showed that the 5-minute momentum replay
reproduces the 1-minute pilot on November: 411 vs 411 trades on aggregated bars and 415 on
native Yahoo 5-minute bars, −2.62% vs −2.63%.

## Momentum (futures, 1 tick + $2.50 per side base)
- M0 frozen pilot rules
- M1 no stop (time and end-of-day exits only)
- M2 fade: trade against the 30-minute move, same stop and hold
- M3 z ≥ 1.5, 60-minute hold
- M4 without ZN/ZB (rates costs 3–6 bp round trip against ~0 gross)

## Crossover (ETFs, 2 bp per side base; 5-minute proxy uses 10/50-minute windows on 5-minute closes)
- C0 frozen rules on 5-minute bars
- C1 fade: short on the up-cross (breaks long-only; exploratory)
- C2 entries before 12:00 ET only (mined from the dev hour split)
- C3 slower windows: 20/100 minutes

## Pass rule
A variant passes only if, on the holdout:
1. net expectancy per trade > 0 at base cost,
2. the session-bootstrap (10,000 resamples) one-sided lower bound at α = 0.05/9 is above 0, and
3. at least 10 completed trades on ≥ 90% of sessions.

Everything else is reported as a fail, whatever its dev result.
