# Contributing to Bubbleton

Bug reports, documentation fixes and code changes are welcome. For a bug, [open an issue](https://github.com/ehmvi/Bubbleton/issues/new) with your OS, Bubbleton version or commit, steps to reproduce, and what you expected. For audio or plugin bugs, include the device or plugin name and version. Remove personal paths and private session data before sharing logs.

## First change

1. [Fork Bubbleton](https://github.com/ehmvi/Bubbleton/fork) and clone your fork with a recent Git that supports SHA-256 repositories.

   ```sh
   git clone https://github.com/YOUR-USERNAME/Bubbleton.git
   cd Bubbleton
   git switch -c fix/send-labels
   ```

2. Set up a build environment.

   - **NixOS or Apple Silicon with Nix** — The commands below enter the pinned build environment automatically when Cargo is unavailable. See the [build notes](ARCHITECTURE.md#4-building-and-testing) to enter it manually.
   - **Ubuntu** — Install `build-essential pkg-config libjack-jackd2-dev` and [rustup](https://rustup.rs/). Run `rustup toolchain install` in the checkout to use the pinned toolchain.
   - **macOS** — Install Xcode Command Line Tools with `xcode-select --install`, then install [rustup](https://rustup.rs/) and run `rustup toolchain install`.

3. Run `tools/dev.sh check` for the same formatting, lint, test and release script checks as CI. It uses a temporary local Git remote for the release tests. No GitHub token, audio device or display is required. For a quick iteration, run a focused test such as `cargo test --locked send_band_and_knob_geometry`.

   To try a UI change, run `tools/dev.sh run`. This builds your working tree and opens a second mixer with its own session, theme and cache in `target/dev-profile`. On Linux it runs offline from PipeWire. Presets and racks in Documents remain shared. Quit the development instance before trying another build.

4. Commit your change and push your branch to your fork.

   ```sh
   git add src/ui/strip.rs
   git commit -m "fix(ui): keep send labels clear of knobs"
   git push -u origin HEAD
   ```

5. Open a pull request against `ehmvi/Bubbleton:main`. Describe the change and how you tested it. If you only have one platform, CI also runs on the other one.

## Project conventions

- Keep each pull request focused. Include a regression test when practical and a screenshot for visible changes.
- Use [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/). To check the subject locally, run `git config core.hooksPath .githooks` once per clone.
- For a user-visible change, add a short note under **Unreleased** in [CHANGELOG.md](CHANGELOG.md). Maintainers handle [versions and tags](docs/releasing.md).
- Read the [architecture notes](ARCHITECTURE.md) before changing the audio callback, plugin threading or session format. The optional hardware and display tests have separate isolation instructions.
