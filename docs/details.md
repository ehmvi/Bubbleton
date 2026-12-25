# Bubbleton in detail

This page covers platform details, file locations, Nix setup, and known limits.

## Platform notes

- **macOS (14.2 or newer)** uses Core Audio and Core MIDI. Other applications can be routed
  through a virtual audio device (such as BlackHole). Separate audio streams use bounded ring
  buffers with rate conversion and gradual safety-margin recovery. Plugin editors use AppKit.
  Closing the window quits; minimizing keeps audio running. Start at login is opt-in via Login
  Items and requires the installed `Bubbleton.app` bundle.
  Plugging in or unplugging a MIDI controller does not interrupt audio.
- **Linux** uses PipeWire through its JACK library for audio and MIDI. Other programs and devices
  in that graph share a single sample rate with no extra resampling. Plugin editors open in X11
  windows (through XWayland on Wayland). Closing the window hides Bubbleton to the system tray;
  the XDG autostart entry starts `bubbleton --tray` and is enabled on first launch.
  Another program can force a different buffer size on that graph. Audio plays on at that size, the
  status line says so, and your own size returns when the other program lets go.
- **Programs as sources and destinations (Linux)**: with PipeWire and WirePlumber, **Audio From**
  and **Audio To** also list running programs. Audio tracks and returns then appear in other
  programs' sound settings under their strip names. Without WirePlumber the lists show devices only.
- **Native plugins**: Bubbleton loads native CLAP plugins, VST3 bundles and VST2 plugins matching
  the running CPU architecture (`.clap`/`.vst3`/`.vst` on macOS, `.clap`/`.vst3`/`.so` on Linux). Missing plugins stay in
  their chains without losing their saved state until replaced or deleted.
- **Crashing plugins (Linux)**: each plugin runs in a process of its own, so one that crashes or
  freezes leaves the rest of the mix playing. It is started again once with its last settings,
  then stays bypassed until you click its tile. A red sign on the tile marks a plugin that crashed.
- **Offline by design**: Bubbleton makes no network requests and has no automatic update check.
- **Themes**: Bubbleton ships with `Night` (default for new installs), `Pearl`, `Classic Dark`,
  `Classic Light`, `Cool Dark`, and `Warm Dark`, all with `scanlines: 0`. Custom `.json` theme files and Ableton Live `.ask` themes (Live 10
  and newer) can be dropped onto the window or placed in `Documents/Bubbleton/Themes`.

## Where files live

On **macOS**:

| What | Where |
| --- | --- |
| Session (strips, devices, settings) | `~/Library/Application Support/Bubbleton/session.json` |
| Active theme | `~/Library/Application Support/Bubbleton/theme.json` |
| Plugin scan cache | `~/Library/Caches/Bubbleton/scan_cache.json` |
| Presets | `~/Documents/Bubbleton/Presets` |
| Saved racks (`.bubbletonrack`) | `~/Documents/Bubbleton/Racks` |
| Custom themes | `~/Documents/Bubbleton/Themes` |
| Impulse responses | `~/Documents/Bubbleton/Impulse Responses` |

Default macOS plugin folders: `~/Library/Audio/Plug-Ins/{VST3,VST,CLAP}` and
`/Library/Audio/Plug-Ins/{VST3,VST,CLAP}`.

On **Linux**:

| What | Where |
| --- | --- |
| Session (strips, devices, settings) | `~/.config/Bubbleton/session.json` |
| Active theme | `~/.config/Bubbleton/theme.json` |
| Plugin scan cache | `~/.cache/Bubbleton/scan_cache.json` |
| Presets | `~/Documents/Bubbleton/Presets` |
| Saved racks (`.bubbletonrack`) | `~/Documents/Bubbleton/Racks` |
| Custom themes | `~/Documents/Bubbleton/Themes` |
| Impulse responses | `~/Documents/Bubbleton/Impulse Responses` |
| Autostart entry | `~/.config/autostart/bubbleton.desktop` |

`~/.config` and `~/.cache` follow `XDG_CONFIG_HOME` and `XDG_CACHE_HOME`; `Documents` follows the
XDG user folder `DOCUMENTS` when set.

Default Linux plugin folders: `~/.vst3`, `~/.vst`, `/usr/lib/vst3`, `/usr/lib/vst`,
`/usr/local/lib/vst3`, `/usr/local/lib/vst`, `~/.nix-profile/lib/{vst3,vst}`,
`/etc/profiles/per-user/$USER/lib/{vst3,vst}`, and `/run/current-system/sw/lib/{vst3,vst}`.
CLAP plugins are also found in `~/.clap`, `/usr/lib/clap`, `/usr/local/lib/clap` and the folders
in `CLAP_PATH`.

## Command line & multiple instances

- `bubbleton` starts the mixer. If another copy is already running, it brings that window forward.
- `bubbleton --tray` starts hidden in the tray on Linux (or minimized if no tray host exists).
- `bubbleton --version` (or `-V`) prints the installed version and exits, even while another copy is running.
- To run a second independent instance, give it a separate instance name and config/cache dirs:

```sh
BUBBLETON_INSTANCE=second XDG_CONFIG_HOME=~/.config/bubbleton-second XDG_CACHE_HOME=~/.cache/bubbleton-second bubbleton
```

## Adding Bubbleton to NixOS or nix-darwin

Because this repository uses SHA-256 Git object names, reference it as an archive URL in your flake:

```nix
{
  inputs.bubbleton.url = "https://github.com/ehmvi/Bubbleton/archive/refs/tags/v0.4.2.tar.gz";
  inputs.bubbleton.inputs.nixpkgs.follows = "nixpkgs";

  outputs = { nixpkgs, bubbleton, ... }: {
    nixosConfigurations.myhost = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        ./configuration.nix
        { environment.systemPackages = [ bubbleton.packages.x86_64-linux.default ]; }
      ];
    };
  };
}
```

To test a change before release, replace `refs/tags/v0.4.2` in the URL with the full commit ID.
Run `nix flake lock` and rebuild your configuration. Quit the running mixer from the tray
before reopening it. Closing the window alone keeps the old process running.
Make sure PipeWire is enabled (`services.pipewire.enable = true;`).

On Apple Silicon macOS with `nix-darwin` or Home Manager, use
`bubbleton.packages.aarch64-darwin.default`, which provides both `Bubbleton.app` and the `bubbleton`
CLI wrapper.

On non-NixOS Linux distributions using Nix, launch through `nixGL bubbleton` so the system OpenGL
driver is available, or install the standalone release archive.

## Safety & reliability notes

- Parts of `session.json` that cannot be read (a damaged value, or one from a newer version) are left
  out or take their defaults, and the rest is kept. A level that cannot be read becomes silence. The
  original is first copied to `session.json.bad`, and the status line says so. A preset works the
  same way. Only a file that is not JSON at all falls back to defaults.
- A failed session save is shown in the status line and tried again every 10 seconds.
- Bubbleton keeps the last five sessions that loaded properly next to `session.json`, as
  `session.json.1` (newest) to `session.json.5`. It adds one at start-up, at most one a day. To go
  back to one, quit Bubbleton from the tray, copy it over `session.json`, and start again.
- An RL-EQ whose settings cannot be read plays flat, and keeps the original until you edit it.
- All config, preset, rack, theme, and scan-cache writes are atomic (write temp file, `sync_all`, rename).
- Uncached VST3 bundles are probed in an isolated child process (`bubbleton --probe-vst3`) with a
  10-second timeout so a buggy plugin cannot crash the mixer during scanning.
- Strips whose ID and kind do not change keep their fader ramps, held MIDI notes, and loudness
  history across mixer rebuilds.
- MIDI Map Mode learns control changes, notes and program changes, each on its own channel. A
  control change moves a volume, pan or send. A note or a program change works as a button: it
  toggles the control, or centres a pan. A mapped control change or program change is no longer
  sent to instruments; a mapped note still is.
- MIDI mappings follow devices and returns when moved and are pruned when targets are deleted.
- IR files are limited to 20 seconds and valid sample rates (1 kHz–1 MHz); non-finite samples are
  never passed to audio outputs.
- When a device puts out samples that are not valid numbers, they are removed before the next device
  reads them. The status line names the device once, and the Performance Monitor marks it.

## Known limits

- On native Wayland, drag-and-drop onto the window works under XWayland/X11 and may be ignored on
  native Wayland compositors depending on portal support.
- VST2 plugins are listed by file name.
- Limiter look-ahead (1.5 ms) is compensated on sidechain paths, not across unrelated parallel tracks.
- The macOS universal build is ad-hoc signed and unnotarized; use **Open Anyway** in macOS Privacy
  & Security on first launch.
