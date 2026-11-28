# WireGuard link (Contabo ↔ Hetzner)

The cmb host link (PLAN §3.3, §12.2) runs over WireGuard. The link's own HMAC
hello keeps stray connects out, and WireGuard encrypts the traffic.

| Host | wg0 address | Link role |
|---|---|---|
| Contabo FR 89.117.53.76 | 10.66.0.1 | cmb-poly, client (`CMB_LINK_PEER=10.66.0.2:7091`) |
| Hetzner ASH 5.161.209.186 | 10.66.0.2 | cmb-kalshi, server (`CMB_LINK_LISTEN=10.66.0.2:7091`) |

## Setup, on each host

1. Install WireGuard and generate a key pair:

   ```sh
   sudo apt-get install -y wireguard
   umask 077; wg genkey | sudo tee /etc/wireguard/private.key | wg pubkey | sudo tee /etc/wireguard/public.key
   ```

2. Copy `wg0-<host>.conf.example` to `/etc/wireguard/wg0.conf` (mode 600). Fill in this host's private key and the
   other host's public key, then bring the interface up:

   ```sh
   sudo systemctl enable --now wg-quick@wg0
   ```

3. Firewall:
   - Open UDP 51820 only to the other host's public IP.
   - Open TCP 7091 only on `wg0`.
   - On Hetzner, for example:

   ```sh
   ufw allow from 89.117.53.76 to any port 51820 proto udp
   ufw allow in on wg0 to any port 7091 proto tcp
   ```

4. Check:
   - `ping 10.66.0.2` from Contabo; the RTT should be about 94 ms.
   - `cmb_check --env /etc/cmb-poly.env` shows "link peer accepts TCP" once cmb-kalshi is running.

5. The shared `CMB_LINK_SECRET` (≥ 16 characters, the same on both hosts):
   - Generate it once with `openssl rand -hex 32`.
   - Put it only in `/etc/cmb-poly.env` and `/etc/cmb-kalshi.env`, mode 600.
   - Never commit it.
