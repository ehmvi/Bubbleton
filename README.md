# Bubbleton

A lightweight live audio mixer and CLAP/VST3/VST2 plugin host for **macOS** and **Linux**.

Route microphones, guitars, instruments, and apps in real time, chain your favourite plugins, clean up noisy inputs, and send custom mixes anywhere you need — without opening a heavy DAW.

![Bubbleton](docs/screenshot.png)

## Install

### macOS (Apple Silicon & Intel)

Requires **macOS 14.2** or newer.

1. Download **`bubbleton-0.2.0-universal-macos.zip`** from the [Releases](https://github.com/ehmvi/Bubbleton/releases) page.
2. Unzip it and drag **Bubbleton.app** into **Applications**.
3. Open Bubbleton. If macOS shows a warning (the app is not notarized), open **System Settings → Privacy & Security** and click **Open Anyway**.

*Using Nix on Apple Silicon?* Run it straight away with:

```sh
nix run https://github.com/ehmvi/Bubbleton/archive/refs/tags/v0.2.0.tar.gz
```

### NixOS

Make sure PipeWire is enabled (`services.pipewire.enable = true;`).

**Try it right away:**

```sh
nix run https://github.com/ehmvi/Bubbleton/archive/refs/tags/v0.2.0.tar.gz
```

**Install in your flake configuration:**

```nix
{
  inputs.bubbleton.url = "https://github.com/ehmvi/Bubbleton/archive/refs/tags/v0.2.0.tar.gz";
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

1. Download **`bubbleton-0.2.0-x86_64-linux.tar.gz`** from the [Releases](https://github.com/ehmvi/Bubbleton/releases) page.
2. Extract it for your user:

```sh
tar -xzf bubbleton-0.2.0-x86_64-linux.tar.gz -C ~/.local --strip-components=1
```

3. Launch `bubbleton` (on Debian/Ubuntu, run `pw-jack bubbleton`).

---

## What you can do

- Mix audio, MIDI instruments, groups, and return buses with sends, solo/mute, and peak/LUFS meters.
- Load CLAP, VST3 and VST2 plugins with their native editors, and build parallel Audio Effect Racks you can save as `.bubbletonrack` files.
- Shape sound with the built-in RL-EQ equalizer (up to 100 bands, dynamic and linear-phase modes) and the RL-2A leveling compressor.
- Clean up inputs with Voice Cleaner and Adaptive Gate (with noise learning), and use the Strobe Tuner, WAV IR Loader & Capture, Limiter, and Utility devices.
- Sidechain from any track, group, return, or clean input.
- On Linux, pick a running program under **Audio From** or **Audio To** to mix it or let it record a strip.
- Undo and redo your last 100 changes, and copy, cut, and paste devices or tracks.
- Turn off a track, rack, or plugin to unload it from RAM until you turn it back on.
- Map hardware MIDI controllers with `Ctrl+M`.
- Switch between built-in dark and light themes, or drop in a custom `.json` theme or an Ableton Live `.ask` theme.

---

## Quick start

1. Open **Options → Preferences** to choose your audio input/output devices, enable MIDI inputs, and scan your plugin folders.
2. Double-click the empty mixer area to add an audio track (or use **Create** for MIDI and Return tracks).
3. Click a track, then click the bottom device strip to add built-in tools, plugins, or an Audio Effect Rack.
4. Click the small arrows above any track's power button to switch between compact sliders and rotary knobs.
5. On Linux, closing the window keeps Bubbleton running in the system tray; use **File → Quit Bubbleton** to exit. On macOS, minimize to keep audio running and close to quit.

---

## More documentation

- [Contributing](CONTRIBUTING.md)
- [Platform details, file paths & Nix setup](docs/details.md)
- [Changelog](CHANGELOG.md)
- [Architecture & building from source](ARCHITECTURE.md)
