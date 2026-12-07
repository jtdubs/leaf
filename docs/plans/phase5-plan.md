# Phase 5 Operational Work Plan: Public Release Readiness (Public Beta Gate)

**Target Phase:** [Phase 5: Public Release Readiness (Public Beta Gate)](../roadmap.md#phase-5-public-release-readiness-public-beta-gate--planned)
**Goal:** Close the day-1 usability, input/Wayland protocol, packaging, CI/release, and documentation gaps needed to publish `leaf` publicly on GitHub so outside users can install, boot, configure, and use it safely.

---

## Dependency Order

```text
Batch 1 (Fallback Config & `include`)
   └─▶ Batch 2 (Session Integration, Install Layout & `leafctl` Completions)
          └─▶ Batch 3 (Per-Device `libinput` & Multi-Layout XKB Switching)
                 └─▶ Batch 4 (`keyboard-shortcuts-inhibit` & Foreign Toplevel Protocols)
                        └─▶ Batch 5 (`zwlr_gamma_control_manager_v1` / DRM CRTC Gamma)
                               └─▶ Batch 6 (DnD Drag-Icon Rendering & Wayland ↔ XWayland DnD)
                                      └─▶ Batch 7 (GitHub Actions CI, `cargo-deb` & Releases)
                                             └─▶ Batch 8 (Public Docs, Repo Hygiene & Roadmap)
```

---

## Batches

- [x] **Batch 1: Built-In Fallback Config & Config `include` Directives**
  - **Scope & Primary Files**:
    - `crates/leaf-config/src/parser/mod.rs`, `crates/leaf-config/src/parser/blocks.rs`, `crates/leaf-config/src/validate.rs`, `crates/leaf-config/src/schema.rs`, `crates/leaf-config/src/lib.rs`:
      - Add top-level `include "<path>"` directive (with optional `optional=#true` property) resolved relative to the including file's parent directory (supporting `~/` expansion).
      - Enforce include-cycle detection (canonicalized path stack) and a bounded recursion depth (e.g., max depth 16), reporting clear `miette` diagnostics with the exact source file (`NamedSource`) and span of any syntax or semantic error inside an included file.
      - Support merging repeated blocks across included files cleanly (e.g., `outputs`, `workspaces`, `window_rules`, `spawn_at_startup`, `binds`/`modes`, and last-wins overrides for scalar fields in `general`/`theme`/`cursor`/`input`/`switches`), while still rejecting duplicate output names, duplicate workspace names, and duplicate keybindings in the same mode.
      - Add a built-in safe fallback configuration (`Config::fallback_default()`) with sane day-1 defaults: `Mod4` quasi-mode + Layout/Visual/Resize modes, terminal launcher (probing `$TERMINAL`, then common Wayland/X11 terminals such as `alacritty`, `foot`, `kitty`, `wezterm`, `ghostty`, `gnome-terminal`, `xterm` via a small shell snippet or helper), close window (`x`), directional focus (`h/j/k/l` + arrows), workspaces `1`..`10`, `reload-config`, and `exit`.
    - `crates/leaf/src/main.rs` & `crates/leaf/src/config_reload.rs`:
      - Startup config lookup order when `--config` is omitted: `$XDG_CONFIG_HOME/leaf/config.kdl` (or `~/.config/leaf/config.kdl`) → `/etc/leaf/config.kdl` → built-in `Config::fallback_default()` (never trapping a display-manager user on a blank screen with zero keybindings).
      - Atomic `leafctl reload`: when `--config` was omitted and startup fell back to `/etc/leaf/config.kdl` or `Config::fallback_default()`, re-evaluate the lookup chain (`$XDG_CONFIG_HOME/leaf/config.kdl` → `/etc/leaf/config.kdl`) so creating `~/.config/leaf/config.kdl` and reloading picks it up immediately. Re-read root config + all `include`d files and validate completely before mutating live state; if an included file has a syntax/validation/IO error, live state remains completely untouched and the error identifies the offending file.
    - `crates/leaf-config/tests/config_parsing.rs` & `crates/leafctl/tests/cli_integration.rs`:
      - Unit & CLI integration tests for multi-file `include` trees, `optional=#true` missing files, required missing files, cycle detection, error diagnostics pointing to included files, and `Config::fallback_default()` validity.
  - **Key Invariants / Acceptance Criteria**:
    - `leaf-core`, `leaf-ipc`, and `leaf-config` remain 100% pure (zero Smithay/Wayland dependencies).
    - `Config::fallback_default()` passes `validate_config_standalone` and provides working bindings to spawn a terminal, focus/navigate, close windows, switch workspaces, reload config, and exit.
    - `leafctl validate --config <root>` validates `include` hierarchies offline and surfaces file-accurate `miette` diagnostics on syntax, missing-file, cycle, or semantic errors.
    - `reload_config` leaves live state untouched when any included file fails validation.
  - **Verification Tier**: `Tier 1: Host` (`just presubmit`).
  - **Suggested Worktree Name**: `.worktrees/phase5-fallback-config-include`

- [x] **Batch 2: Session Integration, Install Layout & `leafctl` Shell Completions**
  - **Scope & Primary Files**:
    - `contrib/leaf-portals.conf`: `xdg-desktop-portal` routing config (`[preferred]`, `default=gtk`, `org.freedesktop.impl.portal.Screencast=wlr`, `org.freedesktop.impl.portal.Screenshot=wlr`).
    - `contrib/systemd/leaf-session.target`: Optional `systemd --user` session target (`BindsTo=graphical-session.target`, `Wants=graphical-session-pre.target`, `After=graphical-session-pre.target`) for user services (`waybar`, `mako`, `gammastep`, `hyprpolkitagent`).
    - `contrib/leaf.desktop`: Use `Exec=leaf` (PATH-resolved so both `/usr/bin/leaf` from `.deb` and `/usr/local/bin/leaf` from `just install` work cleanly).
    - `crates/leaf/src/config_reload.rs` & `crates/leaf/src/main.rs`: Best-effort, non-blocking `systemctl --user start --no-block leaf-session.target` after session environment export on non-headless startup, and best-effort `systemctl --user stop --no-block leaf-session.target` on clean compositor exit.
    - `Cargo.toml`, `crates/leafctl/Cargo.toml`, `crates/leafctl/src/cli.rs`, `crates/leafctl/src/main.rs`:
      - Add `clap_complete` workspace dependency (pure, zero Smithay).
      - Add `leafctl completions <bash|zsh|fish>` subcommand printing generated completions to stdout.
    - `Justfile`:
      - Update `install` recipe to support `PREFIX` / `DESTDIR` (defaulting to `/usr/local`) and install `leaf`, `leafctl`, `contrib/leaf.desktop`, `contrib/leaf-portals.conf` (`/usr/share/xdg-desktop-portal/leaf-portals.conf`), `contrib/systemd/leaf-session.target` (`/usr/lib/systemd/user/leaf-session.target`), default config (`/etc/leaf/config.kdl`), and generated bash/zsh/fish completions.
    - `crates/leafctl/tests/cli_integration.rs`: Tests verifying `leafctl completions bash|zsh|fish` exit 0 and emit non-empty valid completion scripts.
  - **Key Invariants / Acceptance Criteria**:
    - `leafctl` remains zero-Smithay (no GPU/DRM/Wayland/libinput linkage).
    - `leaf-session.target` activation/stop is strictly best-effort and never blocks or fails startup on non-systemd or headless systems.
    - `contrib/config.kdl` continues to parse and validate cleanly via `leafctl validate`.
  - **Verification Tier**: `Tier 1: Host` (`just presubmit`).
  - **Suggested Worktree Name**: `.worktrees/phase5-session-install-completions`

- [x] **Batch 3: Richer Per-Device `libinput` Configuration & Multi-Layout XKB Switching**
  - **Scope & Primary Files**:
    - `Cargo.toml` & `crates/leaf/Cargo.toml`:
      - Add `input = { version = "0.10", default-features = false, features = ["libinput_1_21"] }` so Cargo feature unification enables `config_dwtp_is_available` / `config_dwtp_set_enabled` on `smithay::reexports::input::Device`.
    - `crates/leaf-ipc/src/action.rs`, `crates/leaf-ipc/src/protocol.rs`, `crates/leaf-ipc/src/snapshot.rs`:
      - Add `XkbLayoutTarget` (`Next`, `Prev`, `Index(u32)`) and `ShellAction::SwitchXkbLayout { target: XkbLayoutTarget }`.
      - Expose active XKB layout index/name via a dedicated `Query::Inputs` response (shell-populated in `leaf`, keeping `leaf-core` 100% pure) so bars/scripts can display the current keyboard layout.
    - `crates/leafctl/src/cli.rs`, `crates/leafctl/src/format.rs`, `crates/leafctl/src/main.rs`:
      - Add `leafctl input switch-layout <next|prev|<index>>` and `leafctl query inputs [--json]` subcommands.
    - `crates/leaf-config/src/schema.rs`, `crates/leaf-config/src/parser/blocks.rs`, `crates/leaf-config/src/parser/actions.rs`, `crates/leaf-config/src/validate.rs`:
      - Add `AccelProfile` (`Flat`, `Adaptive`), `ClickMethod` (`ButtonAreas`, `ClickFinger`), `TapButtonMap` (`Lrm`, `Lmr`), `ScrollMethod` (`TwoFinger`, `Edge`, `OnButtonDown`, `NoScroll`), `PointerConfig` (`accel_profile`, `accel_speed`, `natural_scroll`, `left_handed`, `middle_emulation`, `scroll_method`, `scroll_button`, `scroll_factor`), and `DeviceInputRule` (`match` by device name glob/regex and/or device type `touchpad` | `pointer` | `trackpoint` with optional overrides).
      - Expand `TouchpadConfig` with `accel_profile`, `click_method`, `tap_button_map`, `drag`, `drag_lock`, `disable_while_trackpointing`, `left_handed`, `scroll_method`, `scroll_button`, `scroll_factor`.
      - Add `pointer`, `trackpoint`, and `device` blocks under `input { ... }`, plus `switch-xkb-layout` KDL bind action.
      - Validate `accel_speed` in `-1.0..=1.0`, `scroll_factor > 0.0` (finite), valid enum tokens, and valid device-match regexes.
    - `crates/leaf/src/backend/udev/input.rs` & `crates/leaf/src/backend/udev/mod.rs`:
      - Upgrade `LibinputDeviceTracker` to classify devices (`touchpad` via `config_tap_finger_count() > 0`, `trackpoint` via `unsafe { device.udev_device() }` checking `ID_INPUT_POINTINGSTICK == "1"`, otherwise `pointer`), resolve effective per-device config (`device` rules overriding type-level `touchpad`/`trackpoint`/`pointer`), and apply all `libinput` properties (noting `config_tap_set_drag_lock_enabled` in `input 0.10.0` takes `libinput::DragLockState`) on `DeviceAdded` and live `leafctl reload`.
      - Track effective `scroll_factor` per device (or active pointer type) for axis scaling.
    - `crates/leaf/src/input/pointer/mod.rs`: Apply configured `scroll_factor` to continuous/discrete scroll deltas before forwarding to `wl_pointer`.
    - `crates/leaf/src/input/keybinds.rs`, `crates/leaf/src/input/mod.rs`, `crates/leaf/src/ipc/server.rs`:
      - Implement XKB layout cycling/selection via Smithay's `KeyboardHandle::with_xkb_state` (`cycle_next_layout` / `set_layout`) and wire `ShellAction::SwitchXkbLayout` + `Query::Inputs` for both keybindings and IPC.
    - Tests:
      - `crates/leaf-config/tests/config_parsing.rs`: Parsing, precedence, and validation tests for `pointer`, `trackpoint`, expanded `touchpad`, `device` matching rules, and `switch-xkb-layout`.
      - `crates/leaf/tests/headless_input.rs`: Headless `wayland-client` test configuring multi-layout XKB (`"us,de"`), invoking `SwitchXkbLayout` (via keybind and IPC), querying `Query::Inputs`, and verifying keysym translation changes live; plus `scroll_factor` scaling verification.
  - **Key Invariants / Acceptance Criteria**:
    - Per-device rules deterministically override type-level settings without leaking settings across unrelated devices.
    - Unsupported `libinput` capabilities on a given device are checked (`*_is_available()`) before calling setters and never crash or abort configuration of remaining properties.
    - Live `leafctl reload` re-applies updated `libinput` settings to all attached devices immediately.
    - Multi-layout XKB switching updates the live `wl_keyboard` modifier/group state and respects session lock (mutating IPC rejected when locked).
    - **Bare-Metal Hardware Smoke-Test Checklist** (included in handoff): verify `accel_profile "flat"` + `accel_speed` on desktop mouse, `click_method "clickfinger"` + `tap_button_map` + `drag`/`drag_lock` + `natural_scroll` + `scroll_factor` on laptop touchpad, per-device name override, and live `leafctl reload` re-application.
  - **Verification Tier**: `Tier 3: Bare-Metal TTY Hardware Gate` (Tier 1 & 2 tests green + independent `/review` + hardware checklist).
  - **Suggested Worktree Name**: `.worktrees/phase5-libinput-xkb-switching`

- [x] **Batch 4: `zwp_keyboard_shortcuts_inhibit_v1` & Foreign Toplevel Protocols (`zwlr_foreign_toplevel_management_v1` + `ext_foreign_toplevel_list_v1`)**
  - **Scope & Primary Files**:
    - `crates/leaf/src/handlers/desktop_protocols.rs` (or new `crates/leaf/src/handlers/shortcuts_inhibit.rs`):
      - Wire Smithay's `KeyboardShortcutsInhibitState` + `KeyboardShortcutsInhibitHandler` (uses `Dispatch2`/`GlobalDispatch2`, already dispatched by `smithay::delegate_dispatch2!(LeafState)` in `crates/leaf/src/handlers/mod.rs` — no separate `delegate_*` macro needed).
      - Automatically activate/deactivate the matching `KeyboardShortcutsInhibitor` whenever the Shell Focus Arbiter changes keyboard focus (`crates/leaf/src/state/focus.rs`) or a new inhibitor is created for the currently focused surface.
      - On session-lock transition (`crates/leaf/src/handlers/session_lock.rs`), call `inhibitor.inactivate()` on lock and re-activate on unlock if the inhibiting surface retains focus.
    - `crates/leaf/src/input/keybinds.rs`:
      - When keyboard focus is on a surface with an active `zwp_keyboard_shortcuts_inhibit_v1` inhibitor (and `!state.is_session_locked()`), bypass compositor keybinds and quasi-mode interception so all keys forward directly to the focused client (preserving DRM VT-switch `Ctrl+Alt+F1..F12` safety).
      - Ensure key-release events for already-suppressed keycodes still exit `quasi_active` and drain `suppressed_keycodes` so activating an inhibitor mid-chord never leaves stuck key state.
    - `crates/leaf/src/handlers/foreign_toplevel.rs` (new) & `crates/leaf/src/handlers/mod.rs`:
      - Wire Smithay's `ForeignToplevelListState` + `ForeignToplevelListHandler` (`ext_foreign_toplevel_list_v1`, already supported by `delegate_dispatch2!(LeafState)`).
      - Implement `zwlr_foreign_toplevel_management_v1` (`zwlr_foreign_toplevel_manager_v1` + `zwlr_foreign_toplevel_handle_v1` via `smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::server`, keeping `wayland-protocols-wlr` client-only in `[dev-dependencies]`), synchronizing:
        - Window creation/unmap (`toplevel` / `closed`), `title`, `app_id`, `output_enter`/`output_leave`, `state` (`Activated`, `Fullscreen`, `Maximized` mapped to monocle when appropriate), and `done`.
        - Client action requests: `activate` (focus window & bring workspace into view), `close` (send close), `set_fullscreen` / `unset_fullscreen`, and graceful no-op handling for `set_maximized`/`unset_maximized`/`set_minimized`/`unset_minimized`/`set_rectangle`.
        - Gate all mutating requests on `!state.is_session_locked()`.
    - `crates/leaf/src/state/mod.rs`, `crates/leaf/src/state/effects.rs`, `crates/leaf/src/handlers/xdg_shell.rs`, `crates/leaf/src/handlers/xwayland.rs`:
      - Hook foreign toplevel sync into window activation/unmap, title/app_id updates, focus changes, fullscreen/monocle toggles, and workspace/output changes.
    - `crates/leaf/tests/headless_wayland.rs` & `crates/leaf/tests/headless_input.rs`:
      - Headless `wayland-client` test for `zwp_keyboard_shortcuts_inhibit_v1`: focused inhibiting client receives compositor-bound keys (`Mod4+Return`, `Mod4+x`), non-inhibiting client or unfocused inhibitor does not suppress compositor binds, destroying inhibitor restores compositor binds, and session lock always overrides inhibition (inactivating on lock and re-activating on unlock).
      - Headless `wayland-client` test for `ext_foreign_toplevel_list_v1` and `zwlr_foreign_toplevel_management_v1`: verifies window announcements, title/app_id/activated/output updates, `activate`/`close`/`set_fullscreen` actions, and `closed` on unmap (for both newly mapped windows and late-binding clients).
  - **Key Invariants / Acceptance Criteria**:
    - Session-lock security invariant preserved: while locked (`SessionLockState != Unlocked`), shortcuts inhibition is inactivated/ignored and `zwlr_foreign_toplevel_management_v1` mutating requests are rejected/ignored.
    - Late-binding `ext_foreign_toplevel_list_v1` and `zwlr_foreign_toplevel_management_v1` clients receive the full current set of active managed windows without leaking pending (unmapped) toplevels.
    - Foreign toplevel handles are cleanly removed on window unmap without leaving dangling entries.
  - **Verification Tier**: `Tier 2: Headless/Nested Wayland` (`just presubmit` including new headless `wayland-client` integration tests).
  - **Suggested Worktree Name**: `.worktrees/phase5-shortcuts-inhibit-foreign-toplevel`

- [x] **Batch 5: `zwlr_gamma_control_manager_v1` (DRM CRTC Gamma LUT Control)**
  - **Scope & Primary Files**:
    - `crates/leaf/src/handlers/gamma_control.rs` (new) & `crates/leaf/src/handlers/mod.rs`:
      - Implement `zwlr_gamma_control_manager_v1` and `zwlr_gamma_control_v1` via `smithay::reexports::wayland_protocols_wlr::gamma_control::v1::server` (keeping `wayland-protocols-wlr` client-only in `[dev-dependencies]`).
      - Enforce single-controller exclusivity per output: if an output already has an active gamma controller (or `gamma_size == 0`), immediately send `failed` to the new control object.
      - Validate incoming `set_gamma` file descriptor safely without `mmap`/`SIGBUS`: use `FileExt::read_exact_at` at offset `0` (or `seek(Start(0))` + `read_exact`) paired with an exact-length check (`metadata().len() == expected_bytes` or a 1-byte EOF probe) requiring exact byte length `3 * gamma_size * size_of::<u16>()`, handling both non-rewound and oversized/truncated fds safely; send protocol error `InvalidGamma` on size mismatch, and store `GammaLut { red, green, blue }` on `LeafState` with a per-monitor dirty flag.
      - On `zwlr_gamma_control_v1` destroy or client disconnect, clear ownership and schedule restoration of the linear identity gamma ramp.
      - On output removal/disconnect, send `failed` to any active controller for that output.
    - `crates/leaf/src/state/mod.rs` & `crates/leaf/src/state/outputs.rs`:
      - Store `gamma_size: u32` per output and pending/active gamma LUT state in `LeafState`.
    - `crates/leaf/src/backend/udev/drm/mod.rs` & `crates/leaf/src/backend/udev/surface.rs`:
      - Query CRTC `gamma_length()` on output setup and publish `gamma_size` into `LeafState`.
      - Apply dirty/active gamma LUTs (or identity ramp on reset) via `drm::control::Device::set_gamma(crtc, &red, &green, &blue)`; if DRM returns an error, notify the active client with `failed`.
      - Re-apply active gamma LUTs after VT switch resume (`SessionEvent::ActivateSession`) and CRTC modesets so night-light tint survives VT switching.
    - `crates/leaf/src/backend/headless.rs` & `crates/leaf/tests/headless_wayland.rs`:
      - Expose a configurable non-zero `gamma_size` (e.g., 256) on headless outputs and add headless `wayland-client` tests covering: `gamma_size` event, valid `set_gamma` application (including non-rewound fd), second-client exclusivity (`failed`), truncated and oversized fd rejection (`InvalidGamma`), reset-to-identity on destroy, and `failed` on output hot-unplug.
  - **Key Invariants / Acceptance Criteria**:
    - Truncated, oversized, or non-rewound gamma fds never panic or `SIGBUS` the compositor.
    - At most one active `zwlr_gamma_control_v1` controller owns a given output at any time.
    - Destroying the controller or disconnecting the client always restores the linear identity gamma ramp.
    - **Bare-Metal Hardware Smoke-Test Checklist** (included in handoff): run `wlsunset` or `gammastep` on bare-metal DRM (NVIDIA desktop + laptop `eDP-1`), verify color temperature shift applies, survives VT switch (`Ctrl+Alt+F2` → back), and cleanly resets to neutral when `wlsunset`/`gammastep` exits.
  - **Verification Tier**: `Tier 3: Bare-Metal TTY Hardware Gate` (Tier 1 & 2 headless `wayland-client` tests green + independent `/review` + hardware checklist).
  - **Suggested Worktree Name**: `.worktrees/phase5-gamma-control`

- [x] **Batch 6: Drag-and-Drop (DnD) Drag-Icon Rendering & Wayland ↔ XWayland DnD Bridge**
  - **Scope & Primary Files**:
    - `crates/leaf/src/state/mod.rs`, `crates/leaf/src/handlers/seat.rs`, `crates/leaf/src/handlers/session_lock.rs`, `crates/leaf/src/handlers/desktop_protocols.rs`, `crates/leaf/src/handlers/xdg_shell.rs`, `crates/leaf/src/handlers/pointer_constraints.rs`, `crates/leaf/src/input/pointer/hit_test.rs`, `crates/leaf/src/input/pointer/mod.rs`:
      - Introduce `PointerFocusTarget` (`Wayland(WlSurface)` | `X11(Box<X11Surface>)` — boxed to match `KeyboardFocusTarget` and avoid `clippy::large_enum_variant`) and a `PointerDndOfferData<S>` wrapper enum implementing `smithay::input::dnd::OfferData`, implementing `PointerTarget<LeafState>`, `DndFocus<LeafState>`, `IsAlive`, and `WaylandFocus` (updating `SeatHandler::PointerFocus` and all pointer focus consumers in lockstep with zero compatibility shims).
      - Implement `WaylandDndGrabHandler::dnd_requested`: reject/cancel when `is_session_locked()`, otherwise start a Smithay pointer `DnDGrab`, store `dnd_icon: Option<WlSurface>` on `LeafState`, sync output scale/enter on the icon surface, and request cursor/output redraw.
      - Implement `DndGrabHandler::dropped` and `DndGrabHandler::cancelled`: clear `dnd_icon` and request redraw.
      - In `crates/leaf/src/handlers/session_lock.rs`: call `pointer.unset_grab(...)` on lock transition so any active DnD grab is cancelled and `DndGrabHandler::cancelled` clears `dnd_icon`.
      - Ensure `X11Surface` targets participate seamlessly in `DndFocus` so Smithay's `XWmDnd` bridges Wayland ↔ XWayland drag-and-drop in both directions.
    - `crates/leaf/src/render/mod.rs` & `crates/leaf/src/render/cursor.rs`:
      - Render active `dnd_icon` surface tree anchored at `state.pointer.location` (honoring `wl_surface` commit offset, fractional/integer output scale, and damage tracking) above windows/popups and below the cursor — strictly suppressed while `is_session_locked()`.
    - `crates/leaf/tests/headless_wayland.rs`, `crates/leaf/tests/offscreen_render.rs`, `crates/leaf/tests/xwayland.rs`:
      - Headless `wayland-client` DnD test: source client initiates `wl_data_device.start_drag` with a `wl_surface` drag icon, pointer moves over target client, target receives `enter`/`motion`/`drop` with negotiated MIME offer, and `dnd_icon` is cleared on drop (plus session-lock cancellation clearing `dnd_icon`).
      - Offscreen `GlesRenderer` pixel-assertion render test (`offscreen_render.rs`): verify drag-icon pixels appear at the pointer location during an active drag, move with the pointer, and disappear after drop/cancel.
      - XWayland DnD target/focus unit & integration test verifying `PointerFocusTarget::X11` routing.
  - **Key Invariants / Acceptance Criteria**:
    - Drag-icon surfaces never render while `SessionLockState != Unlocked`, and locking mid-drag cancels the grab via `pointer.unset_grab` and clears `dnd_icon`.
    - Pointer motion during a drag updates damage on the affected output(s) so drag icons never leave trails.
    - Wayland-to-Wayland and Wayland ↔ XWayland DnD both route through `PointerFocusTarget`'s `DndFocus` implementation cleanly.
  - **Verification Tier**: `Tier 2: Headless/Nested Wayland` (`just presubmit` including headless `wayland-client` DnD test + offscreen `GlesRenderer` pixel-assertion test).
  - **Suggested Worktree Name**: `.worktrees/phase5-dnd-polish`

- [ ] **Batch 7: GitHub Actions CI, Debian/Ubuntu `.deb` Packaging (`cargo-deb`) & Release Pipeline**
  - **Scope & Primary Files**:
    - `crates/leaf/Cargo.toml`:
      - Add required package metadata (`description`, `authors`/`repository`) and `[package.metadata.deb]` configuring the `leaf` Debian/Ubuntu package:
        - Metadata (`maintainer`, `copyright`, `section = "x11"`, `priority = "optional"`, `extended-description`).
        - Runtime dependencies (`depends = "$auto"`, plus explicit runtime deps as needed) and `recommends = "xwayland, xdg-desktop-portal-wlr, xdg-desktop-portal-gtk"`.
        - Assets using crate-relative paths for repo files (`../../contrib/...`) and workspace target paths (`target/release/...`, `target/completions/...`): `target/release/leaf` (`/usr/bin/leaf`), `target/release/leafctl` (`/usr/bin/leafctl`), `../../contrib/leaf.desktop` (`/usr/share/wayland-sessions/leaf.desktop`), `../../contrib/leaf-portals.conf` (`/usr/share/xdg-desktop-portal/leaf-portals.conf`), `../../contrib/systemd/leaf-session.target` (`/usr/lib/systemd/user/leaf-session.target`), `../../contrib/config.kdl` (`/etc/leaf/config.kdl`, marked as `conf-files`), and generated shell completions (`target/completions/leafctl.bash`, `target/completions/_leafctl`, `target/completions/leafctl.fish` into standard `/usr/share/{bash-completion/completions,zsh/vendor-completions,fish/vendor_completions.d}`).
    - `Justfile`:
      - Add `completions` recipe generating completions into `target/completions/` and `package-deb` recipe building release binaries + completions + `cargo deb -p leaf --no-build`.
    - `.github/workflows/ci.yml`:
      - Triggered on `push` to `main` and `pull_request` on `ubuntu-24.04`.
      - Installs required native libraries (`libwayland-dev`, `libxkbcommon-dev`, `libudev-dev`, `libinput-dev`, `libseat-dev`, `libgbm-dev`, `libdrm-dev`, `libegl-dev`, `libgles2-mesa-dev`, `libgl1-mesa-dri`, `pkg-config`, `xwayland`).
      - Runs `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` with `LIBGL_ALWAYS_SOFTWARE=1` so headless `wayland-client` integration tests and offscreen `llvmpipe` pixel-assertion render tests execute on every PR.
      - Builds the `.deb` via `cargo-deb` and verifies package metadata & contents with `dpkg-deb --info` and `dpkg-deb --contents`.
    - `.github/workflows/release.yml`:
      - Triggered on SemVer tags (`v*.*.*`).
      - Runs full CI checks, verifies tag matches workspace `Cargo.toml` version, builds release binaries + `.deb` + release tarball + `SHA256SUMS`, and publishes a GitHub Release with release notes extracted from `CHANGELOG.md`.
    - `CHANGELOG.md` & `docs/releasing.md`:
      - Initialize `CHANGELOG.md` (Keep a Changelog + SemVer) and document the repeatable tag-driven release workflow in `docs/releasing.md` (including optional static APT repository publishing notes).
  - **Key Invariants / Acceptance Criteria**:
    - `just presubmit` passes cleanly.
    - All workflow YAML files are valid and self-consistent with `Cargo.toml`, `Justfile`, and `contrib/` paths.
    - Every file referenced in `[package.metadata.deb]` `assets` resolves cleanly from `crates/leaf/Cargo.toml` (or is deterministically generated by `just completions` / `cargo build --release`), verified by `cargo deb` / `dpkg-deb --contents`.
  - **Verification Tier**: `Tier 1: Host` (`just presubmit` + local completion generation & YAML/packaging verification).
  - **Suggested Worktree Name**: `.worktrees/phase5-ci-packaging-release`

- [ ] **Batch 8: Public Documentation, Repo Hygiene & Phase 5 Completion**
  - **Scope & Primary Files**:
    - `README.md`:
      - Add a transparent **"Current Status (Supported vs. Missing)"** matrix covering backends, Wayland protocols, input/XKB, XWayland, packaging, and known Phase 6/7 gaps (IME, touchpad gestures, tablets, multi-GPU hybrid offload, HiDPI XWayland).
      - Update **Getting Started** with GitHub Release `.deb` install instructions, `just install`, built-in fallback config behavior, `include` directives, and `leafctl completions`.
    - `docs/getting-started.md` (new):
      - Practical quick-start & troubleshooting guide covering NVIDIA (`nvidia-drm.modeset=1`, explicit sync), `xdg-desktop-portal` (`leaf-portals.conf`), `hyprpolkitagent`/polkit, `systemd --user` `leaf-session.target`, night-light (`gammastep`/`wlsunset`), VM shortcut inhibition, and collecting `$XDG_RUNTIME_DIR/leaf.log` for bug reports.
    - `docs/config-and-ipc.md`, `docs/architecture.md`, `docs/README.md`:
      - Document `include` directives, expanded `input` schema (`pointer`, `trackpoint`, `touchpad`, `device`), `switch-xkb-layout`, `leafctl completions`, `leafctl input switch-layout`, and Phase 5 Wayland protocols (`zwp_keyboard_shortcuts_inhibit_v1`, `zwlr_gamma_control_manager_v1`, `zwlr_foreign_toplevel_management_v1`, `ext_foreign_toplevel_list_v1`, DnD drag icons & XWayland DnD).
    - `CONTRIBUTING.md`, `.github/ISSUE_TEMPLATE/bug_report.yml`, `.github/ISSUE_TEMPLATE/feature_request.yml`, `.github/ISSUE_TEMPLATE/config.yml`, `.github/PULL_REQUEST_TEMPLATE.md`:
      - Clear contributor workflow (`just presubmit`, crate boundaries, bug report fields for GPU/driver/log/config).
    - `docs/roadmap.md`:
      - Mark all Phase 5 checkboxes `[x]` and update the Phase 5 heading to `## Phase 5: Public Release Readiness (Public Beta Gate) — **Complete**`.
  - **Key Invariants / Acceptance Criteria**:
    - All internal documentation links resolve to existing files and match actual CLI subcommands, KDL keys, and installed paths.
    - `just presubmit` passes cleanly.
  - **Verification Tier**: `Tier 1: Host` (`just presubmit`).
  - **Suggested Worktree Name**: `.worktrees/phase5-public-docs`
