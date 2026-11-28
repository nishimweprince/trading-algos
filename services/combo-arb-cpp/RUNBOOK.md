# cmb runbook

Phase P (paper) only. There is nothing to run on a host yet: the feeds (M3) and
the long-running apps (`cmb-poly`, `cmb-kalshi`) are not built. What exists
runs offline.

## Build

```sh
cd ~/trading-algos/services/combo-arb-cpp
cmake --preset release && cmake --build --preset release && ctest --preset release
```

HiGHS is fetched over git at configure time. On hosts that can't reach
github.com, build from a git bundle as pk-pmus and pkm do, with
`FETCHCONTENT_SOURCE_DIR_HIGHS` pointing at a vendored copy.

## Replaying a recording

```sh
./build/release/cmb_replay --env /etc/cmb-poly.env --in rec.jsonl --journal out.jsonl
```

Read the summary per fill model. **delayed** is the gate metric. The gap
between instant and delayed is the cost of the hold. `suspect_fills` counts
simulated fills that no public trade supports.

## Configuration

Start from `config/cmb-poly.example.env` or `config/cmb-kalshi.example.env`.
Keep the file at `/etc/cmb-*.env`, mode 600. All limits default to the §9.1
values confirmed on 2026-11-28.

## Kill switch

- The file is `$CMB_STATE_DIR/KILL`, and its first line is the reason.
- The switch is engaged automatically by: the daily loss stop ($50), three
  unwinds above `unwind_max_loss` within an hour, or a settled portfolio paying
  below its worst case over Φ (a relation bug: excise the relation and restart
  the layer's PREREG count).
- It is also engaged by `POST /kill` on the status port, or by
  `echo reason > $CMB_STATE_DIR/KILL`.
- **It is cleared only by hand**: work out the cause, then `rm $CMB_STATE_DIR/KILL`.
  The engine never clears it.

## Status

`GET http://127.0.0.1:<CMB_STATUS_PORT>/status` (8096 for cmb-poly, 8097 for
cmb-kalshi) is reached through the existing cloudflared tunnels and never
binds a public interface.
