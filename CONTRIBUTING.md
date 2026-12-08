# Contributing to `leaf`

Thank you for your interest in contributing to `leaf`!

## Workspace & Crate Boundaries

`leaf` is a five-crate Cargo workspace with a strict separation between pure domain logic and the Smithay Wayland shell:

```text
crates/
├── leaf-core/    # 100% pure Rust state machine (zero Smithay/Wayland/IO dependencies)
├── leaf-ipc/     # Pure NDJSON protocol types & ShellAction wrapper
├── leaf-config/  # Pure KDL parser, schema, and miette semantic validator
├── leafctl/      # Zero-Smithay CLI binary (IPC client, offline `validate`, `completions`)
└── leaf/         # Smithay compositor (winit, DRM/GBM/udev/libinput, GLES, Wayland protocols)
```

Please preserve these architectural invariants:
- **`leaf-core`, `leaf-ipc`, `leaf-config`, and `leafctl` must remain Smithay-free.** Never introduce `smithay`, `wayland-server`, `drm`, or `libinput` dependencies into them.
- **Keep `leaf-core` deterministic and pure.** All tiling, workspace, focus, and rule logic lives in `leaf-core` (`State + Command/Event -> Effects`); the `leaf` shell handles asynchronous Wayland `configure`/`commit` handshakes and rendering.
- **Atomic config reloads.** Changes to `leaf-config` or `config_reload` must validate completely before mutating live state.
- **No backwards-compatibility shims.** Update internal abstractions and call sites cleanly in lockstep.

See [docs/architecture.md](docs/architecture.md) and [docs/tiling-model.md](docs/tiling-model.md) for the full design canon.

## Development Setup

### Prerequisites

- Rust 1.100+ (edition 2024)
- Native Wayland/DRM/input libraries:
  - **Debian / Ubuntu:**
    ```bash
    sudo apt install \
      libwayland-dev libxkbcommon-dev libudev-dev libinput-dev \
      libseat-dev libgbm-dev libdrm-dev libegl-dev libgles2-mesa-dev \
      libgl1-mesa-dri pkg-config xwayland
    ```
  - **Arch Linux:**
    ```bash
    sudo pacman -S \
      wayland libxkbcommon systemd-libs libinput seatd mesa \
      libdrm libglvnd pkgconf xorg-xwayland
    ```
  - **Fedora:**
    ```bash
    sudo dnf install \
      wayland-devel libxkbcommon-devel systemd-devel libinput-devel \
      libseat-devel mesa-libgbm-devel libdrm-devel mesa-libEGL-devel \
      mesa-libGLES-devel pkgconf-pkg-config xorg-x11-server-Xwayland
    ```
  - **Nix:** Run `nix develop` using [`flake.nix`](flake.nix) for a preconfigured dev shell with Rust, `just`, and all native libraries.
- Optional: [`just`](https://github.com/casey/just)

### Running Locally

Run `leaf` nested inside your existing Wayland/X11 session (using `Alt` as the nested modifier so your host compositor does not intercept `Mod4`):

```bash
just run-nested
```

### Verification & Tests

Run the full presubmit suite before opening a pull request:

```bash
just presubmit
```

This executes:
1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace` (unit tests, `proptest` tiling/workspace invariants, headless `wayland-client` protocol/input/IPC tests, and offscreen `GlesRenderer` pixel-assertion render tests)

If running on a headless machine without a GPU, run tests with software GL:

```bash
LIBGL_ALWAYS_SOFTWARE=1 cargo test --workspace
```

## Pull Requests

- External contributors can use standard Git fork-and-PR workflows on GitHub (maintainers use Jujutsu (`jj`) worktrees internally, which is colocated with Git and transparent to PRs).
- Use [Conventional Commits](https://www.conventionalcommits.org/) for commit messages and PR titles (`feat:`, `fix:`, `docs:`, `refactor:`, `test:`, `chore:`).
- Add or update tests matching the scope of your change:
  - `leaf-core` / `leaf-config` / `leaf-ipc`: unit tests and `proptest` invariants where applicable.
  - Wayland protocols / input / rendering: headless `wayland-client` integration tests and/or offscreen `GlesRenderer` pixel-assertion tests.
  - DRM/GBM/libinput bare-metal changes: note what was smoke-tested on real hardware in the PR description.
- Update relevant documentation under `book/` (user-facing) or `docs/` (engineering canon) when changing config keys, CLI subcommands, or protocols.

## Reporting Bugs & Security Issues

Before filing a bug, please check the [Troubleshooting & Hardware guides](https://jtdubs.github.io/leaf/guides/troubleshooting.html) for NVIDIA, portal, and log-collection guidance, and include:
- GPU model and driver version
- Output of `leafctl validate`, `leafctl query monitors --json`, and `leafctl query inputs --json` (if applicable)
- Relevant excerpt from `$XDG_RUNTIME_DIR/leaf.log` (reproduced with `RUST_LOG=leaf=debug` when possible)

For security vulnerabilities (such as session-lock bypasses, sandbox leaks, or IPC privilege issues), please do **not** open a public issue—follow [SECURITY.md](SECURITY.md) instead.

## Code of Conduct

All contributors and participants are expected to follow the [Code of Conduct](CODE_OF_CONDUCT.md).
