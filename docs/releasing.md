# Making a release

A release is a git tag `vX.Y.Z`. Pushing the tag builds two archives and publishes them together
with SHA-256 checksums and the notes from `CHANGELOG.md`.

- `bubbleton-X.Y.Z-x86_64-linux.tar.gz` targets glibc 2.35 or newer (Ubuntu 22.04 build).
- `bubbleton-X.Y.Z-universal-macos.zip` contains an ad-hoc signed app for Apple Silicon
  and Intel on macOS 14.2 or newer. The workflow verifies the signature and runs a
  headless plugin probe after extraction. It does not notarize the app.

## Steps

1. Make sure `main` is green (the CI workflow).
2. Write the notes of the new version under `## [Unreleased]` in `CHANGELOG.md`.
3. Rewrite `WHATS_NEW` in `src/ui/dialogs.rs`: it is the text of the "What's new" window,
   shown once to people who had an older version. Commit both.
4. Run the helper with the new version number:

   ```sh
   tools/release.sh 0.2.0
   ```

   It sets the version in `Cargo.toml` and `Cargo.lock`, puts the notes under a dated
   `## [0.2.0]` heading, commits as "chore(release): 0.2.0" and creates the tag `v0.2.0`. It pushes
   nothing.
5. Push the commit and the tag:

   ```sh
   git push origin main v0.2.0
   ```

The Release workflow refuses a tag that does not match the version in `Cargo.toml`, or a
version without notes in `CHANGELOG.md`. A version with a suffix (`0.2.0-rc.1`) is published
as a pre-release.

## Trying the build without releasing

In the Actions tab, run the Release workflow by hand ("Run workflow"). It builds and tests
as for a release and stores both archives as workflow artifacts without publishing them.

On macOS, use the [universal build commands](../README.md#macos-142-or-newer) with Xcode
Command Line Tools. On Linux, `cargo build --release && tools/package.sh` writes the
Linux archive to `dist/`.
A binary built inside the Nix dev shell only runs on a system with Nix, so do not hand such
an archive out.

## Where the version lives

Only in `Cargo.toml`. The program (`model::VERSION`, the "What's new" title), the Nix
package and the archive names all read it from there.

## Toolchain

`rust-toolchain.toml` pins the Rust version that CI and the release build use. Keep it
equal to the version in the Nix dev shell (`nix develop path:. -c rustc --version`); after
`nix flake update`, change both together.
