# Changelog

What changed in each version of Bubbleton. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); version numbers follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- RL-EQ now plays saved settings for up to 100 bands, including dynamic and spectral processing,
  Mid/Side routing and linear phase. The device panel shows a placeholder until the editor is ready.
- **RL-2A** is a built-in tube-style leveling compressor with Comp and Limit modes,
  HF emphasis and a dry/wet mix. Click the gain reduction or output meter
  to open a larger, resizable window.
- Voice Cleaner reduces steady hum and background noise on microphone tracks. It can follow
  the room automatically or learn its sound from three seconds of quiet.
- Click CPU to open the Performance Monitor. Check each device's CPU use, latency and
  location, switch devices on or off, and see which strips are parked.
- Idle strips pause their plugins after 30 seconds of quiet input and output. Sound and
  MIDI wake them immediately. Held notes, effect tails, noise learning and IR capture
  keep them awake. You can turn off parking in the Performance Monitor.
- Load CLAP plugins on Linux and macOS, including modules with several effects or
  instruments. Open their editors, route MIDI and sidechains, and save settings in sessions.

### Changed

- The mixer draws at most about 60 frames per second and wakes less often in the tray.

### Fixed

- Learn Noise in Voice Cleaner and Adaptive Gate no longer drops pieces of its recording
  while the mixer window redraws.
- RL-EQ settings from a newer version load with Stereo or Zero Latency in place of a channel
  or phase mode it does not know, instead of losing every band.
- The RL-2A window is titled with its strip's name instead of a number.
- Voice Cleaner keeps its forget button while it relearns the room.
- Voice Cleaner's Learn row tooltip states how many bands it actually learned.
- Delay compensation follows a CLAP plugin that changes its own latency.
- Rescan reports a plugin whose path is not valid UTF-8 as such, without trying to open it.
- A CLAP plugin reached through two folders or a link now loads from both paths.
- An RL-EQ state saved while Listen was held no longer loads with the band stuck in Listen.
- The RL-2A output meter keeps its reading when the processor recovers from invalid input.
- A cut-short RL-2A state is ignored as a whole instead of restoring some controls.
- RL-EQ Linear Phase spreads its work evenly, so high resolutions no longer cause periodic CPU spikes.
- RL-EQ bands set near or above half the sample rate no longer add peaks or dips lower down.
- CLAP plugins no longer drop notes, or let dry audio through, when their editor changes parameters
  during playback.
- Silent strips wake when you enable or edit a device, so generators can start without input.
- RL-2A now applies the intended high-frequency roll-off in its detector.
- Steep RL-EQ shelves, tilts and bells follow the displayed curve without unintended dips.
- Moving mixer controls no longer waits for a busy CLAP editor to report latency.
- Rescan retries plugins that failed to open and lists their paths in the status bar.
  A crashed or stalled CLAP or VST3 plugin no longer prevents scanning the next module.

- Send letters now sit beside the knobs in the expanded mixer so the arcs stay clear of the labels.
- A NaN or infinite sample from a plugin no longer becomes full-scale DC in the Limiter, and
  the IR Loader's convolver and IR Capture read such samples as silence.
- Out-of-range values in session, preset and rack files (levels, pans, MIDI map ranges, strip
  ids) are brought into range when loaded. They can no longer silence the mix, drive a fader
  far past its top, or make the next start reset the session.
- A session whose strips had to be replaced by the defaults no longer keeps MIDI maps that
  would move those default strips.
- MIDI tracks release every held note when switched off or when their channel changes.
- Reordering Returns or adding a rack no longer makes a brief level jump, the Master's
  devices run from the first block, and a strip switched back on is never heard without its
  devices.
- Strip and device edits keep sends, MIDI maps, the armed control, the inline rename, the
  rack selection and the Save Rack and Load IR dialogs on the strip or device they belong
  to. Moving a Return can no longer crash on a session where a Return sat in a group.
- The loudness meter stays stable at very low sample rates, a very loud impulse response is
  normalised instead of muted, the Utility's output no longer depends on the block size, and
  IR Capture keeps a finished recording when Capture is clicked again at once.
- MIDI input no longer takes a lock on the audio thread, and MIDI messages with data bytes
  above 127 are refused.
- Plugins that report absurd values (VST3 stream positions, view sizes, bus and channel
  counts, timer intervals; VST2 chunk lengths and channel counts) can no longer crash the
  host or make it write past its buffers. A VST3 bundle reached through two paths is loaded
  once.
- macOS: audio between devices with slightly different clocks no longer drops out every few
  minutes, and passes unchanged when the clocks agree.
- Linux: a JACK rate or buffer-size change during start-up is noticed, and a backend being
  replaced no longer runs the mixer beside its successor.
- The single-instance listener no longer uses a full CPU core when it cannot accept
  connections.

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
