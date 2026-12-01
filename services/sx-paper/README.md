# sx-paper

Paper trading on SX Bet, with Polymarket (international) as the hedge venue. See
[PLAN.md](PLAN.md). Everything is read-only on both venues **except `sx_paper.live`**
(`sxp-live`), which trades strategies B and C with real money from the Dublin host
([deploy/DUBLIN.md](deploy/DUBLIN.md), PLAN §2.7).

## Probe (M0): maker or taker?

```bash
# from the repo root
uv sync --package sx-paper
cd services/sx-paper

# 1. history screen: last 24 h of the SX tape against Polymarket 1-minute prices (~5 min)
uv run --package sx-paper sxp-probe-history --hours 24

# 2. live recorder: SX tape + Polymarket top of book (~80 MB/h gzip); run on a VM
uv run --package sx-paper sxp-probe-live            # forever; --minutes N to stop

# 3. score a recording (pre-registered gate in PLAN.md §2.3)
uv run --package sx-paper sxp-probe-report data/probe/live-<stamp>
```

Data goes to `data/` (gitignored); set `SXP_DATA` to move it.

## VM runbook (7-day M0 recording)

Any host works: both venues are read here, and Polymarket's geoblock applies to orders
only. Needs about 2 GB/day of disk and one core.

```bash
git clone <repo> && cd trading-algos && uv sync --package sx-paper
cd services/sx-paper
sudo tee /etc/systemd/system/sxp-probe.service >/dev/null <<EOF
[Unit]
Description=sx-paper M0 probe recorder
After=network-online.target
[Service]
WorkingDirectory=$PWD
Environment=SXP_DATA=$PWD/data
ExecStart=$(command -v uv) run --package sx-paper sxp-probe-live
Restart=always
RestartSec=10
[Install]
WantedBy=multi-user.target
EOF
sudo systemctl daemon-reload && sudo systemctl enable --now sxp-probe
journalctl -u sxp-probe -f        # stats line every 30 s
```

After a restart, the recorder writes to a new `live-*` directory. Score each one, or
point the report at the longest. Stop after 7 days and run the report with the
pre-registered parameters (the defaults).

## Venues service (cross-venue monitoring)

`sxp-venues` records Polymarket, Matchbook, Kalshi, Polymarket US, the SX tape and
(with `SMARKETS_SESSION`) Smarkets. It scores cross-venue windows and SX hedge quality,
and serves `GET /api/summary` on 127.0.0.1:8099. The probe page shows it in its Venues
section (proxied as `/api/venues`; the probe unit passes `--venues-port 8099`, since 8097/8098 are taken by cmb-kalshi on this host). It is a separate process so enabling a venue never
restarts the M0 recording. See [VENUES.md](VENUES.md) for the evaluation.

```bash
uv run --package sx-paper sxp-venues                     # all venues; --venues pm,kalshi to pick
```

## Deployed on Hetzner Ashburn

`root@5.161.209.186` (key `~/Documents/Markets/VPS/hetzner-ash.pem`), beside pk-pmus.
Code `/opt/sx-paper/src` (rsynced from the committed tree), venv `/opt/sx-paper/venv`,
build stamp `SXP_BUILD` in `/etc/sx-paper.env`. The same file (root, mode 600) holds the
owner's **read-only** `SX_API_KEY`. The probe uses it only for `GET /user/fees-v3` (start and
daily, saved as `fees-*.json`) and never logs it. The key must never be committed.

Memory: both services run a full `gc.collect()` every 30 s (see `sx_paper/memory.py`). The
probe's status page shows RSS against the 2 GB cap. Without the collection, window 4 was
OOM-killed after 16.6 h. Score a long run with `sxp-probe-report`, which keeps only the book
rows the score reads, on the VM:

```bash
systemd-run --wait --pipe -q -p MemoryMax=1500M -p Nice=19 -p AllowedCPUs=1 -p User=sxp \
  /opt/sx-paper/venv/bin/sxp-probe-report /opt/sx-paper/data/probe/live-<stamp>
```

| Unit | What | Limits | Data |
|---|---|---|---|
| `sx-paper-probe` | M0 recorder + status page **127.0.0.1:8096** | CPU 1, Nice 10, CPUQuota 90%, 2G | `/opt/sx-paper/data/probe/live-*` |
| `sx-paper-venues` | Cross-venue feeds + API 127.0.0.1:8099 (`--scan-s 2 --game-scan-s 5`) | CPU 1, Nice 19, CPUQuota 60%, 1.5G | `/opt/sx-paper/data/venues/live-*` |
| `sx-paper-pregame` | Strategy C (PLAN §2.6): pregame maker, unhedged, CLV vs Polymarket's closing mid. Reads window 7's probe files read-only; own venv `/opt/sx-paper/venv-pregame` so the probe's install is never touched. **127.0.0.1:8092** serves the probe's page unchanged (proxied from 8096) with a strategy C card on top, `/pregame` (full C page) and `/api/pregame`; point the public tunnel here to see both. Unit in `deploy/` | CPU 1, Nice 19, CPUQuota 30%, 600M | none (rebuilds from the probe run on start) |
| `sx-paper-books` | SX order books (`orderbook_v3_event:*`, read-only key) + status **127.0.0.1:8094**; unit file in `deploy/` | CPU 1, Nice 15, CPUQuota 50%, 800M | `/opt/sx-paper/data/books/live-*` (~1.8 GB/day; pauses below 8 GB free) |

The pages are on loopback only (the host firewall is off):

```bash
ssh -i ~/Documents/Markets/VPS/hetzner-ash.pem -N -L 8096:127.0.0.1:8096 -L 8094:127.0.0.1:8094 root@5.161.209.186
# then open http://localhost:8096 (probe) and http://localhost:8094 (SX books)
```

Redeploy: rsync `services/sx-paper/` to `/opt/sx-paper/src/`, then
`/opt/sx-paper/venv/bin/pip install -q /opt/sx-paper/src` and restart the unit you changed.
Current M0 window: see PLAN.md §2.3b (window 7, θ 1¢).
**Restarting `sx-paper-probe` during the 7-day M0 window restarts the window**
(pre-registration). `sx-paper-venues` can be restarted freely. To turn Smarkets on, add
`SMARKETS_SESSION=...` to `/etc/sx-paper.env` and restart `sx-paper-venues` only.

## Live trader (sxp-live, PLAN §2.7)

```bash
uv run --package sx-paper sxp-live --mode shadow --state data/live   # no orders; fills from the tape
uv run --package sx-paper sxp-live-smoke                              # real accounts, no position taken
uv run --package sx-paper sxp-live --mode live --state /var/lib/sx-live
```

The panel is at http://127.0.0.1:8093/. Kill and Arm need `SX_LIVE_UI_TOKEN`. The secrets,
host setup and go-live steps are in [deploy/DUBLIN.md](deploy/DUBLIN.md). Shadow runs without
`SX_API_KEY` too, but then it skips the SX books, so quotes ignore SX's best price.

The Polymarket hedge leg uses Polymarket's unified SDK, `polymarket-client` (V2: pUSD
collateral, wallet type derived from `PM_FUNDER`). `py-clob-client` orders are refused since
the V2 migration ("invalid order version").

## Tests

```bash
uv run --package sx-paper pytest -q
```
