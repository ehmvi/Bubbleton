#!/usr/bin/env bash
# Puts the four free plugins the plugin tests load under fixtures/plugins (as links into the
# Nix store, from the nixpkgs revision the flake pins). Nothing is installed system-wide.
# Without them, the tests that need a real plugin skip themselves.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$ROOT/fixtures/plugins"
for p in zam-plugins dexed dragonfly-reverb wolf-shaper; do
  nix build --inputs-from "path:$ROOT" "nixpkgs#$p" --out-link "$ROOT/fixtures/plugins/$p"
  echo "fixtures/plugins/$p -> $(readlink "$ROOT/fixtures/plugins/$p")"
done
