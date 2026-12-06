# Phase 4c Work Plan: Final TODO Cleanup (Idle-Frame Damage Caching & `xdg-shell` Edge Cases)

Operational work plan to resolve the **5 remaining `TODO`s** across the entire `leaf` codebase, achieving true zero-damage idle frames and clean `xdg-shell` edge-case handling for daily-driver apps and games.

**Exit Criteria:** Zero `TODO` / `FIXME` / `todo!()` / `unimplemented!()` markers remain in `crates/`, and `just presubmit` passes all Tier 1 + Tier 2 tests (including new regression tests for all 5 fixes).

---

- [ ] **Batch 1: Stable Solid-Element Damage Caching & `xdg-shell` Edge-Case Fixes**
  - **Scope & Primary Files**:
    - `crates/leaf/src/render/mod.rs` & `crates/leaf/src/state.rs`:
      - Add a lightweight `SolidElementCache` storing stable `(Id, CommitCounter, Rectangle<i32, Physical>, Color32F)` entries keyed by `(WindowId, BorderEdge)` for window borders and `(MonitorId, OverlayKind)` for preselect / selection / drop / session-lock overlays (pruning entries for unmapped windows / removed monitors).
      - Only increment `CommitCounter` when an element's physical rect or color actually changes, so Smithay's `OutputDamageTracker` sees **zero damage** on unchanged idle frames (resolves `render/mod.rs` TODOs on border strips and overlays).
    - `crates/leaf/src/handlers/xdg_shell.rs` & `crates/leaf/src/state.rs`:
      - **Pre-initial-commit `fullscreen_request`**: Record `initial_fullscreen: bool` on `PendingToplevel` when `fullscreen_request` arrives before the initial empty commit (and clear it on `unfullscreen_request`), then apply fullscreen immediately once `on_window_pending` registers the window so Wayland games/video players requesting fullscreen on launch start fullscreen cleanly.
      - **Null-buffer unmap (`BufferAssignment::Removed`)**: When an already-mapped `xdg_toplevel` commits a null buffer, transition it back to `pending_toplevels` (removing it from `leaf-core` via `WindowUnmapped` without destroying the `ToplevelSurface`), so clients that hide-and-reshow a window re-enter the two-stage pending → initial-configure → active lifecycle cleanly with zero blank/frozen slots.
      - **Nested `xdg_popup` constraint offset**: When constraining an `xdg_popup` whose immediate parent is another `xdg_popup` (e.g., submenus in Chrome / VS Code / GTK), subtract the accumulated parent popup chain's toplevel-relative offset so `positioner.get_unconstrained_geometry(target)` computes the constraint rect in immediate-parent coordinates.
    - `crates/leaf/tests/headless_wayland.rs` & `crates/leaf/tests/offscreen_render.rs`:
      - Add Tier 2 tests verifying:
        1. **Idle-frame zero damage**: Two consecutive `OutputDamageTracker::render_output` calls with a bordered tiled window (and with a static preselect overlay) produce `Some(damage)` on frame 1 and `None` (zero damage) on frame 2, and produce damage again immediately when focus/border color or rect changes.
        2. **Pre-commit fullscreen**: A mock `xdg_toplevel` calling `set_fullscreen` before its initial empty commit receives a `Fullscreen` state in its initial configure and maps fullscreen.
        3. **Null-buffer unmap & re-map**: An active `xdg_toplevel` committing a null buffer is removed from `leaf-core` cleanly, and subsequently committing a fresh non-null buffer re-maps cleanly into the layout.
        4. **Nested popup constraint**: A child `xdg_popup` parented to an offset parent `xdg_popup` near the monitor edge is constrained within monitor bounds using immediate-parent coordinates.
  - **Key Invariants / Acceptance Criteria**:
    - `rg "TODO|FIXME|todo!|unimplemented!" crates/` returns zero matches.
    - `OutputDamageTracker` reports zero damage on idle frames with bordered windows and static overlays.
    - All Tier 1 and Tier 2 tests pass (`just presubmit`).
  - **Verification Tier**: Tier 2: Headless & Nested Wayland (`just presubmit` + headless `wayland-client` & offscreen damage/render tests).
  - **Suggested Worktree Name**: `.worktrees/phase4c-todo-cleanup`
