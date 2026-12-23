#!/usr/bin/env bash
# Prints the text of the GitHub release page for one version, from its section in CHANGELOG.md.
# Highlights written above the first "### " heading stay visible and the rest is folded under
# "Full changelog". Without highlights the whole section is shown as it is.
#   tools/release-notes.sh 0.3.0
set -euo pipefail
cd "$(dirname "$0")/.."
version=${1:?usage: tools/release-notes.sh <version>}
# GitHub shows every line break on a release page, so join the wrapped lines of the changelog.
notes=$(tools/changelog.sh "$version" | awk '
  line != "" && line !~ /^#/ && $0 != "" && !/^ *[-*] / && !/^#/ { sub(/^ +/, ""); line = line " " $0; next }
  { if (NR > 1) print line; line = $0 }
  END { print line }')
highlights=$(awk '/^### / { exit } { print }' <<< "$notes")
changes=$(awk '/^### / { on = 1 } on { print }' <<< "$notes")
fixes=$(awk '/^### / { on = ($2 == "Fixed") } on && /^- / { n++ } END { print n + 0 }' <<< "$notes")
files="https://github.com/ehmvi/Bubbleton/releases/download/v$version/bubbleton-$version"
download="**Download:** [macOS 14.2 or newer]($files-universal-macos.zip) · [Linux x86-64]($files-x86_64-linux.tar.gz) · [How to install](https://github.com/ehmvi/Bubbleton/blob/v$version/README.md#install)"

if [[ -z ${highlights//[[:space:]]/} || -z $changes ]]; then
  printf '%s\n\n%s\n' "$notes" "$download"
  exit
fi
printf '%s\n\n' "$highlights"
case $fixes in
  0) ;;
  1) printf '**Plus 1 fix.**\n\n' ;;
  *) printf '**Plus %s fixes.**\n\n' "$fixes" ;;
esac
printf '%s\n\n<details>\n<summary>Full changelog</summary>\n\n%s\n\n</details>\n' "$download" "$changes"
