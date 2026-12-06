#!/bin/bash
# pk-endgame epoch 7 (PREREG "Epoch 7"): Kalshi lead LIVE on Polymarket, unhedged,
# each fill sold into the bids 5 s later, BTC/ETH/SOL/XRP, phase A size ($5 a trade).
#
# Usage (as root on the Dublin VM): go-live-epoch7.sh [NEW_BINARY]
#   NEW_BINARY defaults to /home/endgame/pks/target/release/pk-endgame (built from
#   the branch that adds the live exit). Nothing changes unless check-kg passes.
set -euo pipefail
SRC="${1:-/home/endgame/pks/target/release/pk-endgame}"
cd /opt/pk-endgame
BIN=/opt/pk-endgame/bin/pk-endgame
NEW=/etc/pk-endgame.env.epoch7
STAMP=$(date -u +%Y%m%dT%H%MZ)
test -x "$SRC" || { echo "no binary at $SRC"; exit 1; }

# 1. The epoch 7 settings, staged beside the live ones: epoch 5's file without
#    the keys this epoch sets, then those keys.
KEYS='PK_EG_EPOCH|PK_EG_KG_MAX_OPEN_COST_USD|PK_EG_KG_LIVE|PK_EG_KG_LIVE_CONFIRM|PK_EG_KG_HEDGE|PK_EG_KG_LIVE_EXIT|PK_EG_KG_EXIT_MS|PK_EG_KG_PROBE_MS|PK_EG_KG_EXIT_TICKS|PK_EG_KG_EXIT_MAX_LOSS|PK_EG_KG_EXIT_RETRY_MS|PK_EG_KG_ASSETS|PK_EG_KG_TRADE_USD|PK_EG_KG_DAY_LOSS_USD|PK_EG_KG_SIZE'
grep -vE "^($KEYS)=" /etc/pk-endgame.env \
  | sed -e 's/^# pk-endgame epoch 5.*/# pk-endgame epoch 7 on the Dublin VM: PREREG "Epoch 7" (kg LIVE, sold at 5 s, unhedged)./' > "$NEW"
cat >> "$NEW" <<'EOF'
PK_EG_EPOCH=7
# epoch 7: real Polymarket FAK entries; each fill sold by a real FAK 5 s later
# (3 ticks under the bid, never under the entry less 10¢, retried 10 s), no hedge.
PK_EG_KG_LIVE=yes
PK_EG_KG_LIVE_CONFIRM=yes
PK_EG_KG_HEDGE=no
PK_EG_KG_LIVE_EXIT=yes
PK_EG_KG_EXIT_MS=5000
PK_EG_KG_PROBE_MS=1000,2000,10000
PK_EG_KG_EXIT_TICKS=3
PK_EG_KG_EXIT_MAX_LOSS=0.10
PK_EG_KG_EXIT_RETRY_MS=10000
PK_EG_KG_ASSETS=BTC,ETH,SOL,XRP
PK_EG_KG_SIZE=kelly_c
# phase A: $5 a trade, $25 open, −$10 a day (phase B changes only these three)
PK_EG_KG_TRADE_USD=5
PK_EG_KG_MAX_OPEN_COST_USD=25
PK_EG_KG_DAY_LOSS_USD=10
EOF
chmod 640 "$NEW"
chown root:pkeg "$NEW"

# 2. The new binary signs in from here and the wallet covers a trade (no order sent).
install -o pkeg -g pkeg -m 755 "$SRC" "$BIN.epoch7"
sudo -u pkeg bash -c "cd /opt/pk-endgame && set -a && . $NEW && . /etc/pk-endgame/poly.env && . /etc/pk-endgame/kalshi.env && set +a && $BIN.epoch7 check-kg"

# 3. Archive epoch 5 (state, settings, binary) and start epoch 7 on a fresh state.
systemctl stop pk-endgame
mv data/state/endgame "data/state/endgame.epoch5-$STAMP"
install -d -o pkeg -g pkeg -m 750 data/state/endgame
cp "$BIN" "$BIN.epoch5"
cp /etc/pk-endgame.env "/etc/pk-endgame.env.epoch5-$STAMP"
mv "$NEW" /etc/pk-endgame.env
install -o pkeg -g pkeg -m 755 "$BIN.epoch7" "$BIN"
sed -i 's/^Description=.*/Description=pk-endgame epoch 7: kg LIVE (Polymarket FAK in, FAK out at 5 s, unhedged; BTC ETH SOL XRP), the rest paper; page on 127.0.0.1:8095/' \
  /etc/systemd/system/pk-endgame.service
systemctl daemon-reload
systemctl start pk-endgame
sleep 8
systemctl is-active pk-endgame
journalctl -u pk-endgame --since "-1min" --no-pager | grep -E "kg LIVE|error|Error" | tail -5
echo "epoch 7 LIVE since $STAMP; epoch 5 archived in data/state/endgame.epoch5-$STAMP"
echo "rollback: systemctl stop pk-endgame; cp $BIN.epoch5 $BIN; mv /etc/pk-endgame.env.epoch5-$STAMP /etc/pk-endgame.env; rm -r data/state/endgame; mv data/state/endgame.epoch5-$STAMP data/state/endgame; systemctl start pk-endgame"
