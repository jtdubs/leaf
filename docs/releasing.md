# Releasing `leaf`

This document describes the repeatable, tag-driven release process for `leaf` and how to build and verify Debian/Ubuntu `.deb` packages locally.

## Prerequisites

- Rust toolchain (`rustup`, matching `rust-version` in `Cargo.toml`)
- `just` task runner
- `cargo-deb` (`cargo install cargo-deb --locked`)
- `dpkg-deb` (part of `dpkg` on Debian/Ubuntu)
- Native Wayland/DRM/input build libraries (see `.github/workflows/ci.yml`)

## Local `.deb` Packaging & Verification

To build release binaries, generate shell completions (`bash`, `zsh`, `fish`) and man pages (`leaf(1)`, `leafctl(1)`, `leaf-config(5)`), and package a `.deb`:

```bash
just package-deb
```

This runs:
1. `cargo build --release --bin leaf --bin leafctl`
2. `just completions` (writes completion scripts to `target/release/completions/`)
3. `just manpages` (generates `leaf.1` via `leaf --generate-man`, `leafctl.1` via `leafctl man`, and copies `docs/man/leaf-config.5` into `target/release/man/`)
4. `cargo deb -p leaf --no-build` (writes `target/debian/leaf_<version>-1_<arch>.deb`)

Inspect the resulting package before distributing or installing:

```bash
dpkg-deb --info target/debian/leaf_*.deb
dpkg-deb --contents target/debian/leaf_*.deb
```

Expected installed paths inside the `.deb`:
- `/usr/bin/leaf`
- `/usr/bin/leafctl`
- `/usr/share/wayland-sessions/leaf.desktop`
- `/usr/share/xdg-desktop-portal/leaf-portals.conf`
- `/usr/lib/systemd/user/leaf-session.target`
- `/etc/leaf/config.kdl` (marked in `DEBIAN/conffiles` so upgrades preserve user edits)
- `/usr/share/bash-completion/completions/leafctl`
- `/usr/share/zsh/vendor-completions/_leafctl`
- `/usr/share/fish/vendor_completions.d/leafctl.fish`
- `/usr/share/man/man1/leaf.1`
- `/usr/share/man/man1/leafctl.1`
- `/usr/share/man/man5/leaf-config.5`

To test-install locally on Debian/Ubuntu:

```bash
sudo apt install ./target/debian/leaf_*.deb
```

## Distro Packaging Manifests (AUR, Nix, Fedora Copr)

In addition to Debian/Ubuntu `.deb` packages, `leaf` ships distribution packaging recipes kept in sync with `Justfile`:
- **Arch Linux (AUR):** [`packaging/aur/PKGBUILD`](../packaging/aur/PKGBUILD) — update `pkgver` and `sha256sums` when cutting a release.
- **Nix / NixOS:** [`flake.nix`](../flake.nix) — update `version` alongside `Cargo.toml` / `Cargo.lock`.
- **Fedora (Copr / RPM):** [`packaging/fedora/leaf.spec`](../packaging/fedora/leaf.spec) — update `Version` and `%changelog` when cutting a release.

## Cutting a Release

`leaf` follows [Semantic Versioning](https://semver.org/). Releases are automated by [`.github/workflows/release.yml`](../.github/workflows/release.yml) whenever a SemVer tag matching `v*.*.*` is pushed to GitHub.

### 1. Pre-Release Checklist

1. Ensure `main` is green in GitHub Actions CI (`.github/workflows/ci.yml`).
2. Run local verification:
   ```bash
   just presubmit
   ```
3. Run bare-metal TTY smoke tests on target hardware (NVIDIA desktop + HiDPI laptop `eDP-1`) if any Tier 3 backend/DRM/input code changed since the previous release.
4. Update `version` in the workspace root [`Cargo.toml`](../Cargo.toml) (`[workspace.package]`), [`packaging/aur/PKGBUILD`](../packaging/aur/PKGBUILD), [`flake.nix`](../flake.nix), and [`packaging/fedora/leaf.spec`](../packaging/fedora/leaf.spec) to match the target release version (for example, `0.1.0` or `0.1.0-beta.1`) and refresh `Cargo.lock` (`cargo check --workspace`).
5. Move items from `## [Unreleased]` in [`CHANGELOG.md`](../CHANGELOG.md) into a new dated heading matching the exact Cargo version:
   ```markdown
   ## [0.1.0] - YYYY-MM-DD
   ```
6. Commit and land the version bump and changelog update onto `main`.

### 2. Tag and Push

Create an annotated tag on the release commit on `main` and push it to `origin`.

Using `git` (in a colocated Jujutsu repository):

```bash
git tag -a v0.1.0 -m "leaf v0.1.0" main
git push origin main v0.1.0
```

> **Note:** Pre-release tags containing a hyphen (for example, `v0.1.0-beta.1`) are automatically marked as GitHub Pre-releases by `.github/workflows/release.yml`.

### 3. Automated Release Pipeline

Pushing `vX.Y.Z` triggers `.github/workflows/release.yml`, which:
1. Verifies that the tag version (`X.Y.Z`) matches `workspace.package.version` in `Cargo.toml`.
2. Runs the full verification suite (`cargo fmt --check`, `cargo clippy -- -D warnings`, and `LIBGL_ALWAYS_SOFTWARE=1 cargo test --workspace`).
3. Builds release `leaf` and `leafctl` binaries, generates shell completions and man pages (`leaf.1`, `leafctl.1`, `leaf-config.5`), and builds the Ubuntu/Debian `.deb` via `cargo-deb`.
4. Packages a release tarball (`leaf-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz`) containing binaries, `contrib/` assets, shell completions, and man pages (`man/man1/`, `man/man5/`).
5. Generates `SHA256SUMS` covering all `.deb` and `.tar.gz` artifacts.
6. Extracts the `## [X.Y.Z]` section from `CHANGELOG.md` and publishes a GitHub Release with all artifacts attached.

## Optional: Static APT Repository Publishing

Users can install directly from GitHub Release `.deb` assets via `sudo apt install ./leaf_<version>-1_amd64.deb`. If you later want to provide `apt update && apt upgrade` convenience without running a PPA:

1. Host a `gh-pages` branch (or static bucket) with a standard `dists/` + `pool/` layout.
2. Add a GPG-signed `Release` / `InRelease` generation step (e.g. using `apt-ftparchive packages` + `apt-ftparchive release` + `gpg --clearsign`) in a follow-up job in `release.yml` using a repository signing key stored in GitHub Actions secrets.
3. Publish the public ASCII-armored key alongside a one-line `deb [signed-by=/usr/share/keyrings/leaf-archive-keyring.gpg] ...` snippet in `README.md`.
