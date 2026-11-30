#!/usr/bin/env bash
# Installs the Hetzner overrides for cmb-poly (run on the host as root, from
# this directory). /etc/cmb-poly.env is created from the example once, with the
# keys in env.overrides replaced and the link secret copied from cmb-kalshi.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
ex="$here/../../config/cmb-poly.example.env"
if [[ ! -f /etc/cmb-poly.env ]]; then
  cp "$ex" /etc/cmb-poly.env
  while IFS='=' read -r k v; do
    [[ -z "$k" ]] && continue
    if grep -q "^$k=" /etc/cmb-poly.env; then sed -i "s|^$k=.*|$k=$v|" /etc/cmb-poly.env
    else echo "$k=$v" >> /etc/cmb-poly.env; fi
  done < "$here/env.overrides"
  secret="$(grep '^CMB_LINK_SECRET=' /etc/cmb-kalshi.env | cut -d= -f2-)"
  sed -i "s|^CMB_LINK_SECRET=.*|CMB_LINK_SECRET=$secret|" /etc/cmb-poly.env
  chown cmb:cmb /etc/cmb-poly.env; chmod 600 /etc/cmb-poly.env
fi
install -d -o cmb -g cmb /var/lib/cmb-poly
install -m 644 "$here/cmb-poly.slice" /etc/systemd/system/cmb-poly.slice
install -D -m 644 "$here/cmb-poly.service.conf" /etc/systemd/system/cmb-poly.service.d/hetzner.conf
for k in full incr; do
  install -D -m 644 "$here/cmb-catalog@poly.conf" "/etc/systemd/system/cmb-catalog-$k@poly.service.d/hetzner.conf"
  install -D -m 644 "$here/cmb-catalog-$k@poly.timer.conf" "/etc/systemd/system/cmb-catalog-$k@poly.timer.d/hetzner.conf"
done
systemctl daemon-reload
# The 15-min incremental pull peaks at ~3.2 GB (it reloads the whole 1 GB
# catalog to compact it), which with the app is over the slice: full pulls only.
systemctl disable --now cmb-catalog-incr@poly.timer 2>/dev/null || true
grep -q '^CMB_POLY_NEW_MARKET_PULL=' /etc/cmb-poly.env || echo 'CMB_POLY_NEW_MARKET_PULL=false' >> /etc/cmb-poly.env
