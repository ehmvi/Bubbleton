#!/usr/bin/env bash
# Restart a workflow run whose only problem is that GitHub had no runner for a job.
# Used by .github/workflows/retry-mac.yml. WAIT=<seconds> changes the pause before it.
set -euo pipefail
run=${1:?usage: tools/retry-mac.sh <run id> <attempt>}
attempt=${2:?usage: tools/retry-mac.sh <run id> <attempt>}
repo=${GITHUB_REPOSITORY:-ehmvi/Bubbleton}
api=repos/$repo/actions

jobs=$(gh api --paginate "$api/runs/$run/attempts/$attempt/jobs" --jq '.jobs[] | "\(.id) \(.conclusion) \(.steps | length)"')
missing=0
while read -r id conclusion steps; do
  case $conclusion in
    success | skipped) continue ;;
  esac
  if [[ $steps == 0 ]] && gh api "repos/$repo/check-runs/$id/annotations" --jq '.[].message' | grep -q 'not acquired by Runner'; then
    missing=1
  else
    echo "Job $id ended as $conclusion on its own: nothing to retry."
    exit 0
  fi
done <<< "$jobs"
if [[ $missing == 0 ]]; then
  echo "Every job found a runner: nothing to retry."
  exit 0
fi

sleep "${WAIT:-300}"

# Restarting an old run would cancel the newer one on the same branch.
read -r workflow branch event < <(gh api "$api/runs/$run" --jq '"\(.workflow_id) \(.head_branch) \(.event)"')
latest=$(gh api -X GET "$api/workflows/$workflow/runs" -f branch="$branch" -f event="$event" -f per_page=1 --jq '.workflow_runs[0].id')
if [[ $latest != "$run" ]]; then
  echo "Run $latest replaced this one: nothing to retry."
  exit 0
fi
gh run rerun "$run" --repo "$repo" --failed
echo "Restarted run $run after attempt $attempt."
