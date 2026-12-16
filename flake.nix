{
  description = "leaf — a Wayland tiling compositor inspired by bspwm and Vim";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = { self, nixpkgs, flake-utils }:
    flake-utils.lib.eachSystem [ "x86_64-linux" "aarch64-linux" ] (system:
      let
        pkgs = nixpkgs.legacyPackages.${system};

        runtimeLibs = with pkgs; [
          libGL
          libdrm
          libgbm
          libinput
          libxkbcommon
          mesa
          seatd
          systemd
          wayland
        ];

        nativeBuildInputs = with pkgs; [
          installShellFiles
          pkg-config
        ];

        buildInputs = runtimeLibs;

        leafPackage = pkgs.rustPlatform.buildRustPackage {
          pname = "leaf";
          version = "0.5.3";
          src = self;

          cargoLock = {
            lockFile = ./Cargo.lock;
            allowBuiltinFetchGit = true;
          };

          inherit nativeBuildInputs buildInputs;

          cargoBuildFlags = [ "--bin" "leaf" "--bin" "leafctl" ];
          # Headless Wayland / GLES tests run in CI; skip during sandboxed Nix build.
          doCheck = false;

          postInstall = ''
            install -Dm644 contrib/leaf.desktop \
              "$out/share/wayland-sessions/leaf.desktop"
            install -Dm644 assets/leaf.svg \
              "$out/share/icons/hicolor/scalable/apps/leaf.svg"
            install -Dm644 contrib/leaf-portals.conf \
              "$out/share/xdg-desktop-portal/leaf-portals.conf"
            install -Dm644 contrib/systemd/leaf-session.target \
              "$out/lib/systemd/user/leaf-session.target"
            install -Dm644 contrib/config.kdl \
              "$out/etc/leaf/config.kdl"
            install -Dm644 contrib/nvidia/50-limit-free-buffer-pool-in-leaf.json \
              "$out/etc/nvidia/nvidia-application-profiles-rc.d/50-limit-free-buffer-pool-in-leaf.json"

            installShellCompletion --cmd leafctl \
              --bash <("$out/bin/leafctl" completions bash) \
              --zsh  <("$out/bin/leafctl" completions zsh) \
              --fish <("$out/bin/leafctl" completions fish)

            man_dir="$(mktemp -d)"
            "$out/bin/leaf" --generate-man "$man_dir"
            "$out/bin/leafctl" man "$man_dir"
            installManPage "$man_dir/leaf.1" "$man_dir/leafctl.1" docs/man/leaf-config.5
            rm -rf "$man_dir"
          '';

          postFixup = ''
            patchelf --add-rpath "${pkgs.lib.makeLibraryPath runtimeLibs}" "$out/bin/leaf"
          '';

          passthru.providedSessions = [ "leaf" ];

          meta = with pkgs.lib; {
            description = "A Wayland tiling compositor inspired by bspwm and Vim";
            homepage = "https://github.com/jtdubs/leaf";
            license = licenses.mit0;
            mainProgram = "leaf";
            platforms = platforms.linux;
          };
        };
      in
      {
        packages = {
          default = leafPackage;
          leaf = leafPackage;
        };

        apps.default = flake-utils.lib.mkApp {
          drv = leafPackage;
        };

        devShells.default = pkgs.mkShell {
          nativeBuildInputs = nativeBuildInputs ++ (with pkgs; [
            cargo
            clippy
            just
            rustc
            rustfmt
          ]);
          buildInputs = buildInputs ++ (with pkgs; [
            xwayland
          ]);
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;
        };
      });
}
