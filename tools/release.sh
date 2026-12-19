#!/usr/bin/env bash
# Prepares a release: sets the version, dates the changelog notes, commits and tags.
# Pushes nothing. See docs/releasing.md.
#   tools/release.sh 0.2.0
set -eu
cd "$(dirname "$0")/.."
V=${1:?usage: tools/release.sh <version, without the v>}
if ! printf '%s\n' "$V" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$'; then
  echo "not a version number: $V (expected for example 0.2.0)" >&2
  exit 2
fi
if [ -n "$(git status --porcelain)" ]; then
  echo "commit or stash your changes first" >&2
  exit 1
fi
if git rev-parse -q --verify "refs/tags/v$V" > /dev/null; then
  echo "the tag v$V already exists" >&2
  exit 1
fi
if ! tools/changelog.sh Unreleased > /dev/null 2>&1; then
  echo 'write the notes under "## [Unreleased]" in CHANGELOG.md first' >&2
  exit 1
fi
sed -i '/^\[package\]/,/^\[/s/^version = ".*"/version = "'"$V"'"/' Cargo.toml
# Brings the version of the package in Cargo.lock in line; touches no dependency.
cargo update --workspace --offline --quiet || cargo update --workspace --quiet
sed -i "s/^## \[Unreleased\]\$/## [Unreleased]\n\n## [$V] - $(date +%Y-%m-%d)/" CHANGELOG.md
git add Cargo.toml Cargo.lock CHANGELOG.md
git commit --quiet -m "chore(release): $V"
git tag -a "v$V" -m "Bubbleton $V"
echo "Committed and tagged v$V. To publish:  git push origin main v$V"
