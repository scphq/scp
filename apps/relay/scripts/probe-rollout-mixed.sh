#!/usr/bin/env bash
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"
head=$(git rev-parse --verify HEAD)
base=$(git rev-parse --verify "${1:-$(git merge-base HEAD origin/main)}^{commit}")
legacy=$(git rev-parse --verify 'af292d18^{commit}')
tmp=$(mktemp -d)
cleanup() {
  for tree in "$tmp/old" "$tmp/new"; do
    if [[ -f "$tree/.git" ]]; then git worktree remove --force "$tree" >&2; fi
  done
  rm -rf -- "$tmp"
}
trap cleanup EXIT
install_tree() {
  git worktree add --detach "$1" "$2" >&2
  (cd "$1" && bun install --frozen-lockfile) >&2
}
install_tree "$tmp/new" "$head"
run_probe() {
  local commit="$1" mode=unfenced
  install_tree "$tmp/old" "$commit"
  if grep -q 'this.checkWriter()' "$tmp/old/packages/core/src/objectives.ts"; then mode=fenced; fi
  cp "$tmp/new/apps/relay/test/worker/rollout-entry.ts" "$tmp/old/apps/relay/test/worker/rollout-entry.ts"
  (cd "$tmp/new/apps/relay" && bun run ./test/rollout-mixed.probe.ts "$tmp/old" "$tmp/store-$commit" "$head" "$commit" "$mode")
  git worktree remove --force "$tmp/old" >&2
}
run_probe "$base"
if [[ "$legacy" != "$base" ]]; then run_probe "$legacy"; fi
