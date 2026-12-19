# Changelog

What changed in each version of Bubbleton. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); version numbers follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Fixed

- Send letters now sit beside the knobs in the expanded mixer so the arcs stay clear of the labels.

## [0.1.0] - 2026-12-19

Bubbleton is a fast, lightweight live audio mixer and plugin host for macOS and Linux.

### Installation

- **macOS 14.2 or newer (Apple Silicon & Intel)** — Download `bubbleton-0.1.0-universal-macos.zip`,
  unzip it, and drag **Bubbleton.app** into **Applications**.
- **NixOS (x86-64) & macOS with Nix (Apple Silicon)** — Enable PipeWire on NixOS and run:
  `nix run https://github.com/ehmvi/Bubbleton/archive/refs/tags/v0.1.0.tar.gz`
- **Other Linux distributions (x86-64)** — Extract `bubbleton-0.1.0-x86_64-linux.tar.gz` into
  `~/.local` with `tar -xzf bubbleton-0.1.0-x86_64-linux.tar.gz -C ~/.local --strip-components=1`.
  Requires glibc 2.35 or newer and PipeWire with JACK support.

### Added

- **Live mixer**: audio tracks, MIDI tracks, groups and return tracks with fader, pan, sends
  (compact boxes or Ableton-style expanded rotary knobs), solo, mute, peak meters and short-term
  loudness (LUFS) meters.
- **Native VST3 and VST2 plugin hosting**: editor windows, parallel Audio Effect Racks,
  foldable device and rack tiles, drag-and-drop in and out of racks with auto-dissolve,
  `.bubbletonrack` rack export/import, and automatic unloading of disabled plugins to free memory.
- **Built-in devices**:
  - **Adaptive Gate**: 3-second Learn Noise hum/buzz/whine removal (zero-latency adaptive SVF
    notch bank), peak-hold gate with hysteresis and program-dependent release, and sidechain key input.
  - **Strobe Tuner**: YIN pitch detector (44–1420 Hz, A4 = 440 Hz) with a 3-row strobe display
    and untouched pass-through audio.
  - **Limiter** and **Utility** (gain, balance, phase invert, mono/stereo, mute).
  - **IR Loader** and **IR Capture** (impulse response convolution and capture to WAV).
- **Sidechaining**: route a track's input or any other track, group or return into Adaptive Gate
  or sidechain-capable VST3/VST2 plugins, with latency delay compensation and topological strip ordering.
- **MIDI Map Mode**: map knobs, faders and buttons to any mixer control, including multiple targets
  per controller message with individual Min/Max ranges.
- **Presets and colour themes**: `Classic Dark`, `Classic Light`, `Cool Dark` and `Warm Dark`
  built in, plus custom `.json` theme import by drag-and-drop and a `Documents/Bubbleton/Themes` folder.
- **Platform integration**: Core Audio, Core MIDI, AppKit editors and optional Login Items on macOS;
  PipeWire (JACK), X11/XWayland editors, system tray, start at login and single-instance launch on Linux.
- **Nix packages**: reproducible flake outputs for `x86_64-linux` and `aarch64-darwin`.
