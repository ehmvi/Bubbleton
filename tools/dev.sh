#!/usr/bin/env bash
# Build and test the working tree with Cargo or the pinned Nix dev shell.
set -euo pipefail
cd "$(dirname "$0")/.."
case "${1:-}" in
  run|check) ;;
  *) echo "usage: tools/dev.sh run|check" >&2; exit 2 ;;
esac
if ! command -v cargo >/dev/null && command -v nix >/dev/null; then
  # Only the toolchain comes from HEAD. Build the working tree, including local edits.
  # Keep ignored build outputs and user data out of the Nix store.
  shell=$(mktemp -d)
  trap 'rm -rf "$shell"' EXIT
  git archive HEAD | tar -xf - -C "$shell"
  nix develop "path:$shell" -c "$PWD/tools/dev.sh" "$1"
  exit
fi
export PIPEWIRE_REMOTE=bubbleton-dev-none JACK_NO_START_SERVER=1
if [[ $1 == check ]]; then
  cargo fmt --check
  cargo clippy --all-targets --locked -- -D warnings
  cargo test --locked
  tools/test-release.sh
  exit
fi

profile="$PWD/target/dev-profile"
export XDG_CONFIG_HOME="$profile/config" XDG_CACHE_HOME="$profile/cache"
export BUBBLETON_INSTANCE=dev
exec cargo run --locked --bin bubbleton
