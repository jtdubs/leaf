# AGENTS.md

Guidance for coding agents and contributors working on `leaf`.

## Project Vision

`leaf` is a Wayland tiling compositor written in Rust on top of Smithay, inspired by the intuitive spatial model of `bspwm` (canonical alternating N-ary tiling tree, receptacles, monocle mode) paired with a modern declarative KDL configuration, a global workspace pool, and a clean subcommand IPC CLI (`leafctl`).

The primary target is a reliable daily driver replacing `sway` on both a desktop (NVIDIA RTX 4070 Ti, 4K outputs) and a HiDPI laptop (`eDP-1` fractional scaling, touchpad, lid switch), with full native Wayland and XWayland support.

## Essential References

- **Documentation Map**: [docs/README.md](docs/README.md) — Documentation layout and lifecycle (`book/` for user docs, `docs/` for engineering canon).
- **System Architecture**: [docs/architecture.md](docs/architecture.md) — Crate boundaries, async Wayland boundary, rendering, NVIDIA/HiDPI, and XWayland integration.
- **Spatial & Tiling Model**: [docs/tiling-model.md](docs/tiling-model.md) — Global workspace pool, monitors-as-viewports, canonical alternating N-ary tree, receptacles, monocle, floating, and core invariants.
- **Interaction Model**: [docs/interaction-model.md](docs/interaction-model.md) — Quasi-mode, latched Layout/Visual/Resize modes, persistent Mark, receptacles, sticky-depth navigation, and unified mouse gestures.
- **Config & IPC**: [docs/config-and-ipc.md](docs/config-and-ipc.md) — KDL config schema, mode-capable keybinding engine, `leafctl` CLI, and JSON IPC protocol.
- **Maintenance Policy**: [docs/maintenance.md](docs/maintenance.md) — Public-repo scope/non-goals, trust classes, label state machine, and agent escalation rules.
- **Roadmap**: [docs/roadmap.md](docs/roadmap.md) — Phased implementation plan toward daily-driver parity.
- **Active Work Plans**: [docs/plans/README.md](docs/plans/README.md) — Ephemeral batch execution plans.
- **Agent Skills**: `.agents/skills/` — `/audit`, `/plan-work`, `/implement`, `/review`, `/land`, `/orchestrate`, `/release`, `/manage-issue`, and `/manage-pr`.

## Architectural Rules (Non-Negotiable)

1. **Keep `leaf-core` 100% pure.**
   - `leaf-core` MUST NOT depend on `smithay`, `wayland-server`, `drm`, `input`, or any async/IO runtime.
   - All window-management logic (canonical alternating N-ary tiling tree, receptacles, workspaces, monitor viewports, floating layer, monocle mode, focus history, window rules, layout geometry) lives in `leaf-core` as a synchronous, deterministic state machine (`State + Command/Event -> Effects`).
   - `leaf-core` owns *desired* layout geometry. The Smithay shell (`leaf`) owns the asynchronous Wayland `configure` / `commit` handshake and rendering.

2. **Shared pure crates & lightweight `leafctl` CLI.**
   - `leaf-ipc` depends on `leaf-core` (staying 100% pure/Smithay-free) and holds the JSON IPC request/response/event protocol types and `ShellAction` wrapper around `leaf_core::CoreAction`.
   - `leaf-config` depends on `leaf-core` and `leaf-ipc` (no Smithay dependencies) and holds the KDL schema, parser, and semantic validator.
   - `leaf` is the Smithay compositor binary; `leafctl` is a tiny zero-Smithay CLI binary (`leafctl ...` for IPC, `leafctl validate` for offline config checking) so CLI invocations and CI validation never link GPU/DRM/seat libraries.

3. **XWayland readiness.**
   - Never leak `xdg-shell`-specific types into `leaf-core`. Windows are opaque `WindowId`s with normalized metadata (`app_id`, `title`, `class`, `instance`, `role`, `window_type`, `transient_for`, `is_xwayland`) so XWayland can be added later as a surface adapter.

4. **Atomic config reload.**
   - Reloading config must parse and validate completely before mutating live state. Invalid configs must leave the running session untouched and surface clear diagnostics.

## Engineering Boundaries & Style

- **No Backwards-Compatibility Shims (Internal APIs)**:
  - Never retain deprecated shims, `#[deprecated]` wrappers, or re-export bridges to avoid updating call sites.
  - When an internal abstraction or IPC/config schema changes, delete the old version and update all call sites in lockstep in the same commit.
  - Keep this pragmatic: it is a code-cleanliness rule, not a reason to invent complex anti-conflict bureaucracy.
- **Target Realism & Remediation Proportionality**:
  - Architect for our concrete target envelope (NVIDIA RTX 4070 Ti desktop + HiDPI laptop) rather than speculative hardware/topologies.
  - Prefer simple, direct Rust backed by `debug_assert!` invariants and tests over complex type-level gymnastics or defensive wrapper layers.
- **Smithay Pinning Policy**:
  - Pin Smithay to a specific **git commit** in workspace `Cargo.toml` (not a moving branch) and update deliberately on a regular cadence.
- **Dependency License Policy**:
  - `leaf` is licensed under `MIT-0`. All statically linked Rust crates must use permissive licenses in `deny.toml` (`MIT-0`, `MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Zlib`, `0BSD`, `Unlicense`, `Unicode-3.0`) — never introduce copyleft (GPL/LGPL/AGPL/MPL/EPL/CDDL) or non-commercial Rust dependencies. Dynamically linked C system libraries (e.g., LGPL `libudev`/`glibc`) are permitted only via dynamic linking.
  - Whenever adding or upgrading dependencies, run `just license-check` (also enforced in `just presubmit` and by `cargo deny check licenses` in CI). If a new permissive SPDX license is intentionally approved, update both `deny.toml` and `ALLOWED_SPDX_TOKENS` in `scripts/generate-third-party-licenses.py` in lockstep.
  - Precompiled GitHub Release artifacts (`.tar.gz` and `.deb`) must bundle `THIRD_PARTY_LICENSES.txt` generated by `scripts/generate-third-party-licenses.py` (which collects full license texts and Apache-2.0 `NOTICE` files from linked crates).
- **Rust Import Conventions**:
  - Import types and traits directly into scope with `use`; avoid inline 3+ segment paths.
  - For free functions, import the parent module and call `module::func(...)`.
- **Module & Test Organization**:
  - Organize production modules around a single cohesive domain. When a module accumulates multiple distinct concerns or clear subdomain boundaries emerge, split it into a multi-file module (`domain/mod.rs` + focused submodules) along those conceptual seams — never split mechanically (`foo_1.rs` / `foo_2.rs`) to satisfy an arbitrary line-count target.
  - Organize integration tests topically (`tests/<topic>.rs`) rather than by milestone/phase or into catch-all buckets. A large single-topic test file is fine; split only when natural sub-topics emerge, and factor repeated compositor/client harness setup into shared helpers (e.g., `tests/common/`).

## Jujutsu & Worktree Operations

This repo uses Jujutsu (`.jj`) colocated with Git (`.git`).

- **Default Workspace is Read-Only for Feature Code**: Keep the root checkout clean on `main`. All code changes and builds happen inside a dedicated Jujutsu workspace under `.worktrees/`.
- **Creating a Worktree**:
  ```bash
  jj workspace add .worktrees/<feature-name> -r main --no-pager
  ```
- **Strict Directory Confinement**: Run all file edits, builds, and test commands strictly inside `.worktrees/<feature-name>`.
- **Commit Management**:
  - Never run direct `git` commands (`git commit`, `git checkout`, `git push`).
  - Always pass `--no-pager` to every `jj` command (`jj status --no-pager`, `jj diff --no-pager`, `jj log --no-pager`).
  - Use Conventional Commits: `<type>: <summary>` (`feat`, `fix`, `docs`, `chore`, `test`, `refactor`).
  - Never push or publish to remotes autonomously. Landing onto local `main` via `/land` or `/orchestrate` is allowed once `just presubmit` and an independent `/review` (`APPROVE`) pass.

## Verification Tiers

Every change must pass its designated Verification Tier before landing:

- **Tier 1 (Pure Host Logic)**: `leaf-core`, `leaf-config`, `leaf-ipc`.
  - *Criteria*: `just presubmit` (`cargo test` including `proptest` invariants, `clippy`, `fmt --check`, `license-check`).
  - Maintain property-based tests asserting tiling tree validity (no orphans/cycles, alternating axes, weights in bounds), non-overlapping workarea partition, monitor-to-workspace bijection, and focus consistency.
- **Tier 2 (Headless & Nested Wayland)**: Smithay protocol wiring, rendering, IPC server, input/keybinding engine.
  - *Criteria*: Tier 1 checks + headless `wayland-client` integration tests (protocol, synthetic input, multi-output/hotplug, IPC) + **headless offscreen pixel-assertion render tests** (verifying fractional-scaling seams, uniform borders, CSD offsets, drop/split overlays, layer ordering, and session-lock opacity via offscreen `GlesRenderer` / `llvmpipe` FBO readback), plus nested `winit` smoke verification where interactive feel changed.
  - **Non-Blocking Rule**: Interactive `winit` compositor runs never exit on their own; never launch an interactive compositor and wait passively for it to terminate.
- **Tier 3 (Bare-Metal TTY / Hardware Gate)**: DRM/GBM/udev backend, NVIDIA `linux-drm-syncobj-v1` explicit sync, hardware cursor planes, `libinput` laptop touchpad/lid-switch, VT switching.
  - *Criteria*: Tier 1 & 2 checks + independent `/review` (`APPROVE`). Changes may land onto local `main` without blocking on manual TTY confirmation, but MUST include a concrete bare-metal hardware smoke-test checklist (desktop NVIDIA / laptop TTY) in the handoff summary.
