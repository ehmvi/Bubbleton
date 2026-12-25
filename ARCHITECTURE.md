# Bubbleton: architecture

Bubbleton is a small live mixer and plugin host for macOS and Linux. This file describes how the
program is cut into modules, which decisions vary by platform, and which rules a change
has to keep.

## 1. Module map

| Module | Role |
| --- | --- |
| `model` | serialised types, palette, theme, id repair, hex |
| `paths`, `persist` | file locations; reading and writing session, presets, theme, scan cache; `persist::ask` converts Ableton Live themes |
| `dsp::*` | gain/pan/fader laws, LUFS, RL-2A leveler, limiter, utility, adaptive gate, voice cleaner, strobe tuner, WAV, sinc resampler, convolver |
| `dsp::eq` | RL-EQ filters, dynamics, linear-phase convolution, spectrum, response curves, JSON and Pro-Q import |
| `device` | the `Device` shared by UI and engine; `Processor` trait; `Live`; loading a chain |
| `builtin::*` | RL-EQ, RL-2A, Limiter, Utility, Adaptive Gate, Voice Cleaner, IR Loader, IR Capture, Strobe Tuner as devices |
| `engine` | the mixer: routing, sidechain history rings, latency compensation, topological order, ramps, sends, solo, meters, racks, MIDI tracks, idle parking and device timing |
| `audio` | JACK on Linux, Core Audio and Core MIDI on macOS |
| `audio::programs`, `audio::pw` | strip device identities, optional Linux PipeWire binding, registry, program routing worker and UI snapshot |
| `midi` | message routing, mapping thread, mapping rules, texts |
| `plugin::host_thread` | non-realtime plugin calls and timers on a dedicated Linux thread or the AppKit main thread |
| `plugin::editor` | X11 or AppKit windows for plugin editors |
| `plugin::vst2`, `vst2_abi` | VST2 hosting |
| `plugin::vst3`, `vst3_host` | VST3 hosting |
| `plugin::clap`, `clap_abi`, `clap_host` | CLAP 1.2 devices, C interface and host callbacks |
| `plugin::scan` | plugin scan and cache |
| `plugin::isolated` | Linux: each plugin in a process of its own, behind the `Processor` trait. `shared` is the memory and the messages, `child` the plugin's process, `rt` the audio thread's side |
| `shell::*` | single instance, `--tray`, tray icon, show/hide loop, autostart, icon |
| `ui::*` | everything drawn, and the application state `ui::App` |
| `ui::bubble` | motion of the bubble faders: spring, stretch, burst, inflation, the colours the Main hears |
| `ui::glass` | paints the bubbles in one OpenGL callback: refracts a copy of the screen, keeps the finished picture of a still one, plain discs when the shader cannot run |
| `ui::device_windows` | immediate egui viewports for built-in editors, one per live device |
| `ui::eq` | RL-EQ tile and editor window: graph, band bar and box, numeric fields, top and bottom bars, the editor's own undo |
| `ui::leveler` | shared RL-2A controls and meters for the tile and editor |
| `ui::perfmon` | Performance Monitor, per-device usage samples and parking control |
| `ui::history` | undo and redo: whole-mixer snapshots, checkpoints after each gesture, restore around running devices (matched by runtime device uid) |
| `ui::ops::clipboard`, `ui::ops::selection` | internal copy, cut and paste of devices and strips; device focus, Shift range and Ctrl set |

Threads: main/UI thread (egui, `ui::App`), audio callback (engine), MIDI mapping thread,
Linux plugin, plugin watcher and tray threads, instance-socket thread, short-lived workers (plugin loader for
every external plugin: start-up, presets, undo, switching on, inserting, pasting, duplicating
and racks, built-ins still load at once; scan; RL-EQ plan builds; on Linux the reader of removed
plugins' states for undo).

Shared state between threads:
- `EngineHandle` = `Arc<parking_lot::Mutex<Engine>>` + CPU load and parking option atomics. The audio callback holds
  the lock for a whole callback. Others hold it only for `install`, `sync`, `apply_map`.
- `Arc<Device>` holds an atomic nanosecond total for audio processing. The open monitor
  samples changes at intervals of at least 500 ms to show the percentage of one core.
  See the threading contract at the top of `src/device.rs`.
- `builtin::eq::Eq` builds FIR and spectral plans on a short-lived builder thread per device:
  an edit only commits the settings and the latency, so a drag frame never waits for a
  Linear Phase build. The audio thread tries to swap the newest plan at a block boundary,
  leaving old buffers for the builder to drop.
  Both sides of the linear-phase crossfade read the same input history. The UI computes
  spectra from a post-EQ `MonoRing` and reads atomic band gains and output peaks.
- `Arc<Meter>` per strip holds atomic levels and the parked flag. The engine counts quiet
  frames at both ends of the chain before the fader. After 30 seconds it skips the chain
  and feeds zeros to the sidechain histories. Audio, MIDI events, held notes and
  `Processor::is_busy` (learning or capturing) keep the chain running.
- `Arc<midi::Shared>`: mapping copy, Map Mode flag, UI queue.
- `shell::{QUIT, SHOW, HIDE, STUCK}` flags.

## 2. Platform decisions

### macOS

- The main Core Audio output stream clocks the engine. Each additional device has
  an independent callback. Preallocated queues carry interleaved audio between
  callbacks. The reader interpolates samples when rates differ and corrects for
  clock drift. The engine receives planar channels. Core MIDI callbacks enqueue
  short messages for the output callback to deliver to tracks and mappings.
  Plugging in or unplugging a ticked controller reopens only that input. The notes and
  pedals it held are released, and audio and the other controllers go on.
- VST2, VST3 and CLAP bundles are resolved through Core Foundation. VST3 receives a
  CFBundle at entry. CLAP receives the bundle path and embeds its Cocoa editor
  in an NSView. AppKit owns plugin windows.
  The main dispatch queue services calls from the loader. Never join a loader
  that is still running from the UI thread. At shutdown the UI collects plugin
  state and releases devices directly, so a hung plugin can delay quitting.
- Closing quits the mixer. Minimizing keeps the audio callbacks running.
  Login Items use SMAppService and require a bundle. Configuration and cache
  go in the user's Library, unless explicitly redirected for isolation.
- The minimum deployment target is macOS 14.2 because CPAL links Core Audio
  process tap symbols. Keep the Cargo environment, Nix hook and Info.plist
  minimum in sync. The mixer itself opens input devices only.

### Linux and shared behavior

1. **Linux audio** uses the JACK API on PipeWire. No "Driver Type" row, no ASIO, no "Hardware
   Setup". `AudioCfg.wasapi_in` / `wasapi_out` hold the input / output device names; `asio`
   and `asio_driver` are kept as read and ignored.
2. **Linux per-strip devices** (`in_dev` / `out_dev`, "Audio From" / "Audio To"): other JACK
   clients' ports, connected to extra ports of our client. No bridge ring and no resampler:
   everything runs in one graph at one rate. The strip's own device uses the existing
   session marker and a nonzero `win` id. Renames update the description in place. Copying
   a strip clears its id so it gets a separate device.
   - On Linux the worker loads libpipewire at runtime (0.3.x or 1.x, checked method
     tables). It requires a session manager's default metadata and this process's JACK
     node on the same server. Elsewhere the program list stays unavailable.
   - The worker exports process-owned stereo sinks and virtual sources, with low session
     priority and automatic filter insertion disabled. Without an independent default,
     exports in that direction pause because Pulse can choose the only remaining device.
     Saved routes survive and return with the default.
   - The PipeWire loop reports graph changes to the worker. The UI sends desired devices
     and program clicks, then reads the latest snapshot without waiting. JACK port
     registration and linking for these devices run on a helper thread using port serials.
     The audio callback uses the existing extra channels.
   - A click sets or clears live stream targets. The session manager remembers future
     streams. A stable node name in live metadata restores a stale target after a device
     returns. Only changes to the strip itself enter the undo history.
3. **Linux MIDI** arrives on a JACK MIDI port in the audio callback. MIDI-track events are handed to
   the engine for the same callback (there is no global track queue, so the original's
   "stale queue" bug cannot happen). `midi_in` holds JACK MIDI port names.
4. **MIDI track switch-off**: the release list (sustain off + note-offs) is always sent once
   when a MIDI track goes from active to inactive, even if its fader is already silent.
5. **Linux plugins** include CLAP shared objects (`.clap`), VST3 bundles
   (`Contents/x86_64-linux/*.so`) and VST2 `.so` files.
   The scan lists a `.so` as VST2 only if it exports a VST2 entry symbol (checked without
   loading it). A VST3 class id stored by the Windows program is matched after swapping its
   COM byte order. CLAP uses the descriptor id as `cid`. The plugin thread retains the
   CLAP factory per path for the process lifetime, even when all instances are off.
   Standard folders and Linux `CLAP_PATH` entries are added once to pre-0.4.6 sessions.
   The `clap_dirs_added` flag prevents adding them again after a user removes them.
6. **Linux plugin editors** are separate X11 windows (XWayland on Wayland), driven by the plugin
   thread. VST3 gets an `IRunLoop`. CLAP gets the X11 parent, timer and file descriptor
   support. The plugin thread services CLAP callbacks, restarts and parameter flushes
   even with the editor closed.
   All of this runs inside the plugin's own process.
7. **Hide to tray** closes the window; "Show" creates it again (`eframe::run_native` is
   re-entered). The app state lives outside eframe and keeps ticking while hidden. The window
   close button and "Hide to Tray" both hide; only "Quit Bubbleton" quits. Minimising is left
   to the window manager (it does not hide). The shell spaces frame starts by at least
   16.6 ms. Idle updates run every 33 ms with a window, once a second in the tray, and
   every 50 ms during plugin loading. Show and Quit wake the hidden loop immediately.
   The app keeps built-in editor state across eframe runs. Editors hold weak device
   references and reopen only for instances still in a strip or rack.
8. **No update check** and no "Update available" link (no network access at all).
9. **Linux autostart** is an XDG autostart file; the Preferences text is "Start at login (in the
   tray)". It is still switched on at the first run, as in the original.
10. **Linux paths** include config `~/.config/Bubbleton/` (`session.json`, `theme.json`), cache
    `~/.cache/Bubbleton/scan_cache.json`, presets `<Documents>/Bubbleton/Presets`, racks
    `<Documents>/Bubbleton/Racks`, themes `<Documents>/Bubbleton/Themes`, impulse
    responses `<Documents>/Bubbleton/Impulse Responses`. Folders and URLs are opened with the
    `open` crate; file dialogs with `rfd`.
11. **Naming**: all user-facing strings use Bubbleton and platform-appropriate terminology.
12. **Input validation**: malformed WAV files, short `sends` lists, and out-of-range indices are
    handled safely without panicking.
13. **Icon**: rendered analytically in `shell::icon` (iridescent soap bubble with harmonic waveform).
14. **Safety and robustness**:
    - an unreadable or unparsable `session.json` is kept as `session.json.bad`; all files are
      written through a temporary file, `sync_all` and a rename;
    - the session is saved at quit even while plugins are loading (unloaded devices keep the
      state from the file); built-in device states are copied on every save;
    - `App::shutdown` installs an empty engine and drops every live device, so plugins get
      their close sequence;
    - MIDI map targets with an index (`DevOn`, `Send`) follow their device or Return; maps
      are dropped when a file's strip ids had to be renumbered or its strips were replaced by
      the defaults;
    - `Engine::install` keeps ramps, held notes and loudness history of strips whose id and
      kind did not change (the original restarts them);
    - VST3 and CLAP share a probe child (`bubbleton --scan-modules`). It is replaced after
      40 modules, a crash or a 60-second timeout per module. Only successful results are
      cached. The one-shot `--probe-vst3` command remains available for diagnostics;
    - queued VST3 edits are flushed before a state is read when no audio runs;
    - IR files: 20 s read limit, rates outside 1 kHz to 1 MHz refused, non-finite samples
      read as 0; non-finite samples never reach an output; a gain chunk counts only with a gain
      from 1 to 2^24 in exactly four bytes;
    - IR Capture gives up when its source disappears or the engine rate or block size changes;
    - audio restarts by itself when the server's sample rate changes, when the server comes back
      or gets its first output device;
    - on Linux another program may change the buffer size while audio runs, without a restart.
      Devices and the engine stay prepared for the size audio started with (`Backend::max_block`).
      The engine cuts longer callbacks into pieces of it, and `Info::block` follows the size that
      runs. The session keeps the chosen size, and our own request takes effect again when the
      other program lets go;
      a missing named output falls back to the first playback device; rate and block size
      are requested through the JACK client, never through the environment;
    - without a tray host, hiding minimises; plugin editor windows are unmapped while the
      main window is hidden; a panic in the UI thread still saves the session;
    - `BUBBLETON_INSTANCE` names a second, separate single-instance socket;
    - the top bar shows the output device name where the original shows "Windows Audio";
    - output channel popups are empty when no audio runs.
16. **Look**: Bubbleton defaults to `Classic Dark` with `scanlines: 0` (built-in presets draw no
    CRT scanline overlay; imported theme files with `scanlines > 0` render them), and no donation
    link in the top bar.
17. **Linux plugin isolation**: `main` calls `plugin::isolated::enable`, after which `device::load`
    starts `bubbleton --host-plugin` for each plugin and returns a stand-in. The child calls
    the same `device::load`, so VST2, VST3 and CLAP need no code of their own.
    - A block crosses in shared memory and comes back within the same callback, with one futex
      each way. The child's audio thread takes the priority of the mixer's, from RealtimeKit
      where the user has no realtime limit.
    - The wait ends at 95 % of the period, less the time the devices after it and the later
      pieces of the callback need, but not before the plugin has had twice its usual time (at
      most half the time its piece lasts). Past that,
      or once the process is dead, an effect passes its input on, delayed by its latency, and an
      instrument is silent. Every change is faded over 5 ms.
    - A plugin that ended, or held a block for 2 s, is started again once with its last known
      state. After a second failure it stays bypassed until Reload.
    - A plugin whose main thread hangs keeps its sound. Calls to it wait 3 s once, then its last
      known state is used.
    - Processes start through `posix_spawn`. `fork` would make the mixer's pages copy on write,
      and the audio thread would pay for it.
    - Not covered: damage outside the process (the X server, the GPU driver, files) and
      plugins whose instances share data inside one process.
    - Library tests load plugins in the test process. `tests/isolation.rs` covers this module.
18. **Version**: Bubbleton has its own version number (`Cargo.toml`), stored in
    `Session::seen_version`. On startup with an existing session, the "What's new" window shows
    only entries newer than `seen_version`.

## 3. Rules for changes

- **File stability.** Field names, field order and enum forms in `model` stay stable across
  releases so existing sessions, presets, racks and themes keep loading cleanly.
- **No panics on user data.** Out-of-range indices, missing files, bad JSON, absent devices
  must never panic. No `unwrap()` on anything that comes from files, devices or plugins.
- **Realtime code** (`Engine::process`, `Processor::process`/`midi`, audio callbacks,
  `midi::Shared::from_audio`): no allocation, no blocking, no I/O, no logging.
- **Plugin calls** that are not realtime go through `plugin::host_thread`, whatever thread
  asks.
- **Comments** say why, briefly. Doc comments on public items.
- **Tests** sit next to the code (`#[cfg(test)]`); tests of the assembled program are in
  `tests/`.

## 4. Building and testing

Use Git with SHA-256 repository support. Choose one build environment.

- **Ubuntu** — Install `build-essential pkg-config libjack-jackd2-dev` and [rustup](https://rustup.rs/).
- **macOS** — Install Xcode Command Line Tools (`xcode-select --install`) and [rustup](https://rustup.rs/).
- **NixOS or Apple Silicon with Nix** — If Cargo is unavailable, `tools/dev.sh` enters the pinned
  Nix shell automatically and builds the working tree.

With rustup, run `rustup toolchain install` in the checkout to install the pinned toolchain.
Run `tools/dev.sh check` for the same checks as CI.

For a manual Nix shell, use `nix develop path:.` to bypass Git object format detection.
Nix copies the entire directory into the store, so keep build output outside the checkout
with `export CARGO_TARGET_DIR=~/.cache/bubbleton-target`.

`cargo test` needs no display and no audio server. The scan tests build native CLAP
fixtures with the platform C compiler and run the actual probe child. macOS also tests
a VST3 factory bundle. Tests calling the plugin thread directly run on Linux because
the AppKit main queue cannot service calls from a libtest worker.
On a Mac desktop, `cargo run --example shell_probe` checks the window lifecycle
with a dummy mixer. Four groups of Linux tests are optional:

- Tests that load real plugins or files written by the original skip themselves unless the
  data is under `fixtures/` (see `fixtures/README.md`).
- Tests marked `#[ignore]` in the library need a display: run them under a private X server
  (`Xvfb`), never on a desktop you are using.
- The `#[ignore]` tests in `tests/audio_server.rs` measure the signal path on a private PipeWire
  server started by `tools/private-pipewire.sh`; the top of that file has the commands. The
  tests refuse to run against any other server. The parking allocation test runs offline.
- `tests/programs_server.rs` adds a private WirePlumber and Pulse server, with hardware
  monitors disabled. The Linux development shell supplies pactl and JACK2 for the
  fallback tests. Run in that shell with build output outside the checkout. The tests
  require a private home and a short socket path under `/tmp`.

```sh
(
  set -eu
  export TMPDIR=/tmp
  scratch=$(mktemp -d /tmp/bubbleton-test-XXXXXXXX)
  export PW_DIR=$scratch/pw
  trap 'tools/private-pipewire.sh stop "$PW_DIR"' EXIT
  unset PIPEWIRE_RUNTIME_DIR DISPLAY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS
  export XDG_RUNTIME_DIR=$PW_DIR/rt PIPEWIRE_REMOTE=$PW_DIR/rt/pipewire-0
  export PULSE_SERVER=unix:$PW_DIR/rt/pulse/native
  cargo test --locked --test programs_server --no-run
  envs=$(PW_SESSION=1 tools/private-pipewire.sh start "$PW_DIR")
  eval "$envs"
  test "$PIPEWIRE_REMOTE" = "$scratch/pw/rt/pipewire-0"
  test "$XDG_RUNTIME_DIR" = "$scratch/pw/rt"
  test "$PULSE_SERVER" = "unix:$scratch/pw/rt/pulse/native"
  unset XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME XDG_STATE_HOME
  export CARGO_HOME=${CARGO_HOME:-$HOME/.cargo} HOME=$scratch/home
  mkdir "$HOME"
  cargo test --locked --test programs_server -- --ignored --test-threads=1
)
```

`tools/run-isolated.sh` starts the built program on a private X server with a private home
folder and no audio, and runs a script of mouse and keyboard actions against it.
