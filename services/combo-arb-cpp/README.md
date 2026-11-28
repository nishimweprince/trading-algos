# combo-arb-cpp (`cmb`)

Combinatorial arbitrage across logically related prediction-market contracts
on Polymarket (international) and Kalshi, after Shi & Zhai, *Combinatorial
Arbitrage in Prediction Markets* (arXiv 2610.23517). The design is in
[PLAN.md](PLAN.md). This README covers what is built.

**Status (2026-11-28): offline core and the paper side.** Relations (L1
groups, L2 soccer score grid, void worlds), the detector (maximin LP/MILP with
HiGHS, sizing over depth, windows), the paper executor (instant, delayed and
delayed-50 fill models, leg policy), risk, the kill switch, the journal, the
status endpoint and `cmb_replay`. Not built yet: venue fetchers and feeds (M1,
M3), live order code, the host link, L3, L4, the LLM tool, and deploy units.
Nothing here can place an order: any `CMB_MODE_*` other than `paper` is refused.

## Build and test

Needs CMake ≥ 3.25, Ninja, a C++20 compiler, and git access to github.com (the
HiGHS fetch).

```sh
cmake --preset release && cmake --build --preset release && ctest --preset release
cmake --preset asan && cmake --build --preset asan && ctest --preset asan
./build/release/cmb-bench          # per-block evaluation latency
```

## Replay

```sh
./build/release/cmb_replay --in tests/fixtures/replay_small.jsonl --journal /tmp/j.jsonl \
    [--env config/cmb-poly.example.env]
```

The input format is documented in `include/cmb/io/replay.hpp`: catalog pages,
`build`, book snapshots and levels, venue-reported best quotes, trades and
resolutions. The output is a journal (JSONL; see PLAN §10.3) and a summary per
fill model and layer. The same input always gives a byte-identical journal.
`tools/fixtures/make_replay_small.py` regenerates the test recording.

## Layout

```
include/cmb/  src/            (same tree)
  common/   json (forked from pk-maker-cpp), clock, log, time, config
  model/    contract, book (sparse levels), fees, ledger, catalog_load
  rel/      relation + rows, worlds (Φ, FREE payoffs, void worlds), components,
            l1_groups, l2_sports (score grid), admission
  detect/   lp (the only HiGHS user), master (LP/MILP, closed form, Prop. 3,
            ℓ1), sizing, detector (dirty blocks, cache, windows, act rule)
  exec/     executor (modes), leg_policy, paper_sim, paper_replay
  risk/     limits (caps, stops, long lock, exposure), kill
  io/       journal, replay, status_http
apps/       cmb_replay
tests/      unit, golden and randomized tests; fixtures; bench_main
config/     example env files
tools/      fixture generator
```

## Conventions worth knowing

- **YES-equivalent everywhere.** Books, prices and positions are in YES terms.
  Selling YES we don't hold is a buy of NO at 1 − price.
- **FREE payoffs.** A world can leave a payoff open, for example an overflow
  score bucket or "last fair price" on cancellation. The detector takes the worst
  case for the side: 0 when long, 1 when short. This is exact at the optimum
  because the LP never holds both sides of one contract.
- **Layers never mix.** A block holds one layer's relations only.
- **The profit is never taken from the solver.** It is re-evaluated from the
  solution over Φ.
- **One portfolio per window** is in flight at a time, so we never take the same
  depth twice during the hold.
