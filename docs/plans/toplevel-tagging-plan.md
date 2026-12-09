# Toplevel Tagging (`xdg_toplevel_tag_v1`) — Work Plan

**Goal:** Wire pinned Smithay's `XdgToplevelTagManager` (`xdg_toplevel_tag_manager_v1` v1) into `WindowMeta.tag`, expose regex `tag` matching in KDL `window-rule` blocks and `leafctl rule add`, and surface tags in `leafctl` window/rule queries and IPC snapshots.

## Architectural Decisions (Locked)

1. **Core Domain & Normalization (`leaf-core`):**
   - Add `pub tag: Option<String>` (with `#[serde(default)]`) to `WindowMeta` (`crates/leaf-core/src/types.rs`).
   - Empty tag strings (`""`) from Wayland clients are normalized to `None` in the shell adapter (`extract_window_meta`), allowing clients to clear a previously set tag cleanly and ensuring `WindowMeta.tag` never stores `Some("")`.
   - Add `pub tag: Option<String>` to `RuleMatcher` and `tag: Option<CompiledPattern>` to `CompiledRuleMatcher` (`crates/leaf-core/src/rules.rs`), validated as a regex in `RuleMatcher::validate()` and matched against `meta.tag.as_deref()`.
   - `set_toplevel_description` is accepted by Smithay's `XdgToplevelTagManager` (stored in `XdgToplevelTagSurfaceData`) with a no-op `XdgToplevelTagHandler::set_description` override; `WindowMeta` tracks only the machine-matchable `tag` per roadmap scope.
2. **Lifecycle & Rule Timing:**
   - Per `docs/config-and-ipc.md`, `window-rule`s evaluate **once** at initial window placement (Stage-1 initial empty commit). When a client calls `set_toplevel_tag` before its initial commit, `extract_window_meta` reads `XdgToplevelTagSurfaceData::tag()` so `on_window_pending` matches `tag` rules on initial configure.
   - Subsequent `set_toplevel_tag` calls on an already-mapped toplevel trigger `XdgToplevelTagHandler::set_tag`, which resolves the managed `ToplevelSurface` via `self.xdg_shell_state.get_toplevel(&toplevel)` and dispatches `CoreEvent::WindowMetaUpdated` via `sync_window_meta_update`—updating `Window.meta.tag` for IPC/`leafctl` queries (and emitting `CoreIpcEvent::WindowChanged`) without retroactively re-running placement rules.
   - `XdgToplevelTagHandler::set_tag` must safely ignore calls for pending (pre-Stage-1) or unmapped (post-null-buffer-unmap) toplevels not currently in `surface_to_window` without panicking.
3. **Config, IPC & CLI (`leaf-config`, `leaf-ipc`, `leafctl`):**
   - KDL `window-rule` `match` nodes accept `tag="<regex>"` with span-tracked regex validation in `WindowRuleSpans` (`crates/leaf-config/src/validate.rs`).
   - `leaf-ipc` `WindowSnapshot.meta` already embeds `WindowMeta`, so JSON queries (`query windows`, `query ring`, `query hud`, `TreeSnapshot.floating`, and `query rules`) automatically include `tag`.
   - `leafctl rule add` accepts `--tag <REGEX>`; `leafctl query rules` displays `tag=<regex>` in `format_rule`; `leafctl query windows` (and Ring/HUD listings via `format_windows`) displays `tag={tag:?}` when present (cleanly quoting tags with spaces or special characters).
   - `leaf-core` remains 100% pure/Smithay-free; `leafctl` remains zero-Smithay.

---

## Batches

- [ ] **Batch 1: End-to-End Toplevel Tagging (`leaf-core`, `leaf-config`, `leafctl`, `leaf` Smithay Protocol & Docs Closeout)**
  - **Scope & Primary Files:**
    - `crates/leaf-core/src/types.rs`, `crates/leaf-core/src/rules.rs`: add `tag: Option<String>` to `WindowMeta` and `RuleMatcher`, wire into `RuleMatcher::validate()`, `CompiledRuleMatcher::compile()`, and `CompiledRuleMatcher::matches()`; update exhaustive struct literals across workspace tests and `crates/leaf/src/handlers/xwayland.rs` (`tag: None`).
    - `crates/leaf-config/src/parser/blocks.rs`, `crates/leaf-config/src/validate.rs`, `crates/leaf-config/tests/config_parsing.rs`: parse `match tag="<regex>"` in `parse_window_rule`, add `tag: Option<LocatedSpan>` to `WindowRuleSpans`, validate regex with source spans, and add unit tests for valid/invalid `tag` rules.
    - `crates/leafctl/src/cli.rs`, `crates/leafctl/src/format.rs`: add `--tag <REGEX>` to `RuleAddArgs`, surface `tag={tag:?}` in `format_windows` and `tag=...` in `format_rule`, and add unit tests covering CLI parsing and text formatting (including tags with spaces).
    - `crates/leaf/src/state/mod.rs`, `crates/leaf/src/handlers/xdg_shell.rs`: register `XdgToplevelTagManager::new::<Self>(&display_handle)` on `LeafState`, implement `XdgToplevelTagHandler for LeafState` (reusing existing `smithay::delegate_dispatch2!(LeafState)` in `crates/leaf/src/handlers/mod.rs`), resolve `ToplevelSurface` via `self.xdg_shell_state.get_toplevel(&toplevel)`, read `XdgToplevelTagSurfaceData::tag()` in `extract_window_meta` (normalizing `""` to `None`), and sync live updates via `sync_window_meta_update`.
    - `crates/leaf/tests/headless_wayland.rs`: add Tier 2 headless `wayland-client` integration tests verifying `xdg_toplevel_tag_manager_v1` global binding, pre-initial-commit `set_toplevel_tag` matching a `window-rule` + appearing in IPC `QueryWindows`, post-map `set_toplevel_tag` updating `WindowMeta.tag` live without retroactively moving/floating the window, empty-string `""` clearing `tag` to `None`, and safe no-op handling on pre-Stage-1 and post-null-buffer-unmap toplevels.
    - Closeout docs: `docs/architecture.md`, `docs/config-and-ipc.md`, `docs/man/leaf-config.5`, `book/src/reference/protocols.md`, `book/src/reference/configuration.md`, `docs/testing/README.md`, and `docs/roadmap.md` (remove completed Toplevel Tagging item from `## Backlog`).
  - **Key Invariants / Acceptance Criteria:**
    - `leaf-core` remains 100% pure/Smithay-free; `leafctl` remains zero-Smithay.
    - `RuleMatcher::validate()` and `leaf-config` reject invalid regexes in `match tag="..."` with accurate spans.
    - Pre-commit `set_toplevel_tag` is visible during Stage-1 initial empty commit rule evaluation; post-map updates mutate `WindowMeta.tag` via `CoreEvent::WindowMetaUpdated` without retroactively re-running placement rules.
    - Empty tag strings (`""`) normalize to `None`.
    - Unit tests (`leaf-core`, `leaf-config`, `leafctl`) and Tier 2 headless `wayland-client` integration tests pass.
    - `just presubmit` passes cleanly.
  - **Verification Tier:** Tier 2 (Headless & Nested Wayland)
  - **Suggested Worktree Name:** `.worktrees/toplevel-tagging`
