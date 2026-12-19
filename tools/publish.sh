#!/usr/bin/env bash
# Publish only the commit that passed CI on main. Never move an existing tag.
set -euo pipefail
cd "$(dirname "$0")/.."
version=${1:?usage: tools/publish.sh <version, without the v>}
if [[ $version != "$(tools/version.sh)" || -n $(git status --porcelain) ]]; then
  echo "Use a clean checkout of the requested version." >&2
  exit 1
fi
tools/changelog.sh "$version" >/dev/null
if tools/changelog.sh Unreleased >/dev/null 2>&1; then
  echo "There are unreleased changes. Prepare the version with tools/release.sh first." >&2
  exit 1
fi
sha=$(git rev-parse HEAD)
if [[ $sha != "$(git ls-remote --exit-code origin refs/heads/main | cut -f1)" ]]; then
  echo "HEAD must match main on origin." >&2
  exit 1
fi
if [[ -n $(git ls-remote origin "refs/tags/v$version") ]]; then
  echo "Tag v$version already exists on origin." >&2
  exit 1
fi
tools/check-release-ci.sh "$sha"
git push --no-follow-tags origin "$sha:refs/tags/v$version"
