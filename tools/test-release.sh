#!/usr/bin/env bash
# Exercise the release helpers using only a temporary Git repository and a local remote.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GIT_ALLOW_PROTOCOL=file
export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.org
export GIT_COMMITTER_NAME=$GIT_AUTHOR_NAME GIT_COMMITTER_EMAIL=$GIT_AUTHOR_EMAIL
mkdir -p "$tmp/work/docs" "$tmp/bin"
cp -R tools Cargo.toml Cargo.lock README.md "$tmp/work/"
cp docs/details.md "$tmp/work/docs/"
cd "$tmp/work"
git init -q -b main
git init -q --bare "$tmp/origin"
git remote add origin "$tmp/origin"
cat > "$tmp/bin/gh" <<'STUB'
#!/usr/bin/env bash
echo "$(git rev-parse HEAD) ${TEST_CI:-failure}"
STUB
chmod +x "$tmp/bin/gh"
export PATH="$tmp/bin:$PATH"

reject() {
  if "$@" >/dev/null 2>&1; then
    echo "Expected failure: $*" >&2
    exit 1
  fi
}
printf '## [Unreleased]\n\n- An example fix.\n' > CHANGELOG.md
git add .
git commit -qm 'test: set up the release fixture'
reject tools/release.sh invalid
tools/release.sh 9.8.7-rc.1
git diff --exit-code HEAD^ HEAD -- README.md docs/details.md
reject tools/release.sh 9.8.7
printf '## [Unreleased]\n\n- An example fix.\n' > CHANGELOG.md
git commit -qam 'docs: add stable release notes'
tools/release.sh 9.8.7
test "$(tools/version.sh)" = 9.8.7
grep -A1 '^name = "bubbleton"$' Cargo.lock | grep -q '^version = "9.8.7"$'
grep -q 'bubbleton-9.8.7-universal-macos.zip' README.md
grep -q 'bubbleton-9.8.7-x86_64-linux.tar.gz' README.md
grep -q 'refs/tags/v9.8.7.tar.gz' docs/details.md
test -z "$(git tag)"
export TEST_CI=success
reject tools/publish.sh 9.8.7
git push -q origin main
reject tools/publish.sh 9.8.6
TEST_CI=failure reject tools/publish.sh 9.8.7
test -z "$(git ls-remote --tags origin)"
tools/publish.sh 9.8.7
test "$(git ls-remote origin refs/tags/v9.8.7 | cut -f1)" = "$(git rev-parse HEAD)"
reject tools/publish.sh 9.8.7

# The number follows the notes.
notes() {
  { printf '## [Unreleased]\n\n### %s\n\n- An example.\n\n' "$1"; sed 1d CHANGELOG.md; } > next.md
  mv next.md CHANGELOG.md
  git commit -qam 'docs: add notes'
}
notes Added
reject tools/release.sh 9.8.8
reject tools/release.sh 9.10.0
reject tools/release.sh 9.8.6
tools/release.sh 9.9.0
notes Fixed
reject tools/release.sh 9.9.2
tools/release.sh 9.9.1

# The release page shows the highlights and folds the rest. Fixes alone stay unfolded.
page=$(tools/release-notes.sh 9.9.1)
grep -q '^- An example\.$' <<< "$page"
grep -q 'v9.9.1/bubbleton-9.9.1-x86_64-linux.tar.gz' <<< "$page"
reject grep -q '<details>' <<< "$page"
{
  printf '## [9.10.0]\n\n- **Example.** A wrapped\n  -3 dB line.\n\n'
  printf '### Added\n\n- A detail.\n\n### Fixed\n\n- One.\n- Two.\n\n'
  cat CHANGELOG.md
} > next.md
mv next.md CHANGELOG.md
page=$(tools/release-notes.sh 9.10.0)
test "$(head -n 1 <<< "$page")" = '- **Example.** A wrapped -3 dB line.'
grep -q '^\*\*Plus 2 fixes\.\*\*$' <<< "$page"
test "$(sed -n '/<details>/,$p' <<< "$page" | grep -c '^- ')" = 3
reject tools/release-notes.sh 9.11.0
