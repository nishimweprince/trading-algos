# Changelog

## 2026-11-29: cmb-poly stability on Contabo

cmb-poly was OOM-killed every 15 min on Contabo and its feeds stayed down. Fixed:

- **Incremental Polymarket pulls compact instead of appending.** Each pull returns
  ~60k recently updated markets, so the file grew 1.07 GB to 2.5 GB in 40 min.
  Now one entry per market id, newest wins; checked on the real 1.79 GB file
  (1.07 GB after, the same 144,268 contracts).
- **Catalog snapshots are pruned** (`CMB_SNAP_MAX_GB`, default 10). One per
  rebuild was kept for good: 42 GB a day on Hetzner.
- **Reconnects get their own worker.** Rebuilds and the new-listing pull moved
  to a second Connector, so a feed that drops no longer waits for a rebuild.
- **Status page:** counts books by walking them, not with a lookup per catalog
  contract (close to half the event loop's work).
- **Recorder at gzip level 1** with a 256 KB buffer (level 6 was about a fifth
  of the loop's work). Main thread on live Polymarket L1: 44% to 32% of a core.
- **Alerts log once per kind per 10 min** (one dead feed logged every second).
- **Journal records without a time** (a build's catalog_block lines) no longer
  open a `-19700101` file.
- `#include <algorithm>` in two tests (GCC 15).
- Units: cmb-poly best-effort IO 7 (idle starved it), MemoryHigh 4G /
  MemoryMax 4.5G, OOMScoreAdjust 900 on cmb-poly and the catalog pulls.
  Example env: cmb-poly starts at `CMB_VENUES=P`, `CMB_LAYERS=L1`.

## Unreleased — 2026-11-28 (round 2: paper deployment)

- Transport forked from pk-maker-cpp (TLS, HTTP, WS, Kalshi signer); HTTP
  CONNECT through HTTPS_PROXY; an event loop.
- M1 fetchers and cmb_catalog, measured on the live APIs: fees from
  feeSchedule, keyset pages of 100, incremental pulls ordered by updatedAt.
- L3a parsed relations (touch ladders, time nesting, Kalshi strike chains;
  transitive reduction).
- L2 team detection and spreads with team-name outcomes; worlds for no-result,
  awarded results and abandonment, read from each market's rules.
- L4 cross-venue soccer. It is dark under Kalshi's fair-price rule, and the
  report says so.
- M3 feeds (Polymarket market channel, Kalshi WS), the recorder, and the
  LiveApp runtime; live/replay parity is byte-identical.
- The Contabo↔Hetzner link (HMAC hello, heartbeats, snapshots, cross-venue
  legs, kill propagation), cmb_poly and cmb_kalshi.
- The L3b LLM tool (OpenAI proposer plus two auditors, Jev veto) and loader.
- cmb_check, systemd units, cmb-alert.sh, deploy.sh, WireGuard and
  cloudflared templates.
- Fix: env files with inline comments. Our parser strips them, and the
  examples carry none (systemd would keep them).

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
