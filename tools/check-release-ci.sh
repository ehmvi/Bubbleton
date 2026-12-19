#!/usr/bin/env bash
# Check the push build of this exact revision, even if main has advanced.
set -euo pipefail
sha=${1:?expected a commit ID}
result=$(gh run list --repo "${GITHUB_REPOSITORY:-ehmvi/Bubbleton}" --workflow ci.yml \
  --branch main --event push --commit "$sha" --limit 1 --json headSha,conclusion \
  --jq '.[0] | [.headSha, .conclusion] | join(" ")')
if [[ $result != "$sha success" ]]; then
  echo "No successful main CI run for $sha. Check GitHub Actions before publishing." >&2
  exit 1
fi
