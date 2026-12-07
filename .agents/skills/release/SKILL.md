---
name: release
description: >-
  Coordinate a SemVer release of leaf: analyze changes since the last tag, recommend patch/minor/major,
  update CHANGELOG.md and version manifests (Cargo.toml, Cargo.lock, PKGBUILD, flake.nix, leaf.spec)
  in an isolated worktree, verify presubmit, land onto main, and (after explicit confirmation) push,
  tag, and validate GitHub Actions CI & Release workflows.
  Activate when the user invokes /release or asks to cut, prepare, or publish a patch, minor, or major release.
---

# Release Coordination Workflow (`/release`)

Use this workflow to prepare, verify, tag, and publish a SemVer release of `leaf` cleanly and repeatably.

## Core Release Rules

1. **Never Push or Tag Autonomously**: Per [AGENTS.md](file:///home/jtdubs/dev/leaf/AGENTS.md), never push commits or tags to `origin` without explicit user authorization. Always pause at the **Push & Tag Confirmation Gate** (Stage 3) to show the target version, changelog diff, and exact push/tag commands unless the user explicitly authorized pushing and tagging in their `/release` request.
2. **Strict Worktree Isolation**: Perform all release-prep edits and `just presubmit` runs inside `/home/jtdubs/dev/leaf/.worktrees/release-v<version>`, never directly in `/home/jtdubs/dev/leaf`. Always pass `--no-pager` to `jj` commands.
3. **Lockstep Version Manifests**: Every release commit MUST update the version in lockstep across:
   - `Cargo.toml` (`[workspace.package].version`)
   - `Cargo.lock` (refreshed via `cargo check --workspace`)
   - `packaging/aur/PKGBUILD` (`pkgver=...`, reset `pkgrel=1`)
   - `flake.nix` (`version = "..."`)
   - `packaging/fedora/leaf.spec` (`Version: ...`, reset `Release: 1%{?dist}`, prepend `%changelog` entry)
   - `CHANGELOG.md` (stamp `## [<version>] - YYYY-MM-DD`, preserve an empty `## [Unreleased]` heading above it)
4. **Conventional Release Commit**: Always describe the release commit as:
   ```text
   chore(release): prepare v<version>
   ```
5. **Post-Push CI & Asset Validation**: Never consider a release complete until GitHub Actions `CI` (`ci.yml`) and `Release` (`release.yml`) both finish green and `gh release view v<version>` confirms `.deb`, `.tar.gz`, and `SHA256SUMS` assets are attached.

## Versioning Policy & SemVer Recommendation Rules

Analyze all commits since the latest `v*.*.*` tag (or all commits on `main` if no release tag exists yet):

### Pre-`1.0` (`0.y.z`)
- **First public release (no prior `v*` tag)**: Recommend `0.1.0` (or `0.1.0-beta.1` if the user wants a pre-release).
- **`patch` (`0.y.Z`)**: Recommend when commits since the last tag are exclusively `fix:`, `docs:`, `chore:`, `refactor:`, `test:`, or `perf:` with **no** new user-facing features and **no** breaking changes to KDL config (`leaf-config`), IPC (`leaf-ipc`), or CLI (`leafctl`).
- **`minor` (`0.Y.0`)**: Recommend when commits include any `feat:` (new Wayland protocols, WM capabilities, KDL directives, `leafctl` subcommands) **or** any breaking change to KDL/IPC/CLI schemas during `0.x` (document under `### Breaking Changes` in `CHANGELOG.md`).
- **`major` (`1.0.0`)**: Recommend **only** when the user explicitly asks to declare `1.0` stability.

### Post-`1.0` (`X.Y.Z`)
- **`major` (`X.0.0`)**: Any `feat!:` / `fix!:` / `BREAKING CHANGE:` or incompatible KDL config, IPC wire protocol, or `leafctl` CLI change.
- **`minor` (`X.Y.0`)**: Backwards-compatible `feat:` additions.
- **`patch` (`X.Y.Z`)**: Bug fixes, hardening, docs, and packaging fixes (`fix:`, `docs:`, `chore:`, `refactor:`, `test:`).

### Pre-Release Suffixes
- Tags containing a hyphen (e.g. `v0.2.0-beta.1`, `v1.0.0-rc.1`) must use the exact same version string in `Cargo.toml` (`0.2.0-beta.1`) so `.github/workflows/release.yml` passes its tag-vs-`Cargo.toml` check and automatically passes `--prerelease` to `gh release create`.
- Note: For RPM (`packaging/fedora/leaf.spec`) and AUR (`packaging/aur/PKGBUILD`), if using a hyphenated pre-release suffix, follow distro conventions (`~` in RPM `Version`, or strip/replace `-` in `pkgver` if needed) and verify `release.yml` only checks `Cargo.toml`.

## Procedure

### Stage 0 — Pre-Flight & Change Analysis

1. Verify repo cleanliness and check for active worktrees:
   ```bash
   jj status --no-pager -R /home/jtdubs/dev/leaf
   jj workspace list --no-pager -R /home/jtdubs/dev/leaf
   ```
   - If other active feature worktrees exist, mention them so the user doesn't accidentally cut a release before an in-flight fix lands.
2. Find the latest release tag and inspect the changelist since that tag:
   ```bash
   git -C /home/jtdubs/dev/leaf describe --tags --abbrev=0 --match 'v*.*.*' 2>/dev/null || true
   ```
   - Read current `workspace.package.version` from `Cargo.toml`.
   - List commits on `main` since the last tag (using `jj log --no-pager -R /home/jtdubs/dev/leaf -r '<last-tag>..main'` or `jj log --no-pager -R /home/jtdubs/dev/leaf -r 'ancestors(main)' -n 50` if no tag exists yet).
   - Inspect diffs touching `crates/leaf-config/`, `crates/leaf-ipc/`, and `crates/leafctl/` for breaking schema/CLI changes.

### Stage 1 — SemVer Recommendation & Version Confirmation

1. Compute the recommended bump (`patch`, `minor`, or `major`) and target version (`vX.Y.Z`) using the Versioning Policy above.
2. Present a brief summary to the user:
   - Current version & last tag
   - Commit breakdown (`feat`, `fix`, breaking changes, Tier 3 hardware changes)
   - Recommended bump + target version (`vX.Y.Z`) and concise rationale
   - If the user already specified an explicit bump (`patch`/`minor`/`major`) or exact version (`vX.Y.Z`), honor it (while noting if the changelist suggests a different bump, e.g. `feat:` commits in a requested `patch`).

### Stage 2 — Prepare & Verify Release Commit (Isolated Worktree)

1. Create an isolated worktree:
   ```bash
   jj workspace add /home/jtdubs/dev/leaf/.worktrees/release-v<version> -r main --no-pager
   jj describe -m "chore(release): prepare v<version>" --no-pager -R /home/jtdubs/dev/leaf/.worktrees/release-v<version>
   ```
2. Update all version manifests in lockstep inside `.worktrees/release-v<version>`:
   - `Cargo.toml` (`[workspace.package].version = "<version>"`)
   - `packaging/aur/PKGBUILD` (`pkgver=<version>`, `pkgrel=1`)
   - `flake.nix` (`version = "<version>";`)
   - `packaging/fedora/leaf.spec` (`Version: <version>`, `Release: 1%{?dist}`, prepend dated `%changelog` entry)
   - Run `cargo check --workspace` inside `.worktrees/release-v<version>` to refresh `Cargo.lock`.
3. Update `CHANGELOG.md` inside `.worktrees/release-v<version>`:
   - Synthesize any commits since the last tag not yet reflected under `## [Unreleased]` into user-facing `### Added` / `### Changed` / `### Fixed` / `### Breaking Changes` bullets.
   - Move those items under a new dated heading `## [<version>] - YYYY-MM-DD` (matching the exact `Cargo.toml` version so `release.yml` extracts them cleanly).
   - Keep an empty `## [Unreleased]` heading directly above `## [<version>]`.
4. Verify everything inside `.worktrees/release-v<version>`:
   ```bash
   cargo fmt --all && just presubmit
   ```
   - Confirm `cargo tree -p leafctl` still has zero Smithay/Wayland deps.
   - If `cargo-deb` is installed locally, optionally run `just package-deb` to smoke-test `.deb` generation before pushing.
5. Land onto local `main` and prune the worktree (per `/land`):
   ```bash
   jj rebase -b <tip-change-id> -d main --no-pager -R /home/jtdubs/dev/leaf
   jj bookmark set main -r <tip-change-id> --no-pager -R /home/jtdubs/dev/leaf
   jj workspace forget release-v<version> --no-pager -R /home/jtdubs/dev/leaf
   rm -rf /home/jtdubs/dev/leaf/.worktrees/release-v<version>
   jj new main --no-pager -R /home/jtdubs/dev/leaf
   ```

### Stage 3 — Push & Tag Gate

1. Present the final `CHANGELOG.md` section, landed commit ID (`chore(release): prepare v<version>`), and exact commands to be run, and **confirm with the user before pushing** (unless explicitly pre-authorized in the current turn).
2. Push `main` first (using `jj`), then create and push the annotated git tag:
   ```bash
   jj git push --bookmark main --no-pager -R /home/jtdubs/dev/leaf
   git -C /home/jtdubs/dev/leaf tag -a v<version> -m "leaf v<version>" main
   git -C /home/jtdubs/dev/leaf push origin v<version>
   ```
   *(Annotated tags are created via `git tag -a` in the colocated repo because `jj` does not manage Git tags natively.)*

### Stage 4 — Monitor & Validate GitHub Actions

1. Wait for and watch the triggered `CI` (`ci.yml`) and `Release` (`release.yml`) workflow runs via `gh`:
   ```bash
   gh run list --repo jtdubs/leaf --limit 5
   gh run watch <run-id> --repo jtdubs/leaf --exit-status
   ```
2. Verify the published GitHub Release and attached artifacts:
   ```bash
   gh release view v<version> --repo jtdubs/leaf
   ```
   Confirm:
   - Release notes match `CHANGELOG.md` `## [<version>]`
   - `leaf_<version>-1_amd64.deb`, `leaf-v<version>-x86_64-unknown-linux-gnu.tar.gz`, and `SHA256SUMS` are attached
   - Pre-release flag matches expectations
3. Report the release URL, workflow status, and a copy-pasteable install snippet for Debian/Ubuntu (`gh release download v<version> -p '*.deb' && sudo apt install ./leaf_*.deb`). If any CI job fails, fetch the failing job logs (`gh run view <run-id> --log-failed`) and report the exact root cause.
