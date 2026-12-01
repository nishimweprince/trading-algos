#!/usr/bin/env bash
# Deploy sx-live (sxp-live, the live SX trader) to the Dublin host. Run it from the laptop,
# inside the repo, on the branch you want to ship.
#
#   services/sx-paper/deploy/deploy-dublin.sh HOST [options]
#
# Options:
#   -i KEY            ssh identity file
#   -u USER           ssh user (default: ec2-user; root is fine too)
#   --env-file FILE   upload FILE as /etc/sx-live.env (root 600). Otherwise the file must
#                     already exist on the host (see DUBLIN.md §3). Secrets are never echoed.
#   --mode MODE       set SXL_MODE=shadow|live in /etc/sx-live.env before (re)starting
#   --preset NAME     set SXL_ARGS="--preset NAME" (standard | micro) in /etc/sx-live.env
#   --smoke           run sxp-live-smoke on the host after installing, before (re)starting
#   --no-restart      install only; leave the running service alone
#
# What it does:
#   1. ships the current commit as a git bundle, with dependencies pinned from uv.lock
#      (no GitHub access is needed on the host)
#   2. on first run: creates user sxl and installs git and uv
#   3. checks out the commit into /opt/sx-live/repo and installs into /opt/sx-live/venv
#   4. checks that /etc/sx-live.env has the variables MODE needs (names only)
#   5. checks the Polymarket geoblock from the host
#   6. installs sx-live.service and restarts it
#
# A restart is safe: SIGTERM makes the trader cancel every SX order before it exits, and the
# new process cancels everything again before it quotes. A kill set on the panel
# (/var/lib/sx-live/KILL) survives a deploy.
set -euo pipefail

HOST="" ; KEY="" ; USER_="ec2-user" ; ENV_FILE="" ; MODE="" ; PRESET="" ; SMOKE=0 ; RESTART=1
while [[ $# -gt 0 ]]; do
  case "$1" in
    -i) KEY="$2"; shift 2 ;;
    -u) USER_="$2"; shift 2 ;;
    --env-file) ENV_FILE="$2"; shift 2 ;;
    --mode) MODE="$2"; shift 2 ;;
    --preset) PRESET="$2"; shift 2 ;;
    --smoke) SMOKE=1; shift ;;
    --no-restart) RESTART=0; shift ;;
    -h|--help) sed -n '2,30p' "$0"; exit 0 ;;
    -*) echo "unknown option $1" >&2; exit 2 ;;
    *) HOST="$1"; shift ;;
  esac
done
[[ -n "$HOST" ]] || { echo "usage: $0 HOST [-i key] [-u user] [--env-file f] [--mode shadow|live] [--smoke] [--no-restart]" >&2; exit 2; }
[[ -z "$MODE" || "$MODE" == shadow || "$MODE" == live ]] || { echo "--mode must be shadow or live" >&2; exit 2; }
[[ -z "$PRESET" || "$PRESET" == standard || "$PRESET" == micro ]] || { echo "--preset must be standard or micro" >&2; exit 2; }
[[ -z "$ENV_FILE" || -f "$ENV_FILE" ]] || { echo "no such env file: $ENV_FILE" >&2; exit 2; }

ROOT="$(git rev-parse --show-toplevel)"
cd "$ROOT"
BRANCH="$(git rev-parse --abbrev-ref HEAD)"
COMMIT="$(git rev-parse --short HEAD)"
COMMIT_FULL="$(git rev-parse HEAD)"
if ! git diff --quiet || ! git diff --cached --quiet; then
  echo "uncommitted changes: commit first (the host runs exactly $COMMIT)" >&2
  exit 1
fi

SSH=(ssh -o StrictHostKeyChecking=accept-new)
SCP=(scp -q -o StrictHostKeyChecking=accept-new)
if [[ -n "$KEY" ]]; then SSH+=(-i "$KEY"); SCP+=(-i "$KEY"); fi
TARGET="$USER_@$HOST"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
echo "==> bundle $BRANCH @ $COMMIT"
git bundle create -q "$WORK/sx-live.bundle" "$BRANCH"
uv export --package sx-paper --frozen --no-dev --no-emit-project --no-hashes -q -o "$WORK/requirements.txt"
cp services/sx-paper/deploy/sx-live.service "$WORK/"

echo "==> upload to $TARGET"
# start from an empty upload dir: a leftover sx-live.env from a failed run must never be
# re-installed over the secrets on the host
"${SSH[@]}" "$TARGET" 'rm -rf /tmp/sx-live-deploy && mkdir -m 700 /tmp/sx-live-deploy'
"${SCP[@]}" "$WORK/sx-live.bundle" "$WORK/requirements.txt" "$WORK/sx-live.service" "$TARGET:/tmp/sx-live-deploy/"
if [[ -n "$ENV_FILE" ]]; then
  "${SCP[@]}" "$ENV_FILE" "$TARGET:/tmp/sx-live-deploy/sx-live.env"
fi

echo "==> install on host"
SUDO="sudo"
[[ "$USER_" == root ]] && SUDO=""
if [[ -n "$SUDO" ]]; then
  "${SSH[@]}" "$TARGET" "sudo -n true" || { echo "need passwordless sudo for $USER_ on $HOST (or use -u root)" >&2; exit 1; }
fi
"${SSH[@]}" "$TARGET" "$SUDO env BRANCH='$BRANCH' COMMIT='$COMMIT' COMMIT_FULL='$COMMIT_FULL' MODE='$MODE' PRESET='$PRESET' SMOKE='$SMOKE' RESTART='$RESTART' bash -s" <<'REMOTE'
set -euo pipefail
D=/tmp/sx-live-deploy
APP=/opt/sx-live
trap 'rm -rf "$D"' EXIT  # also on failure

# --- first run: packages, user, uv
if ! command -v git >/dev/null; then
  if command -v dnf >/dev/null; then dnf -y -q install git; else apt-get -qq update && apt-get -qq -y install git; fi
fi
id sxl >/dev/null 2>&1 || useradd --system --home-dir "$APP" --shell /usr/sbin/nologin sxl
mkdir -p "$APP"
if ! command -v uv >/dev/null && [ ! -x /usr/local/bin/uv ]; then
  curl -LsSf https://astral.sh/uv/install.sh | env UV_INSTALL_DIR=/usr/local/bin INSTALLER_NO_MODIFY_PATH=1 sh >/dev/null
fi
UV="$(command -v uv || echo /usr/local/bin/uv)"
export UV_PYTHON_INSTALL_DIR="$APP/python" UV_CACHE_DIR="$APP/.uv-cache"

# --- code: exactly the shipped commit
cp "$D/sx-live.bundle" "$APP/sx-live.bundle"
if [ ! -d "$APP/repo/.git" ]; then
  git clone -q -b "$BRANCH" "$APP/sx-live.bundle" "$APP/repo"
else
  G=(git -c safe.directory="$APP/repo" -C "$APP/repo")  # the repo is owned by sxl
  "${G[@]}" fetch -q "$APP/sx-live.bundle" "$BRANCH"
  "${G[@]}" checkout -q -B "$BRANCH" FETCH_HEAD
  "${G[@]}" reset -q --hard FETCH_HEAD
fi
# full hashes: the host's short hash can be a different length from the laptop's
[ "$(git -c safe.directory="$APP/repo" -C "$APP/repo" rev-parse HEAD)" = "$COMMIT_FULL" ] || { echo "checkout mismatch" >&2; exit 1; }

# --- venv with uv.lock's versions, then the package itself
[ -x "$APP/venv/bin/python" ] || "$UV" venv -q --python 3.12 "$APP/venv"
VIRTUAL_ENV="$APP/venv" "$UV" pip install -q -r "$D/requirements.txt"
VIRTUAL_ENV="$APP/venv" "$UV" pip install -q --no-deps --reinstall-package sx-paper "$APP/repo/services/sx-paper"
"$APP/venv/bin/python" -c "import eth_keys; b=type(eth_keys.KeyAPI().backend).__name__; assert 'CoinCurve' in b, b" \
  || { echo "coincurve backend missing: signing would be ~15x slower" >&2; exit 1; }
"$APP/venv/bin/python" -c "import polymarket.version as v; print('    polymarket-client', v.__version__)" \
  || { echo "polymarket-client missing: the Polymarket hedge leg cannot sign" >&2; exit 1; }
echo "$COMMIT $(date -u +%FT%TZ)" > "$APP/BUILD"
chown -R sxl:sxl "$APP"

# --- secrets file
if [ -f "$D/sx-live.env" ]; then
  install -m 600 -o root -g root "$D/sx-live.env" /etc/sx-live.env
  echo "    /etc/sx-live.env installed from --env-file"
fi
[ -f /etc/sx-live.env ] || { echo "/etc/sx-live.env missing: create it (DUBLIN.md §3) or pass --env-file" >&2; exit 1; }
chmod 600 /etc/sx-live.env
if [ -n "$MODE" ]; then
  if grep -q '^SXL_MODE=' /etc/sx-live.env; then sed -i "s/^SXL_MODE=.*/SXL_MODE=$MODE/" /etc/sx-live.env
  else echo "SXL_MODE=$MODE" >> /etc/sx-live.env; fi
fi
if [ -n "$PRESET" ]; then
  if grep -q '^SXL_ARGS=' /etc/sx-live.env; then sed -i "s/^SXL_ARGS=.*/SXL_ARGS=\"--preset $PRESET\"/" /etc/sx-live.env
  else echo "SXL_ARGS=\"--preset $PRESET\"" >> /etc/sx-live.env; fi
fi
CUR_MODE="$(sed -n 's/^SXL_MODE=//p' /etc/sx-live.env | tail -1)"
[ "$CUR_MODE" = shadow ] || [ "$CUR_MODE" = live ] || { echo "SXL_MODE must be shadow or live (got '$CUR_MODE')" >&2; exit 1; }
need=""  # shadow runs without keys (without SX_API_KEY it skips the SX books)
[ "$CUR_MODE" = live ] && need="SX_API_KEY SX_PRIVATE_KEY PM_PRIVATE_KEY PM_FUNDER SX_LIVE_UI_TOKEN"
missing=""
for v in $need; do grep -q "^$v=." /etc/sx-live.env || missing="$missing $v"; done
[ -z "$missing" ] || { echo "/etc/sx-live.env lacks:$missing (required for SXL_MODE=$CUR_MODE)" >&2; exit 1; }
grep -q '^SX_LIVE_UI_TOKEN=.' /etc/sx-live.env || echo "    note: no SX_LIVE_UI_TOKEN, so the panel's Kill and Arm buttons are disabled"
grep -q '^SX_API_KEY=.' /etc/sx-live.env || echo "    note: no SX_API_KEY, so shadow ignores SX's best price"
echo "    extra args: $(sed -n 's/^SXL_ARGS=//p' /etc/sx-live.env | tail -1)"
echo "    env ok for SXL_MODE=$CUR_MODE"

# --- Polymarket geoblock from this host (orders only; matters for live)
GEO="$(curl -s --max-time 10 https://polymarket.com/api/geoblock || true)"
GEO_CC="$(echo "$GEO" | sed -n 's/.*"country":"\([A-Za-z]*\)".*/\1/p' | tr a-z A-Z)"
if echo "$GEO" | grep -q '"blocked":true'; then
  case " IE JP KR MT NL " in
    *" $GEO_CC "*)
      # Close-only on the frontend only; the API accepts orders (pm_trade.API_OK_COUNTRIES).
      echo "    Polymarket geoblock: website-only block for $GEO_CC, API orders allowed" ;;
    *)
      echo "    Polymarket GEOBLOCKED from this host: $GEO" >&2
      [ "$CUR_MODE" = live ] && exit 1 ;;
  esac
else
  echo "    Polymarket geoblock: not blocked"
fi

# --- smoke (real accounts, no position taken)
if [ "$SMOKE" = 1 ]; then
  # The running trader would keep refreshing the account heartbeat and spoil the lapse test.
  # Stopping it cancels its SX orders first.
  if systemctl is-active -q sx-live 2>/dev/null; then
    echo "==> stopping sx-live for the smoke test"
    systemctl stop sx-live
  fi
  echo "==> sxp-live-smoke (posts and cancels one \$5 SX order nobody would take)"
  LOG="$APP/smoke-$(date -u +%Y%m%dT%H%MZ).log"
  ( set -a; . /etc/sx-live.env; set +a; cd "$APP"; "$APP/venv/bin/sxp-live-smoke" ) 2>&1 | tee "$LOG" || true
  if grep -q "FAIL\|Traceback" "$LOG" || ! grep -q "OK" "$LOG"; then
    echo "smoke test FAILED (see $LOG): service left stopped" >&2
    exit 1
  fi
  echo "    smoke ok"
fi

# --- service
install -m 644 "$D/sx-live.service" /etc/systemd/system/sx-live.service
systemctl daemon-reload
if [ "$RESTART" = 1 ]; then
  systemctl enable -q sx-live
  systemctl restart sx-live
  echo "==> sx-live restarted ($CUR_MODE); waiting for the panel"
  for _ in $(seq 1 45); do
    curl -s --max-time 2 http://127.0.0.1:8093/api/state >/tmp/sx-live-state.json 2>/dev/null && break
    sleep 2
  done
  if [ -s /tmp/sx-live-state.json ]; then
    python3 - <<'PY' 2>/dev/null || cat /tmp/sx-live-state.json | head -c 400
import json
s = json.load(open("/tmp/sx-live-state.json"))
f = s["feeds"]
print(f"    mode={s['mode']} killed={s['killed']} healthy={s['healthy']} ({s['health']})")
print(f"    preset={s.get('preset')} strategies={s['strategies']} cash={s.get('cash')}")
print(f"    mapped outcomes={f['catalog_rows']} pm books={f['pm_books']}/{f['pm_tokens']} sx events={f['sx_events']} account={f['account']}")
PY
  else
    echo "    panel not answering yet; see: journalctl -u sx-live -n 50" >&2
  fi
  rm -f /tmp/sx-live-state.json
else
  echo "==> installed; service not restarted (--no-restart)"
fi
rm -rf "$D"
REMOTE

echo "==> done: $COMMIT on $HOST"
echo "    panel: ssh ${KEY:+-i $KEY }-L 8093:127.0.0.1:8093 $TARGET   then open http://localhost:8093"
echo "    logs:  ssh ${KEY:+-i $KEY }$TARGET sudo journalctl -u sx-live -f"
