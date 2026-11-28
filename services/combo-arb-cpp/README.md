# combo-arb-cpp (`cmb`)

Combinatorial arbitrage across logically related prediction-market contracts
on Polymarket (international) and Kalshi, after Shi & Zhai, *Combinatorial
Arbitrage in Prediction Markets* (arXiv 2610.23517). The design is in
[PLAN.md](PLAN.md). This README covers what is built.

**Status (2026-11-28): ready for paper deployment.** Everything a paper run
needs is built:

- **Catalog:** fetchers (M1) and `cmb_catalog`.
- **Relation layers:** L1, L2 (score grid), L3a (parsed), L3b (the LLM tool's
  file) and L4 (cross-venue soccer).
- **Live feeds:** the Polymarket market channel and Kalshi WS, plus the recorder.
- **Paper apps:** `cmb_poly` and `cmb_kalshi`, which run the same engine as
  `cmb_replay`.
- **Host link** between Contabo and Hetzner over WireGuard.
- **Tooling:** `cmb_check`, systemd units, the alert script and `deploy.sh`.

Not built: live order code (by choice; any `CMB_MODE_*` other than `paper` is
refused) and the PREREG review scripts.

## Build and test

Needs CMake ≥ 3.25, Ninja, a C++20 compiler, and git access to github.com (the
HiGHS fetch).

```sh
cmake --preset release && cmake --build --preset release && ctest --preset release
cmake --preset asan && cmake --build --preset asan && ctest --preset asan
./build/release/cmb-bench          # per-block evaluation latency
```

## Run (paper)

See RUNBOOK.md for the host bring-up. On a host:

```sh
cmb_catalog --venue poly --dir /var/lib/cmb-poly/catalog --env /etc/cmb-poly.env   # also on timers
cmb_check --env /etc/cmb-poly.env
cmb_poly --env /etc/cmb-poly.env        # Contabo
cmb_kalshi --env /etc/cmb-kalshi.env    # Hetzner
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
  venue/    catalog_fetch, poly_feed, kalshi_feed
  app/      live (the paper runtime), link (Contabo↔Hetzner)
apps/       cmb_poly, cmb_kalshi, cmb_catalog, cmb_check, cmb_replay
deploy/     systemd units, cmb-alert.sh, deploy.sh, wireguard/, cloudflared/
tests/      unit, golden and randomized tests; fixtures; bench_main
config/     example env files
tools/      relations_llm (L3b, Python), fixture generator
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
