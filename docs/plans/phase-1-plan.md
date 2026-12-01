# Phase 1 Work Plan: Nested Wayland Compositor (`winit` Backend)

Operational work plan for **Phase 1** of [docs/roadmap.md](../roadmap.md): build the `leaf` Smithay Wayland compositor binary (`crates/leaf`) on top of pure `leaf-core`, `leaf-ipc`, and `leaf-config` so `leaf` runs nested inside `sway` via `winit`, tiles real GPU-accelerated Wayland applications (`alacritty`, `foot`, `google-chrome-stable`) with crisp fractional scaling, and is controlled live via `leafctl` and KDL keybindings.

**Phase 1 Exit Criteria:** Comfortable interactive tiling session inside a `winit` window with GPU-accelerated apps (`zwp_linux_dmabuf_v1`), crisp fractional scaling, preselection, receptacles, monocle, floating, workspaces, and `leafctl` working cleanly; `just presubmit` passes all unit, `proptest`, headless multi-output `wayland-client`, and offscreen `GlesRenderer` pixel-assertion tests.

---

- [ ] **Batch 1: Smithay Shell Foundation, Core Wayland Protocols & Headless Harness**
  - **Scope & Primary Files**:
    - Workspace root: `Cargo.toml` — pin `smithay` to a specific git `rev` with Phase 1 features (`backend_winit`, `backend_egl`, `renderer_gl`, `wayland_frontend`, `xkbcommon`), plus `calloop`, `tracing`, `tracing-subscriber`, and dev-dependencies (`wayland-client`, `wayland-protocols`) for headless tests.
    - `crates/leaf-core/src/layout.rs` — add `selected_split_rect: Option<Rect>` to `WorkspaceLayout` (populated when `ws.focused_target` points to an internal `NodeKind::Split` node).
    - `crates/leaf/Cargo.toml`, `crates/leaf/src/lib.rs` — expose `leaf` as both lib + bin so integration tests can drive the headless compositor in-process.
    - `crates/leaf/src/state.rs` — `LeafState` owning `leaf_core::State`, `Config`, Smithay protocol states (`CompositorState`, `ShmState`, `SeatState`, `OutputManagerState`, `XdgShellState`, `XdgDecorationState`, `DataDeviceState`, `DmabufState`, `FractionalScaleManagerState`, `ViewporterState`, `CursorShapeManagerState`), `pending_toplevels`, `mapped_windows` (`WindowId <-> ToplevelSurface`), output registry (`MonitorId <-> Output`), and `ShellFocusArbiter` (structured for Phase 3 lock/layer tiers; Phase 1 active tiers: `xdg_popup` grab → `leaf_core` derived `focused_window`).
    - `crates/leaf/src/handlers/` (`mod.rs`, `compositor.rs`, `xdg_shell.rs`, `seat.rs`, `dmabuf.rs`, `output.rs`):
      - Two-stage `xdg_toplevel` lifecycle: `new_toplevel` tracks pending surface → initial empty commit calls `core.on_window_pending(meta)` (synthesizing `WindowType::Dialog` when `parent.is_some()` or `min_size == max_size > 0`) and sends initial `configure` with target inner `Rect` (`>= 1x1`), all four `Tiled{Left,Right,Top,Bottom}` states when tiled, and `set_bounds` → first non-null buffer commit fires `CoreEvent::WindowActivated` → destroy cleans up pending or fires `CoreEvent::WindowUnmapped`.
      - `xdg_popup` positioning constrained against full monitor `geometry` (never parent tiled slot).
      - `zxdg_decoration_manager_v1` preferring `ServerSide`; `wp_fractional_scale_v1` (`round(scale * 120)`) + `wp_viewporter`; `wl_data_device`; `wp_cursor_shape_manager_v1`.
      - `Effect` executor translating `ConfigureWindow`, `CloseWindow`, `ReevaluateFocus`, `EmitIpcEvent`, `RequestRedraw` to Smithay calls.
    - `crates/leaf/src/backend/headless.rs` & `crates/leaf/tests/headless_wayland.rs` — headless backend + real `wayland-client` integration tests.
  - **Key Invariants / Acceptance Criteria**:
    - `leaf-core`, `leaf-ipc`, `leaf-config`, and `leafctl` remain 100% Smithay-free.
    - Pending `xdg_toplevel` destroyed before committing a buffer leaves zero ghost nodes in `leaf-core`.
    - Initial `xdg_surface.configure` carries exact target `content_rect`, all four `Tiled*` states when tiled, and `set_bounds` before first buffer commit.
    - `xdg_popup` is constrained against full monitor geometry, not parent tiled slot.
    - Headless integration tests simulate 2+ outputs and live output hotplug (detach/reattach), preserving workspace bijection and re-configuring windows.
    - `just presubmit` passes (`fmt-check`, `clippy`, all tests).
  - **Verification Tier**: `Tier 2: Headless/Nested Wayland`
  - **Suggested Worktree Name**: `.worktrees/leaf-wayland-shell`

- [ ] **Batch 2: `GlesRenderer`, Fractional-Scale Geometry, Borders/Overlays & `winit` Backend**
  - **Scope & Primary Files**:
    - `crates/leaf/src/render/geometry.rs` — exact fractional-scale math: logical output size `ceil(physical / scale)`, edge-based physical rounding (`p_x0 = round(x * s)`, `p_x1 = round((x + w) * s)`, `p_w = p_x1 - p_x0`), and integer-snapped uniform border thickness `max(1, round(border_width * scale))`.
    - `crates/leaf/src/render/mod.rs` — `GlesRenderer` render element assembly from `WorkspaceLayout` + `ThemeConfig` + `GeneralConfig`:
      - Solid background fill, tiled/monocle/floating/fullscreen layers (with `above_fullscreen` transient dialogs).
      - Uniform solid borders (focused / focused-inactive / unfocused, respecting `smart_borders` and `smart_gaps`).
      - CSD `window_geometry` offset (`-xdg_surface.window_geometry.loc`) so CSD shadows align flush with server borders.
      - Oversized `min_size` buffer clipping to slot `content_rect` (preserving exact BSP partition).
      - Translucent preselection preview overlay (`layout.preselect_rect`) and internal-`Split` selection bounding-box highlight (`layout.selected_split_rect`).
      - Dedicated unclipped `xdg_popup` pass above parent's layer.
    - `crates/leaf/src/backend/winit.rs` — `winit` backend + `GlesRenderer` + `zwp_linux_dmabuf_v1` EGL import + `OutputDamageTracker` + frame callbacks.
    - `crates/leaf/src/main.rs` — `clap` CLI (`--config <path>`, `--nested-mod <alt|super>`), `tracing` setup, config loading (falling back to `Config::default()` if default path missing), and `winit` launch.
    - `crates/leaf/tests/offscreen_render.rs` — offscreen `GlesRenderer` FBO (`EGL` surfaceless / `llvmpipe` fallback) pixel-assertion tests.
  - **Key Invariants / Acceptance Criteria**:
    - Offscreen RGBA framebuffer pixel-assertion tests verify:
      1. Zero 1-physical-px background seams or overlaps between adjacent tiled windows at `scale = 1.5`.
      2. Identical physical border thickness on all four edges at `1.5x` and `2.0x`.
      3. CSD surface with non-zero `window_geometry.loc` aligns flush inside its server border.
      4. Oversized client buffer is clipped cleanly to `content_rect` without bleeding into borders or neighbors.
      5. Preselection overlay and internal-`Split` highlight render at expected coordinates with alpha blending.
    - Nested `winit` launches cleanly and renders a live Wayland client window (non-blocking smoke check).
    - `just presubmit` passes.
  - **Verification Tier**: `Tier 2: Headless/Nested Wayland`
  - **Suggested Worktree Name**: `.worktrees/leaf-renderer-winit`

- [ ] **Batch 3: Input, Mode-Capable Keybinding Engine & Interactive Pointer Move/Resize**
  - **Scope & Primary Files**:
    - `crates/leaf/src/input/keybinds.rs` — mode-capable keybinding engine (`"default"` chords, persistent `enter-mode`, `one-shot=#true` leaders auto-returning to `"default"` with `IpcEvent::ModeChanged`, `--nested-mod` modifier remapping, XKB keymap setup from `Config.input.keyboard`).
    - `crates/leaf/src/input/mod.rs` — `ShellAction` dispatcher (`Core` → `leaf_core::State::apply`, `Spawn` with `WAYLAND_DISPLAY` + `LEAF_SOCKET` env, `EnterMode`, `Exit`, `OutputEnable`/`OutputDisable`, `ReloadConfig` hook).
    - `crates/leaf/src/input/pointer.rs` — pointer hit-testing (respecting CSD `window_geometry` offset, floating-over-tiled Z-order, fullscreen, `xdg_popup` grabs), click-to-focus + `focus_follows_mouse`, `Mod4 + left-drag` (floating move + tiled `RepositionNode` drag-to-reposition with drop-zone preview), `Mod4 + right-drag` (floating resize + tiled split resize), direct split-divider dragging using `WorkspaceLayout.dividers` + `wp_cursor_shape_manager_v1` cursor updates, and interactive resize configure-coalescing (at most one pending configure in flight per window).
    - `crates/leaf/src/backend/winit.rs` — wire `winit` keyboard & pointer events into the unified input pipeline.
    - `crates/leaf/tests/headless_input.rs` — synthetic keyboard & pointer input integration tests.
  - **Key Invariants / Acceptance Criteria**:
    - Matched chords, persistent modes, and one-shot leader modes execute actions with zero key-leak to focused clients and emit `ModeChanged`.
    - Direct split-divider drag and `Mod4 + right-drag` update ratios/floating rects with configure-coalescing (never flooding unacked configures).
    - `Mod4 + left-drag` repositions tiled nodes via `RepositionNode` and moves floating windows via `MoveFloating`.
    - `just presubmit` passes.
  - **Verification Tier**: `Tier 2: Headless/Nested Wayland`
  - **Suggested Worktree Name**: `.worktrees/leaf-input-keybinds`

- [ ] **Batch 4: Unix Socket IPC Server, Event Subscriptions, Atomic Reload & E2E Suite**
  - **Scope & Primary Files**:
    - `crates/leaf/src/ipc/mod.rs`, `crates/leaf/src/ipc/server.rs` — Unix domain socket listener at `$XDG_RUNTIME_DIR/leaf-<wayland-display>.sock` (exported as `$LEAF_SOCKET` to child processes, cleaned up on exit), registered on `calloop` with non-blocking `UnixStream` clients, NDJSON framing (`leaf_ipc`), bounded per-subscriber outbound queues (evicting slow/wedged subscribers cleanly without stalling the compositor), and `Request::is_mutating()` lock-state gate hook.
    - `crates/leaf/src/config_reload.rs` — atomic config reload (parse + validate completely via `leaf_config::load_from_path` before mutating live state; on failure keep live state untouched and return structured error; on success reconcile `CoreConfig`, `static_rules`, workspace `preferred_output`, `ThemeConfig`, `GeneralConfig`, `InputConfig`, `binds`/`modes`, reset `current_mode` to `"default"` with `ModeChanged`, and never re-run `spawn-at-startup`), plus initial `spawn-at-startup` execution once Wayland + IPC sockets are bound.
    - `crates/leaf/tests/e2e_phase1.rs` — full Phase 1 end-to-end integration test combining real `wayland-client` connections, `leafctl` / IPC socket client, synthetic input, 2-output hotplug, event subscriptions, slow-subscriber eviction, and atomic reload.
  - **Key Invariants / Acceptance Criteria**:
    - `leafctl` subcommands (`query`, `node`, `workspace`, `monitor`, `rule`, `subscribe`, `reload`, `exit`) work end-to-end against live `leaf`.
    - Slow/wedged IPC subscriber is disconnected cleanly without blocking Wayland event dispatch.
    - Invalid config reload leaves live state untouched and returns a diagnostic error; valid reload reconciles state and resets mode to `"default"`.
    - Full E2E test verifies initial-configure → tile → preselect → split → swap/reposition → IPC query/subscribe → reload across 2+ outputs and hotplug.
    - Interactive `winit` smoke verification with real Wayland apps (`alacritty`/`foot`/`google-chrome-stable`) and `leafctl`.
    - `just presubmit` passes across all 5 workspace crates.
  - **Verification Tier**: `Tier 2: Headless/Nested Wayland`
  - **Suggested Worktree Name**: `.worktrees/leaf-ipc-reload`
