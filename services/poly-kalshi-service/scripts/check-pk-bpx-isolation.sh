#!/usr/bin/env bash
# pk-bpx must not change anything the existing services build.
#   1. `cargo tree -p pk-trader` is identical at the merge-base with main and here.
#   2. pk-bpx does not depend on pk-exec, pk-feeds or pk-trader (pk-core arrives via pk-svc: allowed).
#   3. No workspace crate depends on pk-bpx.
# Read-only: uses a temporary git worktree for the baseline. Exit 1 on any difference.
set -euo pipefail
cd "$(dirname "$0")/.."
SVC="$PWD"
REPO="$(git rev-parse --show-toplevel)"
REL="${SVC#"$REPO"/}"
BASE="${1:-$(git merge-base HEAD origin/main 2>/dev/null || git merge-base HEAD main)}"
TMP="$(mktemp -d)"
trap 'git -C "$REPO" worktree remove --force "$TMP/wt" >/dev/null 2>&1 || true; rm -rf "$TMP"' EXIT

tree() { (cd "$1" && cargo tree -p pk-trader --offline -e normal,build --prefix none --no-dedupe 2>/dev/null | sed -e 's/ (\*)$//' -e 's# (/[^)]*)$##' | sort -u); }

git -C "$REPO" worktree add --detach "$TMP/wt" "$BASE" >/dev/null 2>&1
tree "$TMP/wt/$REL" > "$TMP/before.txt"
tree "$SVC" > "$TMP/after.txt"
fail=0
if ! diff -u "$TMP/before.txt" "$TMP/after.txt"; then
  echo "FAIL: pk-trader's dependency tree changed vs $BASE"; fail=1
else
  echo "ok: pk-trader tree identical to $BASE ($(wc -l < "$TMP/after.txt") packages)"
fi
if cargo tree -p pk-bpx --offline -e normal --prefix none | grep -E '^(pk-exec|pk-feeds|pk-trader) '; then
  echo "FAIL: pk-bpx depends on a trading crate above"; fail=1
else
  echo "ok: pk-bpx has no pk-exec / pk-feeds / pk-trader"
fi
dependents="$(cargo tree -i pk-bpx --workspace --offline -e normal --prefix none --depth 1 | grep -v '^pk-bpx ' || true)"
if [ -n "$dependents" ]; then
  echo "FAIL: crates depend on pk-bpx:"; echo "$dependents"; fail=1
else
  echo "ok: nothing depends on pk-bpx"
fi
exit $fail
