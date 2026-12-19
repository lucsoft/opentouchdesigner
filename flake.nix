{
  description = "OpenTouchDesigner - node-based realtime visuals in Rust on wgpu";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAllSystems (
        pkgs:
        let
          lib = pkgs.lib;

          # What eframe/winit/wgpu and rfd load at runtime without linking against them.
          runtimeLibraries = lib.optionals pkgs.stdenv.hostPlatform.isLinux [
            pkgs.vulkan-loader
            pkgs.libGL
            pkgs.libxkbcommon
            pkgs.wayland
            pkgs.libx11
            pkgs.libxcursor
            pkgs.libxi
            pkgs.libxrandr
            pkgs.libxcb
            pkgs.alsa-lib
            pkgs.gtk3
            pkgs.dbus
          ];

          otd = pkgs.rustPlatform.buildRustPackage {
            pname = "opentouchdesigner";
            version = "0.1.0";

            src = lib.cleanSource ./.;
            cargoLock.lockFile = ./Cargo.lock;

            nativeBuildInputs = [
              pkgs.pkg-config
              pkgs.python3
              pkgs.makeWrapper
            ];

            buildInputs = [
              pkgs.python3
              pkgs.openssl
            ]
            ++ lib.optionals pkgs.stdenv.hostPlatform.isLinux [
              pkgs.alsa-lib
              pkgs.gtk3
              pkgs.libxkbcommon
              pkgs.wayland
            ];

            # The GPU tests need a Vulkan device, which the build sandbox does not have.
            doCheck = false;

            # otd-app is the editor, otd the command line.
            postFixup = lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
              wrapProgram $out/bin/otd-app \
                --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath runtimeLibraries}:/run/opengl-driver/lib \
                --prefix PATH : ${lib.makeBinPath [ pkgs.ffmpeg ]}
              wrapProgram $out/bin/otd \
                --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath runtimeLibraries}:/run/opengl-driver/lib \
                --prefix PATH : ${lib.makeBinPath [ pkgs.ffmpeg ]}
            '';

            meta = {
              description = "Open source, TouchDesigner-style node-based realtime visuals";
              homepage = "https://github.com/Ar9av/opentouchdesigner";
              license = lib.licenses.mit;
              mainProgram = "otd-app";
            };
          };
        in
        {
          inherit otd;
          default = otd;
        }
      );

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.otd ];
          packages = [
            pkgs.cargo
            pkgs.rustc
            pkgs.clippy
            pkgs.rustfmt
            pkgs.rust-analyzer
            pkgs.ffmpeg
          ];
          LD_LIBRARY_PATH = nixpkgs.lib.makeLibraryPath (
            nixpkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
              pkgs.vulkan-loader
              pkgs.libGL
              pkgs.libxkbcommon
              pkgs.wayland
              pkgs.libx11
              pkgs.libxcursor
              pkgs.libxi
              pkgs.libxrandr
              pkgs.libxcb
              pkgs.alsa-lib
              pkgs.gtk3
              pkgs.dbus
            ]
          );
        };
      });
    };
}
