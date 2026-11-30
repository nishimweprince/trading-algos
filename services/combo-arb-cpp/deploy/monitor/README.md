# cmb monitor

One read-only page for both hosts, served on Contabo at `127.0.0.1:8098`.

- `cmb_ui.py` (Contabo, unit `cmb-ui`): polls both apps through the relay (cmb-poly
  moved to Hetzner on 2026-11-30), refreshes every 5 s. It never forwards `POST /kill`.
- `cmb_status_relay.py` (Hetzner, unit `cmb-status-relay`): serves `GET /status`
  (cmb-kalshi) and `GET /poly/status` (cmb-poly, :8093) on the WireGuard address
  `10.66.0.2:8098`; everything else is 404.

Both are stdlib Python, installed to `/opt/cmb/ui/` and run as `cmb`
(`python3 -I`, `ProtectSystem=strict`, `MemoryMax=128M`). Open it with
`ssh -L 8098:127.0.0.1:8098 root@89.117.53.76`, then http://localhost:8098.

Values follow the dashboards' common rule: a signed, non-zero number is green for
a gain and red for a loss; statuses (kill switch, link, feeds) use the same colours.
