# sx-paper

Paper trading on SX Bet, with Polymarket (international) as the hedge venue.
Read-only on both venues; nothing here signs or sends an order. See [PLAN.md](PLAN.md).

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

## Deployed (2026-11-28 21:43Z)

Hetzner Ashburn `root@5.161.209.186` (key `~/Documents/Markets/VPS/hetzner-ash.pem`), beside
pk-pmus. systemd `sx-paper-probe` as user `sxp`, pinned to CPU 1, Nice 10, CPUQuota 90%,
MemoryMax 2G. Code `/opt/sx-paper/src` (rsynced working tree), venv `/opt/sx-paper/venv`, data
`/opt/sx-paper/data/probe/live-*`, build stamp in `/etc/sx-paper.env`.

Status UI on **127.0.0.1:8096** (not public; the host firewall is off, so keep it on loopback):

```bash
ssh -i ~/Documents/Markets/VPS/hetzner-ash.pem -N -L 8096:127.0.0.1:8096 root@5.161.209.186
# then open http://localhost:8096
```

Redeploy: rsync `services/sx-paper/` to `/opt/sx-paper/src/`, then
`/opt/sx-paper/venv/bin/pip install -q /opt/sx-paper/src && systemctl restart sx-paper-probe`.
A restart starts a new `live-*` directory. Under the pre-registration, a code change during
the 7-day window restarts the clock.

## Tests

```bash
uv run --package sx-paper pytest -q
```
