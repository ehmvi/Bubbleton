#!/usr/bin/env bash
# Prints the CI run on main that passed for this exact commit and still holds its Mac archive.
# Prints nothing when there is none: release.yml then builds the archive itself.
#   tools/find-mac-build.sh <commit>
set -euo pipefail
sha=${1:?usage: tools/find-mac-build.sh <commit>}
repo=${GITHUB_REPOSITORY:-ehmvi/Bubbleton}
run=$(gh run list --repo "$repo" --workflow ci.yml --branch main --event push --commit "$sha" \
  --status success --limit 1 --json databaseId --jq '.[0].databaseId // empty')
[[ -n $run ]] || exit 0
gh api "repos/$repo/actions/runs/$run/artifacts" \
  --jq "if any(.artifacts[]; .name == \"bubbleton-universal-macos\" and (.expired | not)) then $run else empty end"
