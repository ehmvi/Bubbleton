# Contributing to Bubbleton

[Open an issue](https://github.com/ehmvi/Bubbleton/issues/new) to report a bug or propose a feature.
For bugs, include your OS, Bubbleton version and steps to reproduce. Describe the expected
and actual behaviour. Name any device or plugin involved and remove private data from logs.

Discuss major changes in an issue before starting work. Small fixes can go straight to a pull request.

## Development

See [build requirements](ARCHITECTURE.md#4-building-and-testing) and
[rules for audio, plugins and session data](ARCHITECTURE.md#3-rules-for-changes).

```sh
tools/dev.sh run     # Launch a separate development session
tools/dev.sh check   # Run formatting, Clippy, tests and a local release rehearsal
```

The development session uses separate settings and shares presets and racks in Documents.
On Linux it runs without PipeWire.

## Pull requests

- Target `main` with one focused change. Explain why it matters and how you tested it.
- Add a regression test where practical. Include a screenshot for visible UI changes.
- Use [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/).
  Enable the local check with `git config core.hooksPath .githooks`.
- Document user-visible changes under [Unreleased](CHANGELOG.md#unreleased). Maintainers handle [releases](docs/releasing.md).
