# Phase 0 Work Plan: Workspace Scaffold & Pure `leaf-core`

Operational work plan for **Phase 0** of [docs/roadmap.md](../roadmap.md): establish the Cargo workspace and build/verify the 100% pure window-management brain (`leaf-core`), NDJSON IPC protocol (`leaf-ipc`), declarative KDL config parser/validator (`leaf-config`), and zero-Smithay CLI (`leafctl`) before writing any Smithay compositor code.

**Phase 0 Exit Criteria:** `just presubmit` passes full unit + `proptest` suites; `leafctl validate` parses and validates a realistic KDL config mirroring the daily-driver `sway` setup without linking any GPU/Wayland libraries.

---

- [x] **Batch 1: Cargo Workspace Scaffold + Complete Pure `leaf-core` & `proptest` Suite**
  - **Scope & Primary Files**:
    - Workspace root: `Cargo.toml`, `Justfile` (`presubmit` running `fmt --check`, `clippy --workspace --all-targets -- -D warnings`, `test --workspace`), `.rustfmt.toml`, `clippy.toml`.
    - Stub crates so the workspace compiles end-to-end: `crates/leaf-ipc/`, `crates/leaf-config/`, `crates/leafctl/`, `crates/leaf/` (no Smithay dependency yet; pinned in Phase 1).
    - Complete `crates/leaf-core/`:
      - `src/id.rs`, `src/geometry.rs`, `src/types.rs`, `src/effect.rs` (generational `SlotMap` IDs serializing as opaque `u64` via `KeyData::as_ffi()`, `Rect`/`Point`/`Size`, `MIN_RATIO = 0.05` / `MAX_RATIO = 0.95`, domain enums/structs, `Effect`).
      - `src/state.rs`, `src/monitor.rs`, `src/workspace.rs` (global workspace pool, monitor viewports, bijection + swap-on-conflict, `last_workspace_by_output` hotplug restore, 0-monitor fallback, ad-hoc workspace GC).
      - `src/tree.rs`, `src/window.rs` (strict binary BSP tree, two-stage `Pending | Active` window lifecycle, workspace-scoped `preselect` on leaves or internal `Split`s, receptacles, `LongestSide`/`Spiral` auto-insertion, collapse & unmap repair).
      - `src/layout.rs`, `src/focus.rs`, `src/layers.rs` (`compute_layout` with leaf + `Split` divider rects, `smart_gaps`/`smart_borders` on leaf count == 1, `>= 1x1` configure clamping, `focus_history` MRU, geometric/hierarchical/layer focus, monocle, floating workspace-local coords, fullscreen auto-exit + `transient_for` sublayer).
      - `src/tree_ops.rs`, `src/rules.rs`, `src/action.rs` (`swap` with cycle guard, `move`, `rotate`, `flip`, `balance`, `equalize`, edge-based logical-pixel `resize`, `set_split_ratio`, `reposition_node`, static + one-shot window rules, `CoreAction`/`CoreEvent`/`State::apply`).
      - `tests/proptest_invariants.rs` (stateful `proptest` runner asserting all 7 invariants from [docs/bsp-model.md](../bsp-model.md#6-core-invariants-property-tested) after every step).
  - **Key Invariants / Acceptance Criteria**:
    - Zero Wayland/Smithay/async/IO dependencies in `leaf-core`.
    - Full dispatch-matrix unit tests covering `Leaf(Window)`, `Leaf(Receptacle)`, internal `Split`, and `Floating(Window)` behaviors, plus hotplug/0-monitor/two-stage-lifecycle/rules tests.
    - Stateful `proptest` suite exercises all mutations and passes all 7 invariants cleanly as part of `just presubmit`.
  - **Verification Tier**: Tier 1: Pure Host Logic (`just presubmit`).
  - **Suggested Worktree Name**: `.worktrees/phase0-leaf-core`

- [x] **Batch 2: `leaf-ipc` NDJSON Wire Protocol & `leaf-config` Declarative KDL Parser/Validator**
  - **Scope & Primary Files**:
    - `crates/leaf-ipc/`: `Cargo.toml`, `src/lib.rs`, `src/action.rs` (`ShellAction` wrapping `Core(CoreAction)` + `Spawn`, `ReloadConfig`, `Exit`, `EnterMode`, `OutputEnable`, `OutputDisable`, rule ops), `src/protocol.rs` (`Request`, `Response`, `Query`, `EventKind`, `IpcEvent`, NDJSON encode/decode, `Request::is_mutating()`), `src/snapshot.rs` (state snapshot builders from `&leaf_core::State`).
    - `crates/leaf-config/`: `Cargo.toml`, `src/lib.rs`, `src/schema.rs` (`Config`, `GeneralConfig`, `ThemeConfig`, `InputConfig`, `OutputConfig`, `WorkspaceConfig`, `SwitchConfig`, `Keybind`, `ModeConfig`, `Color`, conversion to `CoreConfig` + static `Vec<WindowRule>`), `src/parser.rs` (KDL parsing for all blocks in [docs/config-and-ipc.md](../config-and-ipc.md#2-declarative-kdl-configuration), including named `mode` + `one-shot` + `allow-when-locked`), `src/validate.rs` (side-effect-free semantic validation with `miette` diagnostics), `tests/fixtures/daily-driver.kdl`.
  - **Key Invariants / Acceptance Criteria**:
    - Both crates remain 100% pure (depend only on `leaf-core` + pure Rust crates; zero Smithay/Wayland).
    - Wire IDs serialize as opaque `u64`; responses follow `{ "ok": true, "data": ... }` / `{ "ok": false, "error": "..." }`; all `binds` map directly to `leaf_ipc::ShellAction`.
    - Unit tests verify NDJSON roundtrips, snapshots from populated `leaf_core::State`, `is_mutating()` classification, `daily-driver.kdl` parsing/validation, and invalid config `miette` diagnostics.
  - **Verification Tier**: Tier 1: Pure Host Logic (`just presubmit`).
  - **Suggested Worktree Name**: `.worktrees/phase0-ipc-config`

- [ ] **Batch 3: `leafctl` Zero-Smithay CLI (`validate` + Unix Socket IPC Client)**
  - **Scope & Primary Files**:
    - `crates/leafctl/`: `Cargo.toml`, `src/main.rs`, `src/cli.rs` (`clap` subcommands matching [docs/config-and-ipc.md](../config-and-ipc.md#cli-design-leafctl-): `query`, `node`, `workspace`, `monitor`, `rule`, `reload`, `exit`, `subscribe`, `validate`), `src/client.rs` (Unix domain socket NDJSON client resolving `$LEAF_SOCKET` / `$XDG_RUNTIME_DIR/leaf-$WAYLAND_DISPLAY.sock`, request/response + streaming `subscribe`), `src/format.rs` (human-readable & `--json` output formatters), `tests/cli_integration.rs`.
  - **Key Invariants / Acceptance Criteria**:
    - Zero Smithay/Wayland/DRM/EGL dependencies in `leafctl`.
    - `leafctl validate --config <path>` succeeds on `daily-driver.kdl` and exits non-zero with formatted `miette` diagnostics on invalid KDL.
    - Integration tests against a mock Unix socket server verify `query`, `node`, `rule`, and streaming `subscribe` (with initial `{ "ok": true }` ack) in both human-readable and `--json` formats.
    - Phase 0 exit criteria fully met (`just presubmit` green across all 5 workspace crates).
  - **Verification Tier**: Tier 1: Pure Host Logic (`just presubmit`).
  - **Suggested Worktree Name**: `.worktrees/phase0-leafctl`
