#!/usr/bin/env bash
# Makes the release archive from a release build (cargo build --release):
#   dist/bubbleton-<version>-x86_64-linux.tar.gz  and  the same name with .sha256
# The archive unpacks over a prefix:  tar -xzf <archive> -C ~/.local --strip-components=1
# BIN=<path> uses another binary than target/release/bubbleton.
set -eu
cd "$(dirname "$0")/.."
VERSION=$(tools/version.sh)
BIN=${BIN:-${CARGO_TARGET_DIR:-target}/release/bubbleton}
NAME=bubbleton-$VERSION-x86_64-linux
D=dist/$NAME
rm -rf "$D" "dist/$NAME.tar.gz" "dist/$NAME.tar.gz.sha256"
install -Dm755 "$BIN" "$D/bin/bubbleton"
strip "$D/bin/bubbleton"
install -Dm644 packaging/bubbleton.desktop "$D/share/applications/bubbleton.desktop"
for n in 16 22 24 32 48 64 128 256; do
  install -Dm644 "packaging/icons/$n.png" "$D/share/icons/hicolor/${n}x$n/apps/bubbleton.png"
done
install -Dm644 README.md "$D/share/doc/bubbleton/README.md"
install -Dm644 CHANGELOG.md "$D/share/doc/bubbleton/CHANGELOG.md"
install -Dm644 docs/details.md "$D/share/doc/bubbleton/docs/details.md"
install -Dm644 assets/fonts/LICENSE.md "$D/share/doc/bubbleton/SourceSans3-LICENSE.md"
install -Dm644 docs/screenshot.png "$D/share/doc/bubbleton/docs/screenshot.png"
tar -C dist --owner=0 --group=0 --numeric-owner --sort=name -czf "dist/$NAME.tar.gz" "$NAME"
(cd dist && sha256sum "$NAME.tar.gz" > "$NAME.tar.gz.sha256")
rm -rf "$D"
ls -l "dist/$NAME.tar.gz" "dist/$NAME.tar.gz.sha256"
