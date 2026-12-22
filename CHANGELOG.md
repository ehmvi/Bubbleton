# Changelog

What changed in each version of Bubbleton. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); version numbers follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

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
- The RL-2A window title names the strip the device sits on.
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
- A WAV file with a damaged level mark (zero, negative or absurd) loads as an ordinary file
  in the IR Loader instead of being silenced, inverted or played far too loud.
- Incomplete built-in settings no longer restore just some of the controls.
- MIDI ports whose names carry stray characters at the end, or that are listed twice, show
  once under a clean name, and ports ticked under such names stay ticked.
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
- Deleting RL-EQ bands from the band bar or the right-click menu no longer crashes while the
  band box shows another band, and a menu over a band no longer highlights that band.
- A Shift-selected range of devices keeps naming the same devices when a device inside it is
  deleted or a plugin is dropped into it, so Delete and Copy never take a device you did not select.
- Undo and Redo keep the chain each rack shows, and show the chain of the selected device,
  instead of turning every rack back to its first chain.
- A rack added from the browser is selected alone, so Delete no longer takes the devices that
  were Ctrl-selected before it along with it.
- In the RL-EQ window, an edit made after an Undo that found nothing to change (because the
  main window had already undone it) can be undone again.
- One turn of the mouse wheel, on an RL-EQ band or anywhere else, is one step of the
  main undo instead of one step per notch.
- Undo and Redo load the plugins they bring back behind "LOADING PLUGINS...", as a preset
  does, instead of freezing the window until every plugin has loaded.
- Deleting plugins, or loading a preset, no longer waits on the window for every removed
  plugin to report its settings for Undo. A plugin that never answers keeps its last saved
  settings in the undo history.
- Undoing or redoing a preset load no longer fades the strips it brings back from the
  levels of the strips they replace, nor keeps their held notes and loudness.
- Dragging bands of an RL-EQ in Linear Phase no longer slows the windows down: the filters
  are built in the background while the curve follows the mouse at once.
- Escape in an RL-EQ text box only cancels the typing; the selected bands stay selected.
- The RL-EQ window's hint and status messages end with "…" when the window is too narrow,
  instead of being cut off mid-word at the edge.
- The RL-EQ top bar keeps its captions at 10 pt or more in one size at any window width,
  shortening them ("Zero Lat.", "Spec. HQ") instead of shrinking the text.
- "Click to open" on an RL-EQ tile sits in its own strip under the miniature curve, and is
  left out when the tile is too short for both, so the curve never runs through it.
- The RL-EQ Gain Scale and Density fields show their level as a bar along the bottom edge in
  the theme's accent colour, so the caption is never split across the fill and the level
  stays visible in the light theme.
- The 13 RL-EQ band colours are easier to tell apart in every built-in theme, Classic Light
  above all, and the analyser spectrum is drawn dark or light enough to stand out on the graph.
- Undo no longer looks again for plugins that could not be found, which showed the loading
  overlay on every undo in a session with a missing plugin.
- Dropping several plugins of which more than one fails to load now says how many failed and
  names the first ones, instead of showing only the last error.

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
- Undo no longer freezes the window while it brings back a plugin that had failed to load:
  the plugin shows as missing at once. A plugin switched on loads behind the loading screen.
- Inserting, pasting or duplicating a plugin, and adding a saved rack with plugins, no longer
  freezes the window while a slow plugin loads: it loads behind the loading screen.
- The Strobe Tuner's A4 box no longer covers the detected frequency; the reading shrinks to fit
  above it.
- The A4 box fills the share of its value like the other value bars, so it is clearly editable.
- The RL-EQ band bar, band box and bottom bar use one text size; a caption too long for its cell shortens its name ("Thr", "Rel") instead of shrinking.
- The RL-EQ phase-mode buttons shorten their names together ("Zero Lat.", "Natural", "Linear"), never one alone.
- The RL-EQ hint fits whole at 1000 pt; narrower windows show fewer hints, never a cut one, and the
  hover tip holds the full help.
- RL-EQ band numbers fit their handle at one size: a handle grows for two and three digits
  instead of "100" shrinking.
- The RL-EQ band box and band bar are opaque: handles and graph labels no longer show through.
- The RL-EQ graph marks Nyquist with a dashed line instead of shading above it, so the dB labels
  sit on the graph background in every theme.
- Undo and Redo look disabled and do nothing when there is nothing to undo or redo, in the Edit
  menu and in the RL-EQ top bar.
- Menu shortcuts are right-aligned the same way in every menu (File, Create, Edit, Options and
  a strip's right-click menu) instead of being padded with spaces.
- Selected rows in the plugin browser pick their text colour from the theme so it reads at
  4.5:1 or more on the selection fill; orange built-in and rack names no longer vanish on it.
- The Performance Monitor's columns are clearly apart, its load and latency numbers are
  right-aligned, and its row stripes run to the window's edge.
- RL-2A tiles: digits too short for whole seven-segment strokes (under 18 pt) use the ordinary
  font, digits read at 4.5:1 on the field, and unlit segments stay between 1.5:1 and 3:1. A long
  device chain no longer makes its tiles shorter: the scroll bar runs under them.
- Imported .ask themes keep black labels on lit buttons at 4.5:1, and the RL-2A's unlit
  segments, VU blocks and meter colours at 1.5:1 or more on its field.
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
