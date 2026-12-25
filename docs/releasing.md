# Releasing Bubbleton

Changes reach users when a maintainer pushes a new version tag. A push to `main` runs CI. Contributors can merge fixes and test the mixer between releases.

## Choose the number and the moment

Bubbleton follows [Semantic Versioning](https://semver.org/). The notes under **Unreleased** decide the number:

| Notes | Next version after 0.2.0 |
| --- | --- |
| Only **Fixed** or **Security** | `0.2.1` |
| Anything **Added**, **Changed**, **Deprecated** or **Removed** | `0.3.0` |
| The first version whose features and session format are declared stable | `1.0.0` |

- Release small and often: one feature that is finished, tested and merged is enough for a version. Don't collect several.
- Release a fix for a crash, lost settings or broken sound on its own, as soon as CI passes. Smaller fixes can wait for the next version.
- Publish a pre-release such as `0.3.0-rc.1` first when a change needs testing on other people's machines.
- Never skip a number, and never add one after the fact.

`tools/release.sh` refuses a number that doesn't follow the last version or its notes.

## Prepare a version

1. Review **Unreleased** in [CHANGELOG.md](../CHANGELOG.md). When the version adds something, open the section with up to seven highlights, above the first `###` heading: a name in bold, then one sentence on what the user can now do. The release page shows them and folds the rest. A version with only fixes needs none. For in-app highlights, prepend versioned entries to `CHANGELOG` in [dialogs.rs](../src/ui/dialogs.rs). Keep older entries for users who skip versions.
2. Commit the notes and run the helper from a clean checkout. Replace the example version with the next version number.

   ```sh
   tools/release.sh 0.1.1
   ```

   It makes one local commit updating the package version, Cargo lockfile, dated changelog and installation examples. A pre-release such as `0.2.0-rc.1` leaves the stable install instructions in place. Review `git show`, and preview the release page with `tools/release-notes.sh 0.1.1`. No tag has been created.
3. Merge the preparation commit through a pull request or push it to `main`. Wait for [CI](https://github.com/ehmvi/Bubbleton/actions/workflows/ci.yml) to pass on that commit. Check out the merged commit and test that revision. If another change lands, review and test the new revision before publishing.

## Publish the tested commit

From an up-to-date, clean checkout of `main`, with Git push access and an authenticated GitHub CLI, run

```sh
tools/publish.sh 0.1.1
```

The helper checks the version, release notes, remote `main`, tag availability and CI result. It pushes the exact commit ID as a new tag. The [Release workflow](https://github.com/ehmvi/Bubbleton/actions/workflows/release.yml) checks the tag against Cargo, builds the Linux archive and launches the program from it. CI has already built and launched the Mac one from the same commit; the workflow builds it again only when that archive is missing. Once it finds a successful CI run for the same commit, it publishes the release notes with the two archives. GitHub shows the SHA-256 of each one on the release page.

- The Linux tarball targets x86-64 with glibc 2.35 or newer. It is built on Ubuntu 22.04.
- The macOS zip contains an ad-hoc signed universal app for macOS 14.2 or newer. The workflow verifies the signature and probes the extracted app. The app is unnotarized.

Check the assets on the [release page](https://github.com/ehmvi/Bubbleton/releases). A job that GitHub drops because no Mac runner is free restarts by itself, up to three times. Re-run the failed job for any other transient build failure. If the code needs a fix, prepare a new version. Never move a published tag. Nix installations and downloaded archives can retain the original contents.

## Rehearse without publishing

Run `tools/test-release.sh` to exercise preparation and tag checks against a temporary local remote. For actual Linux and macOS archives, select **Actions → Release → Run workflow** on GitHub. Manual runs keep the builds as workflow artifacts, even when a tag is selected.

For local packaging use `cargo build --locked --release && tools/package.sh` on Linux. A binary built in a Nix dev shell depends on Nix store paths. Use the workflow archives for distribution.
