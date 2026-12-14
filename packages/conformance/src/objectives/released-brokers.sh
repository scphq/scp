#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 || -z $1 ]]; then
  echo "usage: $0 OUTPUT_DIR" >&2
  exit 2
fi
mkdir -p -- "$1"
out=$(cd -- "$1" && pwd -P)
root=$(git rev-parse --show-toplevel)
cd "$root"
scratch=$(mktemp -d /tmp/scp-released.XXXXXXXX)

cleanup() {
  local tree status=$?
  for tree in "$scratch"/*; do
    if [[ -f "$tree/.git" ]]; then
      git worktree remove --force "$tree" || status=1
    fi
  done
  rmdir "$scratch" || status=1
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

build_native() (
  local tree=$1 tag=$2 sha=$3 output=$4 digest
  shift 4
  cd "$tree/crates"
  export CARGO_TARGET_DIR="$PWD/target"
  cargo build --locked --bin scp-broker "$@"
  cp "$CARGO_TARGET_DIR/debug/scp-broker" "$output"
  test -s "$output" && test -x "$output" || exit 1
  digest=$(sha256sum < "$output")
  printf 'tag=%s sha=%s sha256=%s path=%s\n' "$tag" "$sha" "${digest%% *}" "$output"
)

build_release() {
  local version=$1 expected=$2 tag="@scp-dev/cli@$1" tree="$scratch/$1" sha
  sha=$(git rev-parse --verify "refs/tags/$tag^{commit}")
  if [[ $sha != "$expected" ]]; then
    echo "$tag resolved to $sha, expected $expected" >&2
    exit 1
  fi
  git worktree add --detach "$tree" "$sha"
  build_native "$tree" "$tag" "$sha" "$out/scp-broker-$version"
  build_native "$tree" "$tag" "$sha" "$out/scp-broker-$version-turso" --features turso
}

build_release 2.0.1 550f59e034d44dcc0b7e461af5042bc03c004a32
build_release 2.1.0 0929e1b84b26155a1662f9f96ac703770b53899a
build_release 2.2.0 c348837b3c19bdfe413e208d90a555cadd3c3b9a
