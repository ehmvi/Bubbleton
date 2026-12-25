#!/usr/bin/env bash
# Runs a command from the current folder in the pinned Nix dev shell:
#   tools/nix-shell.sh cargo test --lib
# Nix copies a path: flake into its store whole, ignored files included, so `nix develop path:.`
# would copy gigabytes of target/ after every build. This hands it the committed files only.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
flake=$(mktemp -d)
trap 'rm -rf "$flake"' EXIT
git -C "$root" archive HEAD | tar -xf - -C "$flake"
nix develop "path:$flake" -c "$@"
