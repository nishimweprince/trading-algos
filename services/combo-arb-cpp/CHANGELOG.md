# Changelog

## Unreleased — 2026-11-28

- M0: skeleton. CMake presets (release, debug, asan), HiGHS v1.11.0 fetched
  over git, json and the test harness forked from pk-maker-cpp.
- Data model: contracts, sparse books, fees (Polymarket r·p(1−p), Kalshi
  ceil per order), the shared liquidity ledger, and catalog parsing for Gamma
  and Kalshi JSON.
- M2: L1 groups (negRisk, Kalshi mutually exclusive), the L2 soccer score
  grid, void and cancel worlds with FREE payoffs, components, and admission
  checks.
- M4: the maximin LP; the 5-leg cap (restricted-LP heuristic, then the MILP);
  the L1 closed form; Prop. 3 and the ℓ1 distance; sizing over depth; the
  detector; the journal; `cmb_replay`; `cmb-bench`.
- M5 (paper side): paper_sim with three fill models, the leg policy, risk
  limits, the kill switch, the status endpoint and PaperReplay.
