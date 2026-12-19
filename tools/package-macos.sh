#!/usr/bin/env bash
# Package the two macOS release builds as one ad-hoc signed universal app.
set -eu
cd "$(dirname "$0")/.."
version=$(tools/version.sh)
target=${CARGO_TARGET_DIR:-target}
archive="bubbleton-$version-universal-macos.zip"
mkdir -p dist
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
app="$stage/Bubbleton.app"
lipo -create "$target/aarch64-apple-darwin/release/bubbleton" "$target/x86_64-apple-darwin/release/bubbleton" -output "$stage/Bubbleton"
lipo "$stage/Bubbleton" -verify_arch arm64 x86_64
bash packaging/macos-bundle.sh "$stage/Bubbleton" "$app" "$version"
plutil -lint "$app/Contents/Info.plist"
codesign --force --sign - "$app"
codesign --verify --strict "$app"
ditto -c -k --keepParent "$app" "dist/$archive"
(cd dist && shasum -a 256 "$archive" > "$archive.sha256")
