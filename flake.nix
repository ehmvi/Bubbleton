{
  description = "Bubbleton, a live mixer and plugin host for Linux and macOS";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      lib = nixpkgs.lib;
      systems = [ "x86_64-linux" "aarch64-darwin" ];
      eachSystem = f: lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      cargoToml = lib.importTOML ./Cargo.toml;
      # Dynamically loaded by JACK, glutin and winit. PipeWire must supply libjack.so.0.
      runtimeLibs = pkgs: with pkgs; [
        pipewire.jack pipewire libGL wayland libxkbcommon
        libX11 libxcb libXcursor libXi libXrandr
      ];
    in {
      packages = eachSystem (pkgs:
        let
          linux = pkgs.stdenv.hostPlatform.isLinux;
          darwin = pkgs.stdenv.hostPlatform.isDarwin;
        in {
          default = pkgs.rustPlatform.buildRustPackage {
            pname = "bubbleton";
            version = cargoToml.package.version;
            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions (
                [ ./Cargo.toml ./Cargo.lock ./src ./assets ./tests ./examples ]
                ++ lib.optionals linux [ ./packaging/bubbleton.desktop ./packaging/icons ]
                ++ lib.optionals darwin [ ./.cargo/config.toml ./packaging ]
              );
            };
            cargoLock.lockFile = ./Cargo.lock;

            nativeBuildInputs = lib.optionals linux [ pkgs.pkg-config pkgs.addDriverRunpath ]
              ++ lib.optionals darwin [ pkgs.rcodesign ];
            # libjack2 satisfies only the jack-sys build-time probe.
            buildInputs = lib.optionals linux [ pkgs.libjack2 ]
              ++ lib.optionals darwin [ (pkgs.darwinMinVersionHook "14.2") ];

            # CI runs the whole suite with Cargo. Compiling it again with release optimizations
            # took longer than the package itself, so only the real-time check runs on them.
            cargoTestFlags = [ "--test" "eq_realtime" ];

            postInstall = if linux then ''
              install -Dm644 packaging/bubbleton.desktop $out/share/applications/bubbleton.desktop
              install -Dm644 assets/fonts/LICENSE.md $out/share/doc/bubbleton/SourceSans3-LICENSE.md
              for n in 16 22 24 32 48 64 128 256; do
                install -Dm644 packaging/icons/$n.png $out/share/icons/hicolor/''${n}x$n/apps/bubbleton.png
              done
            '' else ''
              app="$out/Applications/Bubbleton.app"
              bash packaging/macos-bundle.sh "$out/bin/bubbleton" "$app" "$version"
              ln -sf "$app/Contents/MacOS/Bubbleton" "$out/bin/bubbleton"
            '';

            postFixup = if linux then ''
              patchelf --add-rpath ${lib.makeLibraryPath (runtimeLibs pkgs)} $out/bin/bubbleton
              addDriverRunpath $out/bin/bubbleton
            '' else ''
              rcodesign sign "$out/Applications/Bubbleton.app"
            '';

            meta.mainProgram = "bubbleton";
            meta.platforms = systems;
          };
        });

      devShells = eachSystem (pkgs: {
        default = self.packages.${pkgs.stdenv.hostPlatform.system}.default.overrideAttrs (old: {
          nativeBuildInputs = old.nativeBuildInputs ++ [ pkgs.rust-analyzer pkgs.clippy pkgs.rustfmt ];
        } // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          LD_LIBRARY_PATH = lib.makeLibraryPath (runtimeLibs pkgs);
          # Only the private server tests need pactl and a separate dummy JACK daemon.
          JACK_TEST_ROOT = "${pkgs.jack2}";
          PACTL = "${pkgs.pulseaudio}/bin/pactl";
        });
      });
    };
}
