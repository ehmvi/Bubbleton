#!/usr/bin/env bash
# Prepare a local commit. Only tools/publish.sh pushes a release tag.
set -euo pipefail
cd "$(dirname "$0")/.."
version=${1:?usage: tools/release.sh <version, without the v>}
if [[ ! $version =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$ ]]; then
  echo "Expected a version like 0.2.0 or 0.2.0-rc.1" >&2
  exit 2
fi
if [[ -n $(git status --porcelain) ]]; then
  echo "Commit or stash your changes first." >&2
  exit 1
fi
if git rev-parse -q --verify "refs/tags/v$version" >/dev/null || grep -Fq "## [$version]" CHANGELOG.md; then
  echo "Version $version already exists." >&2
  exit 1
fi
tools/changelog.sh Unreleased >/dev/null

# Stage changes outside the checkout so a failed version update leaves it clean.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
sed '/^\[package\]/,/^\[/s/^version = ".*"/version = "'"$version"'"/' Cargo.toml > "$tmp/Cargo.toml"
sed '/^name = "bubbleton"$/{
  n
  s/^version = ".*"/version = "'"$version"'"/
}' Cargo.lock > "$tmp/Cargo.lock"
awk -v v="$version" -v date="$(date +%Y-%m-%d)" '
  { print }
  /^## \[Unreleased\]$/ { print "\n## [" v "] - " date }
' CHANGELOG.md > "$tmp/CHANGELOG.md"

files=(Cargo.toml Cargo.lock CHANGELOG.md)
# Keep installation instructions on the last stable version during pre-releases.
if [[ $version != *-* ]]; then
  mkdir "$tmp/docs"
  for file in README.md docs/details.md; do
    sed -E -e "s|refs/tags/v[0-9]+[.][0-9]+[.][0-9]+|refs/tags/v$version|g" \
      -e "s|bubbleton-[0-9]+[.][0-9]+[.][0-9]+-|bubbleton-$version-|g" "$file" > "$tmp/$file"
    files+=("$file")
  done
fi
for file in "${files[@]}"; do cp "$tmp/$file" "$file"; done
git add -- "${files[@]}"
git commit -m "chore(release): $version"
echo "Prepared $version locally. Merge or push this commit to main, then wait for CI."
echo "To publish from an up-to-date main, run tools/publish.sh $version"
