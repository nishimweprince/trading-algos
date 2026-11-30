# intraday-pilot-2026

Review and holdout re-test of the "2026 strategy backtests" spec (`SPEC.md`). The spec covers two daily ETF strategies (time-series momentum and a 10/50 MA crossover) and two intraday pilots (5-minute futures momentum and a 1-minute ETF crossover).

**Verdict: KILL.** Every published number reproduces exactly. All nine pre-registered variants fail on a 30-session holdout (Sep 21 – Oct 30, 2026). Holdout gross expectancy is within ±2 bp of zero for both the signals and their fades. See `results/RESULTS.md`.

## Layout

| Path | What |
|---|---|
| `SPEC.md` | The review spec as handed over |
| `original/` | The original scripts, unchanged: `run.py`/`count.py` (daily), `fetch.py`/`pilot.py`/`update.py` (intraday) |
| `engine.py` | Re-implementation of `pilot.py` with a trade ledger, on 1- or 5-minute bars; reproduces the pilot exactly |
| `PREREG.md` | Variants and pass rule, frozen before the holdout run |
| `run_all.py` | Dev (November) and holdout runs for every variant; writes `results/holdout.json` |
| `dev.py`, `audit.py` | Dev breakdowns, 5-minute replay validation, bar-quality audit |
| `fetch5.py` | Fetches 60 days of Yahoo 5-minute bars |
| `data/MANIFEST.sha256` | Hashes of every input file; the data itself is not committed |

## Reproduce

Everything is standard-library Python and runs with `uv run --python 3.12`.

```sh
python3 -I fetch5.py data/data5          # 5-minute bars (Yahoo keeps 60 days, so this only works until about 2026-12-20)
uv run --python 3.12 engine.py           # must print the pilot's six cost scenarios
uv run --python 3.12 run_all.py          # dev + holdout table
(cd data/intra && uv run --python 3.12 ../../original/pilot.py)
(cd data/daily && uv run --python 3.12 ../../original/count.py)
```

Use `original/fetch.py` (run inside `data/intra`) for the 1-minute November bars and the spec's Yahoo `1d range=2y` call for the daily files. Yahoo's windows roll forward, so a refetch is a reconstruction, not an exact replay. Check it against `data/MANIFEST.sha256`.
