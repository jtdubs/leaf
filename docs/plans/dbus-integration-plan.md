# D-Bus Desktop Integration (`zbus`) — Work Plan

**Goal:** Add a feature-gated (`default = ["dbus"]`), non-blocking `zbus` D-Bus subsystem to `leaf` backed by a single `async-io` background worker thread bridged to `calloop`, providing `systemd1` transient `.scope` isolation, `locale1` XKB fallback, `ScreenSaver` idle inhibition, and `login1` lid/suspend reconciliation—while keeping the worker architecture cleanly extensible for future async D-Bus services (such as `org.freedesktop.a11y.KeyboardMonitor` / AT-SPI).

## Architectural Decisions (Locked)

1. **Feature Gate & Graceful Degradation:**
   - Add `default = ["dbus"]` in `crates/leaf/Cargo.toml` (opt-out via `--no-default-features` for minimal/non-D-Bus builds).
   - `leaf-core`, `leaf-ipc`, `leaf-config`, and `leafctl` MUST remain 100% D-Bus-free.
   - At runtime, if the session or system D-Bus is unreachable (e.g. headless tests, minimal TTY, containers), log once and degrade silently to a no-op—never fail startup or panic.
2. **Shared `async-io` Worker Architecture (No `tokio`):**
   - Use `zbus` with `default-features = false` and its native `async-io` executor (`async_io::block_on`) on a single dedicated background thread—avoiding `tokio` dependency bloat.
   - Hold one shared session-bus connection and one shared system-bus connection on the worker so future D-Bus services (e.g. accessibility/Orca `KeyboardMonitor`, portals) can register additional objects/proxies on the same connections without spawning new threads or rewriting the bridge.
   - Bridge compositor ↔ worker via a `DbusCommand` channel (compositor → worker) and `calloop::channel::Sender<DbusEvent>` (worker → compositor `calloop` loop). Shut down the worker cleanly when `LeafState` exits.
3. **Zero New Config Surface:**
   - All four integrations operate automatically when D-Bus/systemd is present and stay out of the way otherwise:
     - `systemd1` `.scope` isolation is automatic under `systemd --user` (no opt-out KDL knob).
     - `locale1` only fills in XKB fields left unset in `config.kdl` (explicit KDL always wins).
     - `ScreenSaver` feeds into existing `update_idle_inhibit_state()`.
     - `login1` reconciles lid state on startup and post-suspend via existing `switches.lid_close` / `switches.lid_open` bindings.

---

## Batches

- [ ] **Batch 1: Feature-Gated `zbus` Worker Bridge & `systemd1` Transient `.scope` Isolation**
  - **Scope & Primary Files:**
    - `Cargo.toml`, `crates/leaf/Cargo.toml`: add `zbus` (native `async-io`, no `tokio`) and minimal async glue (`async-io` / `futures-lite` if needed); add `[features] default = ["dbus"]` and `dbus = ["dep:zbus", ...]`.
    - `crates/leaf/src/dbus/mod.rs`: `DbusBridge` handle, `DbusCommand` / `DbusEvent` enums, `calloop::channel` registration, dedicated `async-io` background thread owning shared session + system `zbus::Connection`s, graceful no-bus degradation, clean shutdown on drop, and zero-overhead `#[cfg(not(feature = "dbus"))]` stub.
    - `crates/leaf/src/dbus/systemd.rs`: `org.freedesktop.systemd1.Manager.StartTransientUnit` client moving spawned app PIDs into `app-leaf-<sanitized>-<pid>.scope` under `app.slice` with `CollectMode = "inactive-or-failed"`.
    - `crates/leaf/src/state/mod.rs`, `crates/leaf/src/backend/mod.rs`, `crates/leaf/src/input/mod.rs`: initialize `DbusBridge` on the `calloop` event loop and fire-and-forget `StartTransientScope { pid, app_name }` from `spawn_command_in_dir()` after `cmd.spawn()` succeeds.
  - **Key Invariants / Acceptance Criteria:**
    - `leaf-core`, `leaf-ipc`, `leaf-config`, and `leafctl` gain zero D-Bus dependencies.
    - `cargo check -p leaf --no-default-features` compiles cleanly with no warnings.
    - `spawn_command_in_dir()` never blocks on D-Bus I/O and succeeds identically when D-Bus/systemd is absent.
    - Unit tests cover systemd unit-name escaping/sanitization (paths, spaces, special chars, length limits), no-bus graceful degradation, and worker shutdown.
    - `just presubmit` passes.
  - **Verification Tier:** Tier 2 (Headless & Nested Wayland)
  - **Suggested Worktree Name:** `.worktrees/dbus-bridge-systemd`

- [ ] **Batch 2: `org.freedesktop.locale1` XKB Fallback & `org.freedesktop.ScreenSaver` Idle Inhibition**
  - **Scope & Primary Files:**
    - `crates/leaf/src/dbus/locale.rs`: one-shot startup read of `X11Layout`, `X11Model`, `X11Variant`, `X11Options` from `org.freedesktop.locale1` on the system bus, emitting `DbusEvent::Locale1Xkb(LocaleXkbDefaults)`.
    - `crates/leaf/src/input/keybinds.rs`, `crates/leaf/src/state/mod.rs`, `crates/leaf/src/config_reload.rs`: store `locale1_xkb: Option<LocaleXkbDefaults>` on `LeafState`; merge unset `KeyboardConfig` fields against `locale1_xkb` both on initial arrival and on `leafctl reload` (explicit KDL config always takes precedence).
    - `crates/leaf/src/dbus/screensaver.rs`: export `org.freedesktop.ScreenSaver` on the shared session-bus connection (`/org/freedesktop/ScreenSaver` and `/ScreenSaver`), implementing `Inhibit(app, reason) -> u32` and `UnInhibit(cookie)`, tracking active cookies per D-Bus unique sender name, and auto-releasing cookies on `org.freedesktop.DBus.NameOwnerChanged` (client crash/disconnect).
    - `crates/leaf/src/state/focus.rs`: store `dbus_screensaver_inhibited: bool` on `LeafState` and fold `self.dbus_screensaver_inhibited && !locked` into `update_idle_inhibit_state()`.
  - **Key Invariants / Acceptance Criteria:**
    - Explicit KDL `input.keyboard` fields always override `locale1` defaults, including across `leafctl reload`.
    - Crashed/disconnected `ScreenSaver` clients cannot leak idle inhibition; `UnInhibit` with an unknown cookie is handled cleanly without erroring or underflowing.
    - Session lock (`is_session_locked()`) prevents D-Bus `ScreenSaver` inhibitors from blocking screen blanking while locked.
    - Unit tests cover `LocaleXkbDefaults` merge/precedence + reload behavior, `ScreenSaver` cookie lifecycle & disconnect cleanup, and `update_idle_inhibit_state()` transitions.
    - `just presubmit` passes (plus `cargo check -p leaf --no-default-features`).
  - **Verification Tier:** Tier 2 (Headless & Nested Wayland)
  - **Suggested Worktree Name:** `.worktrees/dbus-locale-screensaver`

- [ ] **Batch 3: `org.freedesktop.login1` Lid/Suspend Reconciliation & Docs Closeout**
  - **Scope & Primary Files:**
    - `crates/leaf/src/dbus/login1.rs`: query `org.freedesktop.login1.Manager` `LidClosed` property on startup and subscribe to `PrepareForSleep(bool)` on the system bus; on `PrepareForSleep(false)` (resume), re-query `LidClosed` and emit `DbusEvent::Login1LidState { closed, reason }`.
    - `crates/leaf/src/input/mod.rs`, `crates/leaf/src/state/mod.rs`: track `last_known_lid_closed: Option<bool>` on `LeafState` updated by `libinput` `handle_switch_toggle(Switch::Lid, ...)`; reconcile `Startup` (dispatch `lid_close` only if `closed == true && last_known_lid_closed != Some(true)`) and `Resume` (dispatch only when `last_known_lid_closed != Some(closed)`).
    - Closeout docs: `docs/architecture.md`, `docs/roadmap.md` (remove completed D-Bus item from `## Backlog`), `docs/testing/README.md`, and remove this plan + its row in `docs/plans/README.md` upon landing.
  - **Key Invariants / Acceptance Criteria:**
    - `libinput` remains the primary live lid-switch source while awake; `login1` never causes duplicate `lid_close`/`lid_open` dispatches when state already matches `last_known_lid_closed`.
    - Desktops / open-lid boots (`LidClosed == false` on `Startup`) never spuriously dispatch `lid_open`.
    - Unit tests cover the full startup/live-toggle/resume reconciliation truth table.
    - `just presubmit` and `cargo check -p leaf --no-default-features` pass.
    - Handoff includes a Tier 3 bare-metal smoke checklist (docked laptop boot with lid shut, suspend/resume lid-state change, `systemd-cgls` verifying `app-leaf-*.scope`, Steam/Electron `ScreenSaver` inhibit).
  - **Verification Tier:** Tier 3 (Bare-Metal TTY / Hardware Gate)
  - **Suggested Worktree Name:** `.worktrees/dbus-login1-closeout`
