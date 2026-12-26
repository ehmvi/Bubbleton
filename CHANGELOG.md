# Changelog

What changed in each version of Bubbleton. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); version numbers follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.5.1] - 2026-12-26

### Fixed

- The mixer uses less CPU, most of all with many tracks.
- The tuner and the RL-EQ spectrum use less CPU while they are open.

## [0.5.0] - 2026-12-25

- **Safer sessions.** A damaged value no longer resets your mixer, a failed save tells you, and the
  last five good sessions are kept.
- **Footswitches that send program changes.** Map them to tracks, solos and devices.
- **Sound that keeps going.** Another program changing the buffer size on Linux, or a controller
  unplugged on macOS, no longer stops the audio.
- **Settings in one click.** A Settings button replaces the Options menu.

### Added

- MIDI Map Mode learns program changes, so footswitches that send them can switch tracks, solos and
  devices. A mapped program change is no longer sent to instruments.

### Changed

- The Options menu is now a Settings button that opens the former Preferences in one click. Hide to
  Tray (Minimize on macOS) is in the File menu only.

### Fixed

- A damaged value, or one from a newer version, no longer resets the whole session or preset.
  Bubbleton keeps the rest, saves a copy of the original and tells you where it is.
- When the session can't be saved, the status line says so and Bubbleton keeps trying.
- Bubbleton keeps the last five good sessions next to `session.json`, at most one a day.
- One bad value no longer flattens an RL-EQ, and settings it can't read are kept until you edit it.
- A plugin that puts out invalid audio no longer breaks the devices after it. The status line names
  it once, and the Performance Monitor marks it.
- On Linux, audio keeps playing when another program changes the buffer size. The status line says
  so, and your own size returns when that program lets go.
- On Linux, a frozen plugin no longer makes the whole mix late when the buffer is larger than the
  one audio started with.
- On macOS, plugging in or unplugging a MIDI controller no longer interrupts audio. Notes held on an
  unplugged controller are released.

## [0.4.2] - 2026-12-24

### Fixed

- Preferences no longer covers the menus or runs out of sight. Its sections (General, Appearance,
  Audio, Plug-Ins and MIDI) fold, and a folded one still shows its current value. Only Audio is open
  at first, and Fold all or Open all acts on every section.
- Preferences opens between the tracks and the returns when there is room, so the levels stay in
  view. Drag its corner to stretch it.
- Preferences warns when no microphone is chosen or no audio device is running.

## [0.4.1] - 2026-12-24

### Fixed

- On macOS the bubble of the icon is smaller, with more room around it in the Dock.

## [0.4.0] - 2026-12-24

- **Soap bubble faders.** Each volume is a clear bubble with its value inside. It stretches when you
  move it, ripples with the sound, and bursts when you mute the track.
- **Night and Pearl.** Choose a dark or a light theme made for Bubbleton in Preferences.
- **A quieter mixer.** Read longer names and levels at a glance, with a new font and fewer borders.
- **New icon.** Find Bubbleton by its pearl bubble in your Dock, launcher or tray.

### Changed

- New icon: a pearl bubble with audio bars. On macOS the bubble sits on a dark plate, and the Dock
  shows the full-size icon while Bubbleton runs.
- Two new themes, Night and Pearl. A new install starts with Night; yours keeps its colours. Reset
  to Default in Preferences now sets Night.
- Text is set in Source Sans 3, included under the SIL Open Font License. Longer names fit in the
  strips.
- Quieter strips: the name in bold instead of a full-width colour header, fields without borders,
  and meters in one neutral colour that turns amber above -6 dB and red on clip.
- Faders are soap bubbles: clear, with marbled colours in the skin and a tint of the track's colour,
  and the volume written on them. They bend what is behind them, stretch when they move, ripple with
  the sound, and burst when you mute the track. The bubble of the Main mixes the colours of what it
  plays. Dragging, Shift for fine moves and double-click for 0 dB work as before. A still and silent
  bubble is drawn as a plain image.

## [0.3.1] - 2026-12-23

### Fixed

- `bubbleton --version` (or `-V`) prints the installed version in the terminal instead of opening
  the mixer.

## [0.3.0] - 2026-12-23

- **Crash protection (Linux).** When a plugin crashes or freezes, the rest of your mix keeps
  playing. Bubbleton restarts the plugin once with its last settings.
- **Crash warnings (Linux).** A red sign shows which plugin failed, and stays until you click it.

### Added

- On Linux each plugin runs in a process of its own. When one crashes or freezes, the rest of
  the mix keeps playing: an effect passes its input on, an instrument falls silent. The plugin
  is started again once with its last settings. If it fails again, it stays bypassed until you
  click its tile to reload it. A plugin that crashes while a session opens no longer stops the
  session from opening.
- A plugin that crashed has a red warning sign on its tile, and its strip shows its name in red.
  Both stay after the plugin runs again, until you click the sign. While the plugin is bypassed
  its tile also has a red frame.

## [0.2.0] - 2026-12-22

- **RL-EQ.** Shape your sound with up to 100 bands, dynamic or spectral, and a live spectrum
  analyzer.
- **RL-2A.** Level a voice or an instrument with a tube-style compressor.
- **Voice Cleaner.** Reduce steady hum and background noise on your microphone.
- **CLAP plugins.** Load them next to your VST3 and VST2 plugins.
- **Program audio (Linux).** Bring a running program into a track, or let it record a strip.
- **Undo and Redo.** Go back through your last 100 changes.
- **Performance Monitor.** See what each device costs in CPU and latency.

### Added

- On Linux with PipeWire and WirePlumber, choose a running program in **Audio From**
  to hear it on a track, or in **Audio To** to let it record a strip. Click again to
  return it to the default device. New audio tracks and returns appear in other
  programs' sound settings under their strip names. Selecting a microphone in
  Preferences can also create a Mic track for calls.
- Right-click a plugin or built-in to pin it above the other plugins in the browser.
  You can also hide saved racks from the list and bring them back by saving under the same name.
- Select several plugins with Ctrl or Command, or a range with Shift. Drag them together
  into a device chain, onto a rack chain, or to the end of a strip via its header.
- **RL-EQ** is a built-in equalizer with up to 100 bands: bells, shelves, cuts, notch, band
  pass, tilts and all pass, each on both channels, left, right, mid or side. Bands can be
  dynamic, following their own sound or the sidechain, and spectral. Choose Zero Latency,
  Natural Phase or Linear Phase. The device tile shows the response curve; click it to open
  a resizable window per device with a spectrum analyzer, Freeze, Auto Gain, Gain Scale,
  output, pan and phase flip, and load FabFilter Pro-Q 3 or 4 presets.
  In the window, click to add a band, drag to move it, use the wheel for Q (Ctrl: gain,
  Alt: dynamic range), drag across empty space to select several, and right-click a band
  for more. Values can be dragged or typed with units ("1.2k", "-3 dB", "20L").
  The window keeps its own undo history (Ctrl+Z, Ctrl+Y).
- Sessions preserve EQ analyzer settings, strip device IDs and additional compatibility fields.
- The Strobe Tuner has an A4 reference from 380 to 480 Hz in 0.1 Hz steps. Drag or type it,
  double-click for 440 Hz. Tuners in older sessions keep 440 Hz.
- The File menu also opens the Racks and Impulse Responses folders.
- The status bar shows Bubbleton's version at its right end.
- Drop an Ableton Live theme (.ask, Live 10 and newer) onto the window to use its colours.
  Text, dim text and accents are made lighter or darker where needed to stay readable, also
  on light and mid-grey themes: text keeps a contrast of 4.5:1, the rest 3:1. The theme is
  kept in the Themes folder and listed with the other themes.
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
- Undo and Redo (Ctrl+Z, Ctrl+Y or Ctrl+Shift+Z, and the new Edit menu entries) cover the last
  100 changes to strips, devices, racks, routing and MIDI maps, and loading a preset. A fader
  or device drag counts as one change. Plugins that stay in the mix keep running, and a
  deleted plugin comes back with its settings.
- Copy, Cut and Paste devices or tracks with Ctrl+C, Ctrl+X and Ctrl+V, from the Edit menu,
  or from the device and track right-click menus. Pasted tracks keep their group members and
  get send levels for every Return; pasted devices land after the selected ones.
- Select several devices: Shift+click selects a range, Ctrl+click (Cmd+click on macOS) adds or
  removes single devices. Delete removes them all. Move, Duplicate, Copy and drag act on the
  range, and Ctrl+G groups it into one rack.

### Changed

- The mixer draws at most about 60 frames per second and wakes less often in the tray.
- IR Capture measures with a steady noise at -20 dB instead of a single click, which gives
  cleaner impulse responses. A capture takes three times its Length, at least about 1 s,
  and the status shows how long. The strip stays silent meanwhile.
- A 24-bit capture louder than full scale is turned down to fit instead of clipping. The
  IR Loader turns it back up. "Load IR..." switches Normalize off for a capture and back on
  for the next ordinary file, and a capture dropped onto the window loads with Normalize off.
- A change of sample rate or buffer size during an IR capture stops it with "The capture was
  interrupted", instead of saving a file labelled with the old rate.
- A dropped theme is kept in the Themes folder under its own file name, or with a number
  added ("Blue 2") when a different theme already has that name. Any other dropped
  file is tried as a plugin, and the status bar says when it can't be loaded. When several
  files are dropped at once, the last one's message stays.
- Preferences call the audio devices "Microphone" and "Headphones or Speakers". An empty
  output means the system default.

### Fixed

- A strip name too long for its header ends with "…" instead of being cut mid-letter.
- Incomplete built-in settings no longer restore just some of the controls.
- MIDI ports whose names carry stray characters at the end, or that are listed twice, show
  once under a clean name, and ports ticked under such names stay ticked.
- Learn Noise in Adaptive Gate no longer drops pieces of its recording while the mixer
  window redraws.
- Rescan reports a plugin whose path is not valid UTF-8 as such, without trying to open it.
- Rescan retries plugins that failed to open and lists their paths in the status bar.
  A crashed or stalled VST3 plugin no longer prevents scanning the next one.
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
- Inserting, pasting or duplicating a plugin, and adding a saved rack with plugins, no longer
  freezes the window while a slow plugin loads: it loads behind the loading screen.
- Menu shortcuts are right-aligned the same way in every menu (File, Create, Edit, Options and
  a strip's right-click menu) instead of being padded with spaces.
- Selected rows in the plugin browser pick their text colour from the theme so it reads at
  4.5:1 or more on the selection fill; orange built-in and rack names no longer vanish on it.
- The Adaptive Gate shortens its "Mute the strings first" hint where the tile is too narrow
  for it, instead of cutting it at the edge.
- Toggles in device tiles grow to fit their value: IR Capture's "32-bit float" is no longer
  cut on both sides.
- The IR Loader and IR Capture status line fits whole under the buttons (one line, ending in
  "…" with the full text on hover) instead of showing two pixel rows at the tile's bottom.
- The Strobe Tuner says "Play a note" where "Pluck a string" would run under the strobe.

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
