# Work Plan: Layout Save/Restore (`leafctl layout save` / `restore`) & Dev Reload

Operational work plan to add **layout export/import** supporting both **layout-only templates** (N-ary tree + receptacles + one-shot rules) and **layout + apps** (recording client `cmdline`/`cwd` via `SO_PEERCRED` + `/proc/<pid>` and re-spawning on restore), plus a `Justfile` `dev-reload` recipe (`save && exit && build && relaunch && restore`) for fast nested iteration.

---

- [ ] **Batch 1: Layout Save/Restore (`leaf-core`, `leaf-ipc`, `leafctl`, `leaf`) & `just dev-reload`**
  - **Scope & Primary Files**:
    - `crates/leaf-core/`:
      - `src/layout_template.rs` (or `src/tree.rs` + `src/workspace.rs`): Pure serializable `LayoutTemplate`, `WorkspaceTemplate`, `TreeNodeTemplate` (`Split { axis, children }` / `Leaf { app_id, title, spawn, cwd }` / `Receptacle`), and `FloatingTemplate { rect, app_id, title, spawn, cwd }`.
      - Pure `State::export_layout(workspace: Option<&str>) -> LayoutTemplate` (exports N-ary tree, weights, `LayoutMode`, floating rects, `app_id`/`title`, and `focused_workspace`).
      - Pure `State::restore_layout(template: &LayoutTemplate, target_workspace: Option<&str>, replace: bool) -> Result<RestorePlan, CoreError>`:
        - Rejects if any target workspace is non-empty unless `replace == true`.
        - When `replace == true`: clears existing receptacles (and closes or rejects live windows cleanly — document exact behavior; e.g., removes existing receptacles and closes existing windows via `Effect::CloseWindow` or detaches cleanly so `check_invariants()` always holds).
        - Atomically constructs the exact canonical N-ary tree of `Receptacle`s (normalizing and validating `weight > 0.0` & alternating axes), restores `LayoutMode`, arms FIFO one-shot `WindowRule`s targeting each created `NodeId` (`target_receptacle`) or floating `Rect`, and returns the list of `SpawnEntry { cmdline, cwd }` entries to launch.
        - Unit tests + `proptest` roundtrip tests (export → restore → verify exact normalized tree structure, weights, layout mode, armed rules, and all 6 invariants).
    - `crates/leaf-ipc/`:
      - `src/protocol.rs`: Add `Request::LayoutSave { workspace: Option<String>, all: bool, with_apps: bool }` and `Request::LayoutRestore { template: LayoutTemplate, workspace: Option<String>, spawn: bool, replace: bool }` (classified as `is_mutating() == true` for session-lock enforcement), plus `ResponseData::Layout(LayoutTemplate)`.
    - `crates/leaf/` (Smithay compositor):
      - `src/ipc/server.rs` & `src/state.rs`: Handle `LayoutSave` (when `with_apps == true`, resolve each window's Wayland client PID via `Client::get_credentials(&display_handle)` and read `/proc/<pid>/cmdline` + `/proc/<pid>/cwd`, gracefully skipping unreadable processes) and `LayoutRestore` (apply to `leaf-core`, emit `ConfigureWindow`/`RequestRedraw`, and when `spawn == true`, spawn each recorded `cmdline` in its `cwd` with `WAYLAND_DISPLAY` and `LEAF_SOCKET`).
      - Headless integration test in `crates/leaf/tests/`: connect 2–3 mock `wayland-client` windows with distinct `app_id`s in a nested N-ary layout → `LayoutSave` → close windows → `LayoutRestore` → connect fresh clients → assert they land in the exact restored receptacles with matching rects.
    - `crates/leafctl/`:
      - `src/cli.rs` & `src/format.rs`: Add `leafctl layout save [--workspace <name> | --all] [--with-apps]` (prints pretty JSON to stdout) and `leafctl layout restore [--workspace <name>] [--file <path>] [--spawn] [--replace]` (reads JSON from `--file` or stdin).
    - `Justfile`:
      - Add `dev-reload` recipe (`leafctl layout save --all --with-apps` → `leafctl exit` → `cargo build --bin leaf --bin leafctl` → relaunch `leaf` → wait for socket → `leafctl layout restore --spawn`).
  - **Key Invariants / Acceptance Criteria**:
    - `leaf-core` remains 100% pure (zero `/proc` or process-spawning IO — `leaf` enriches `spawn`/`cwd` on export and executes spawns on restore).
    - `layout restore` rejects non-empty target workspaces by default and succeeds with `--replace`.
    - Invalid/corrupted layout JSON (zero/negative weights, empty splits, non-finite floats) is rejected cleanly without mutating live state.
    - Both layout-only (`save` / `restore`) and layout+apps (`save --with-apps` / `restore --spawn`) work end-to-end.
    - `just presubmit` (Tier 1 + Tier 2 headless integration tests) passes cleanly.
  - **Verification Tier**: Tier 2: Headless & Nested Wayland (`just presubmit` + headless `wayland-client` save/restore integration test).
  - **Suggested Worktree Name**: `.worktrees/layout-save-restore`
