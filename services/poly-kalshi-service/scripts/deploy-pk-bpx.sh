#!/usr/bin/env bash
# Deploy pk-bpx to the Azure bpx host from a laptop checkout.
#
#   scripts/deploy-pk-bpx.sh backpack@<host> [-i ~/.ssh/key] [--restart]
#
# Ships the committed HEAD as a git bundle (the host needs no GitHub access),
# builds pk-bpx, pk-bpx-watchdog and pk-unit-alert in release on the host,
# installs the systemd units and the chrony PTP config, and restarts the
# services only with --restart. It never copies, reads or edits .env.bpx: the
# Backpack key is created on the host by hand (RUNBOOK.md §2).
set -euo pipefail

HOST="${1:?usage: deploy-pk-bpx.sh backpack@host [-i key] [--restart]}"
shift
SSH_OPTS=(-o StrictHostKeyChecking=accept-new)
RESTART=no
while [ $# -gt 0 ]; do
  case "$1" in
    -i) SSH_OPTS+=(-i "$2"); shift 2 ;;
    --restart) RESTART=yes; shift ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
done

cd "$(git rev-parse --show-toplevel)"
if ! git diff --quiet HEAD -- services/poly-kalshi-service infra; then
  echo "uncommitted changes under services/poly-kalshi-service or infra: commit first (the host runs HEAD only)" >&2
  exit 1
fi
REV="$(git rev-parse HEAD)"
BRANCH="$(git rev-parse --abbrev-ref HEAD)"
BUNDLE="$(mktemp -d)/pk-bpx.bundle"
git bundle create "$BUNDLE" HEAD "$BRANCH" >/dev/null
echo "bundle $REV ($BRANCH) → $HOST"
scp "${SSH_OPTS[@]}" -q "$BUNDLE" "$HOST:/tmp/pk-bpx.bundle"

ssh "${SSH_OPTS[@]}" "$HOST" REV="$REV" BRANCH="$BRANCH" RESTART="$RESTART" 'bash -s' <<'REMOTE'
set -euo pipefail
REPO="$HOME/trading-algos"
SVC="$REPO/services/poly-kalshi-service"
if [ ! -d "$REPO/.git" ]; then
  git clone -q /tmp/pk-bpx.bundle "$REPO"
fi
cd "$REPO"
git fetch -q /tmp/pk-bpx.bundle "+$BRANCH:refs/remotes/bundle/$BRANCH"
git checkout -q --detach "$REV"
rm -f /tmp/pk-bpx.bundle
echo "host at $(git rev-parse --short HEAD)"

# Toolchain: rustup in the user's home (installed by RUNBOOK §1).
export PATH="$HOME/.cargo/bin:$PATH"
cd "$SVC"
cargo build --release -p pk-bpx -p pk-status --bins
mkdir -p data logs
chmod 0700 data logs

if [ -f .env.bpx ]; then
  mode="$(stat -c %a .env.bpx)"
  [ "$mode" = 600 ] || { echo ".env.bpx is mode $mode: chmod 0600 .env.bpx" >&2; exit 1; }
else
  echo "NOTE: .env.bpx is missing: cp .env.example.bpx .env.bpx && chmod 0600 .env.bpx, then add the key by hand"
fi

sudo install -m 0644 "$REPO/infra/systemd/pk-bpx.service" "$REPO/infra/systemd/pk-bpx-watchdog.service" \
  "$REPO/infra/systemd/pk-unit-alert-bpx@.service" /etc/systemd/system/
# Current Azure Ubuntu images already carry the PHC refclock; add ours only if missing.
if [ -d /etc/chrony/conf.d ] && ! grep -rqs "refclock PHC /dev/ptp_hyperv" /etc/chrony/chrony.conf /etc/chrony/conf.d; then
  sudo install -m 0644 "$REPO/infra/chrony/azure-ptp.conf" /etc/chrony/conf.d/azure-ptp.conf
  sudo systemctl restart chrony
fi
sudo systemctl daemon-reload
sudo systemctl enable pk-bpx-watchdog.service pk-bpx.service >/dev/null

if [ "$RESTART" = yes ]; then
  sudo systemctl restart pk-bpx-watchdog.service
  sudo systemctl restart pk-bpx.service
  sleep 3
  systemctl --no-pager --lines=0 status pk-bpx.service pk-bpx-watchdog.service || true
  curl -fsS "http://127.0.0.1:${PK_BPX_PORT:-8058}/health/live" && echo
else
  echo "built and installed; not restarted (pass --restart)"
fi
REMOTE
