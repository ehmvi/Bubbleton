#!/usr/bin/env bash
# Prints the section of CHANGELOG.md for one version (the text between its "## [x.y.z]"
# heading and the next "## [" heading). Fails when there is none or it is empty.
#   tools/changelog.sh 0.1.0
set -eu
cd "$(dirname "$0")/.."
V=${1:?usage: tools/changelog.sh <version>}
OUT=$(awk -v v="$V" '
  /^## \[/ { on = (index($0, "## [" v "]") == 1); next }
  /^\[[^]]+\]: / { next }
  on { print }
' CHANGELOG.md | sed -e '/./,$!d')
if [ -z "$(printf %s "$OUT" | tr -d '[:space:]')" ]; then
  echo "CHANGELOG.md has no notes under \"## [$V]\"" >&2
  exit 1
fi
printf '%s\n' "$OUT"
