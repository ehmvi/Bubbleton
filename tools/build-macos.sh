#!/usr/bin/env bash
# Builds the universal Mac archive in dist/ and checks the app it holds. Needs a Mac with rustup.
set -euo pipefail
cd "$(dirname "$0")/.."
targets=(aarch64-apple-darwin x86_64-apple-darwin)
rustup toolchain install
rustup target add "${targets[@]}"
for target in "${targets[@]}"; do cargo build --locked --release --target "$target"; done
tools/package-macos.sh
extracted=$(mktemp -d)
trap 'rm -rf "$extracted"' EXIT
ditto -x -k "dist/bubbleton-$(tools/version.sh)-universal-macos.zip" "$extracted"
codesign --verify --strict "$extracted/Bubbleton.app"
test "$("$extracted/Bubbleton.app/Contents/MacOS/Bubbleton" --probe-vst3 /missing.vst3)" = '[]'
