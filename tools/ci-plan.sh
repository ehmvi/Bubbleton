#!/usr/bin/env bash
# Prints which CI jobs this commit needs, as lines for GITHUB_OUTPUT. A job is needed when a file
# it reads differs from every recent commit that passed CI. A commit that passed with a job
# skipped counts too: an older one with the same files had run it.
# Every doubt (no answer from GitHub, no such commit) means the job runs.
#   PASSED="<commit> ..." replaces the question to GitHub (tools/test-ci-plan.sh).
set -euo pipefail
cd "$(dirname "$0")/.."
repo=${GITHUB_REPOSITORY:-ehmvi/Bubbleton}
head=${1:-HEAD}

# Every job runs again when CI itself changes.
ci=(.github/workflows/ci.yml tools/ci-plan.sh)
# Anything new counts, so this names what the Mac tests do not read.
mac=(. ':!.github' ':!.githooks' ':!docs' ':!*.md' ':!.gitignore'
  ':!tools/ci-plan.sh' ':!tools/test-ci-plan.sh' ':!tools/retry-mac.sh' ':!tools/package.sh'
  ':!tools/package-macos.sh' ':!tools/private-pipewire.sh' ':!tools/run-isolated.sh'
  ':!tools/fetch-test-plugins.sh')
# The flake's fileset.
nix=(flake.nix flake.lock Cargo.toml Cargo.lock src assets tests examples packaging)
# The Mac tests already build src on that system. What only Nix can break is the packaging.
# A release changes Cargo.toml, so every version is still built.
mac_nix=(flake.nix flake.lock Cargo.toml Cargo.lock .cargo packaging)

if [[ -z ${PASSED+set} ]]; then
  PASSED=$(gh api "repos/$repo/actions/workflows/ci.yml/runs?status=success&per_page=10" \
    --jq ".workflow_runs[] | select(.head_repository.full_name == \"$repo\") | .head_sha") || PASSED=
fi
known=()
for sha in $PASSED; do
  git cat-file -e "$sha^{commit}" 2>/dev/null || git fetch -q --depth=1 origin "$sha" 2>/dev/null || continue
  known+=("$sha")
done

needed() { # name path...
  local name=$1 sha; shift
  for sha in ${known[@]+"${known[@]}"}; do
    if git diff --quiet "$sha" "$head" -- "$@" && git diff --quiet "$sha" "$head" -- "${ci[@]}"; then
      echo "$name: same files as ${sha:0:10}, which passed" >&2
      echo false
      return
    fi
  done
  echo "$name: needed" >&2
  echo true
}
mac_tests=$(needed "Mac tests" "${mac[@]}")
mac_package=$(needed "Nix package on Mac" "${mac_nix[@]}")
echo "linux_package=$(needed "Nix package on Linux" "${nix[@]}")"
echo "mac_package=$mac_package"
if [[ $mac_tests == true || $mac_package == true ]]; then
  echo 'checks=["ubuntu-24.04","macos-15"]'
else
  echo 'checks=["ubuntu-24.04"]'
fi
