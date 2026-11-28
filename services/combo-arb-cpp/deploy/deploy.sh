#!/usr/bin/env bash
# Deploys cmb to one host from a git bundle (the hosts need no GitHub access
# for the repo; HiGHS comes from github.com at configure time, or from a
# vendored copy via FETCHCONTENT_SOURCE_DIR_HIGHS).
#
#   deploy/deploy.sh <ssh-host> <poly|kalshi> [--no-restart]
#
# On the host: fetch the bundle into /opt/cmb/src, build release, run ctest and
# cmb_check, then swap the binaries into /opt/cmb/bin (the previous ones are
# kept as *.prev) and restart the app. Any failing step stops before the swap.
set -euo pipefail
host="${1:?ssh host}"
venue="${2:?poly or kalshi}"
restart="${3:-}"
[[ "$venue" == poly || "$venue" == kalshi ]] || { echo "venue must be poly or kalshi" >&2; exit 2; }
repo="$(git rev-parse --show-toplevel)"
branch="$(git rev-parse --abbrev-ref HEAD)"
bundle="$(mktemp -t cmb-XXXX.bundle)"
trap 'rm -f "$bundle"' EXIT
git -C "$repo" bundle create "$bundle" "$branch" >/dev/null
scp -q "$bundle" "$host:/tmp/cmb.bundle"
ssh "$host" BRANCH="$branch" VENUE="$venue" RESTART="$restart" 'bash -s' <<'REMOTE'
set -euo pipefail
sudo install -d -o cmb -g cmb /opt/cmb /opt/cmb/bin "/var/lib/cmb-${VENUE}"
cd /opt/cmb
if [[ ! -d src/.git ]]; then sudo -u cmb git clone -q /tmp/cmb.bundle src; fi
cd src
sudo -u cmb git fetch -q /tmp/cmb.bundle "$BRANCH:refs/remotes/bundle/$BRANCH"
sudo -u cmb git checkout -q -B "$BRANCH" "refs/remotes/bundle/$BRANCH"
cd services/combo-arb-cpp
sudo -u cmb cmake --preset release >/dev/null
sudo -u cmb cmake --build --preset release -j"$(nproc)"
sudo -u cmb ctest --preset release --output-on-failure
sudo -u cmb ./build/release/cmb_check --env "/etc/cmb-${VENUE}.env"
for b in "cmb_${VENUE}" cmb_catalog cmb_replay cmb_check; do
  [[ -f "/opt/cmb/bin/$b" ]] && sudo cp -p "/opt/cmb/bin/$b" "/opt/cmb/bin/$b.prev"
  sudo install -o cmb -g cmb -m 755 "build/release/$b" "/opt/cmb/bin/$b"
done
sudo install -o cmb -g cmb -m 755 deploy/cmb-alert.sh /opt/cmb/bin/cmb-alert.sh
sudo install -m 644 "deploy/systemd/cmb-${VENUE}.service" deploy/systemd/cmb-catalog-*@.service \
  deploy/systemd/cmb-catalog-*@.timer /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now "cmb-catalog-full@${VENUE}.timer" "cmb-catalog-incr@${VENUE}.timer"
if [[ "$RESTART" != "--no-restart" ]]; then sudo systemctl enable "cmb-${VENUE}" && sudo systemctl restart "cmb-${VENUE}"; fi
echo "deployed $(git rev-parse --short HEAD) to $(hostname -s) (${VENUE})"
REMOTE
