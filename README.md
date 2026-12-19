# Bubbleton

A lightweight live audio mixer and VST3/VST2 plugin host for **macOS** and **Linux**.

Route microphones, guitars, instruments, and apps in real time, chain your favourite plugins, clean up noisy inputs, and send custom mixes anywhere you need — without opening a heavy DAW.

![Bubbleton](docs/screenshot.png)

## Install

### macOS (Apple Silicon & Intel)

Requires **macOS 14.2** or newer.

1. Download **`bubbleton-0.1.0-universal-macos.zip`** from the [Releases](https://github.com/ehmvi/Bubbleton/releases) page.
2. Unzip it and drag **Bubbleton.app** into **Applications**.
3. Open Bubbleton. If macOS shows a warning (the app is not notarized), open **System Settings → Privacy & Security** and click **Open Anyway**.

*Using Nix on Apple Silicon?* Run it straight away with:

```sh
nix run https://github.com/ehmvi/Bubbleton/archive/refs/tags/v0.1.0.tar.gz
```

### NixOS

Make sure PipeWire is enabled (`services.pipewire.enable = true;`).

**Try it right away:**

```sh
nix run https://github.com/ehmvi/Bubbleton/archive/refs/tags/v0.1.0.tar.gz
```

**Install in your flake configuration:**

```nix
{
  inputs.bubbleton.url = "https://github.com/ehmvi/Bubbleton/archive/refs/tags/v0.1.0.tar.gz";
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

### Other Linux distributions

Requires **PipeWire with JACK support** (`pipewire-jack`) and glibc 2.35+.

1. Download **`bubbleton-0.1.0-x86_64-linux.tar.gz`** from the [Releases](https://github.com/ehmvi/Bubbleton/releases) page.
2. Extract it for your user:

```sh
tar -xzf bubbleton-0.1.0-x86_64-linux.tar.gz -C ~/.local --strip-components=1
```

3. Launch `bubbleton` (on Debian/Ubuntu, run `pw-jack bubbleton`).

---

## What you can do

- **Mix in real time** — Audio tracks, MIDI instrument tracks, groups, and return buses with faders, pan, sends (compact boxes or expanded rotary knobs), solo, mute, peak meters, and LUFS loudness readouts.
- **Host your VST3 & VST2 plugins** — Load native plugins, open their editor windows, fold tiles with a double-click, and group chains into parallel **Audio Effect Racks**. Drag plugins freely in and out of racks, or save racks as `.bubbletonrack` files to reuse and share.
- **Built-in studio tools**
  - **Adaptive Gate** — Click *Learn Noise* while silent for 3 seconds to strip hum, buzz, and whine with zero latency and gate the rest.
  - **Strobe Tuner** — Fast guitar/instrument strobe tuner right in the device strip.
  - **IR Loader & IR Capture** — Load cabinet/reverb WAV impulse responses or capture your own from any plugin.
  - **Limiter & Utility** — Clean ceiling limiting, gain, balance, phase invert, and mono/stereo control.
- **Sidechain anything** — Duck music with your voice or key Adaptive Gate from a clean track input or any other track, group, or return.
- **Low memory footprint** — Switching off a track, rack, or plugin automatically unloads its plugins from RAM and restores them when you switch it back on.
- **MIDI controllers** — Turn on **MIDI Map Mode** (`Ctrl+M`), click any blue control, and move a knob, fader, or button on your controller.
- **Themes & presets** — Pick **Classic Dark**, **Classic Light**, **Cool Dark**, or **Warm Dark** in Preferences, or drop any theme `.json` file onto the window.

---

## Quick start

1. Open **Options → Preferences** to choose your audio input/output devices, enable MIDI inputs, and scan your plugin folders.
2. Double-click the empty mixer area to add an audio track (or use **Create** for MIDI and Return tracks).
3. Click a track, then click the bottom device strip to add built-in tools, VST plugins, or an Audio Effect Rack.
4. Click the small arrows above any track's power button to switch between compact sliders and rotary knobs.
5. On Linux, closing the window keeps Bubbleton running in the system tray; use **File → Quit Bubbleton** to exit. On macOS, minimize to keep audio running and close to quit.

---

## More documentation

- [Contributing and running the checks locally](CONTRIBUTING.md)
- [Platform details, file paths & Nix setup](docs/details.md)
- [Changelog](CHANGELOG.md)
- [Architecture & building from source](ARCHITECTURE.md)
