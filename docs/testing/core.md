# Core Compositor Test Plan (Hardware-Agnostic)

Hardware-independent validation suites for `leaf` covering session lifecycle, tiling & window management, keyboard/mouse interaction, desktop shell protocols, XWayland, and configuration/IPC.

Run this plan together with a hardware profile in [profiles/](README.md#layout) (for example, [profiles/desktop-nvidia-single.md](profiles/desktop-nvidia-single.md)).

---

## Suite A — Automated Baseline & Session Lifecycle (`BASE`)

- **`BASE-01` — Automated Tier 1 & Tier 2 Presubmit**
  - **Steps**: Run `just presubmit` in a clean worktree (verifying `leaf-core` proptests, `leaf-config`, `leaf-ipc`, headless Wayland integration tests, and offscreen `GlesRenderer` pixel-assertion tests).
  - **Pass Criteria**: Zero warnings/errors from `cargo fmt --check`, `clippy`, and `cargo test`.
- **`BASE-02` — Display Manager Login, Environment, Process Limits & Systemd Target Activation**
  - **Steps**: Log in to `leaf` via the display manager (e.g., GDM) or TTY. Check `env`, `systemctl --user status leaf-session.target`, `leafctl query monitors`, `cat /proc/$(pidof leaf)/limits | grep 'Max open files'` vs a spawned terminal's `ulimit -n`, and (if `wayland-info` is installed) `wayland-info | grep ^interface:`.
  - **Pass Criteria**: `XDG_CURRENT_DESKTOP=leaf`, `XDG_SESSION_TYPE=wayland`, `XDG_SESSION_ID` (when set by logind/DM), `WAYLAND_DISPLAY`, and `DISPLAY=:0` are exported to systemd/D-Bus; `leaf` runs with raised soft `RLIMIT_NOFILE` equal to its hard limit while spawned child terminals inherit the original soft limit; active outputs report expected geometry; desktop daemons (`waybar`, `mako`, `xdg-desktop-portal`) are running; `$XDG_RUNTIME_DIR/leaf.log` has no error-level entries.
- **`BASE-03` — VT Switching & Session Pause/Resume**
  - **Steps**: Press `Ctrl+Alt+F3` to switch to TTY3 (optionally while holding a mouse button, mid-drag, or after switching from an HDR session such as Gamescope/KDE), wait 3 seconds, then switch back to the active `leaf` VT.
  - **Pass Criteria**: Clean DRM drop on leave and immediate atomic modeset restore on return (`reset_buffer_ages` prevents dropped/stale frames after transient `EBUSY`); `HDR_OUTPUT_METADATA` and `Colorspace` reset cleanly to SDR default (no washed-out colors); keyboard and mouse resume without stuck keys, stuck buttons, or accidental DnD drops; active gamma LUT (if any) re-applies; no black screen, freeze, or `ContextLost` backoff CPU spin in `$XDG_RUNTIME_DIR/leaf.log`.
- **`BASE-04` — Graceful Session Exit**
  - **Steps**: Run `leafctl exit` (execute last in the test session), then check `systemctl --user show-environment` from a TTY or subsequent login.
  - **Pass Criteria**: `leaf-session.target` and `graphical-session.target` stop cleanly, `WAYLAND_DISPLAY`/`DISPLAY`/`XDG_CURRENT_DESKTOP`/`XDG_SESSION_TYPE`/`XDG_SESSION_ID`/`LEAF_SOCKET` are unset from `systemd --user`, `Xwayland` terminates, and the display manager or TTY prompt returns cleanly without zombie processes.

---

## Suite C — Core Window Management, Tiling Tree & Workspaces (`TILE`)

- **`TILE-01` — Canonical Alternating N-ary Tree (`longest-side` & `spiral`)**
  - **Steps**: On an empty workspace, spawn 5 terminal windows (`foot`/`alacritty`) sequentially under `longest-side`, inspect `leafctl query tree`. Repeat with `general { automatic-scheme "spiral" }` via `leafctl reload`.
  - **Pass Criteria**: Splits alternate axes canonically; tree contains no single-child internal splits; all 5 windows partition the exclusive workarea cleanly without overlap.
- **`TILE-02` — Receptacles**
  - **Steps**: Open a receptacle (`open-receptacle south` or `leafctl node insert-receptacle`), spawn a window into it, then insert another receptacle and run `leafctl node kill-receptacles`.
  - **Pass Criteria**: Receptacles hold layout space, absorb newly spawned windows, and are cleaned up by `kill-receptacles`.
- **`TILE-03` — Structural Operations & Persistent Mark**
  - **Steps**: With 4 tiled windows: test `swap` (`west|east|north|south|biggest|last`), `move` (cardinal), `rotate 90`/`180`/`270`, `flip horizontal`/`vertical`, `balance`, `equalize`. Mark a window (`leafctl node mark`), focus another window and `swap --mark`, then focus a receptacle and `move --mark`.
  - **Pass Criteria**: Mark border highlight renders on the marked node; swap and move-into-receptacle collapse the old slot cleanly; all operations preserve tree invariants.
- **`TILE-04` — Contiguous `TiledSlice` & Sticky-Depth Navigation**
  - **Steps**: Enter Visual mode (`VisualStart`), extend selection (`VisualMove` / `select-extend`) across multiple siblings, verify the translucent slice overlay, then `swap`/`move`/`resize` the slice. Test `focus parent` → cardinal move at parent depth (sticky depth) → `focus child` / `collapse`.
  - **Pass Criteria**: Slice selection stays contiguous; structural operations apply to the entire selected subtree/slice; sticky depth is preserved across sibling moves.
- **`TILE-05` — Monocle Mode**
  - **Steps**: On a workspace with 3 tiled windows, toggle Monocle (`leafctl workspace layout toggle`), cycle focus (`next`/`prev`), spawn a 4th window, then toggle back to `tiled`.
  - **Pass Criteria**: Focused window fills the full workarea (`smart-gaps`/`smart-borders` respected); cycling switches visible window immediately; returning to `tiled` restores prior tree geometry.
- **`TILE-06` — Floating Layer, Stacking & Bounds**
  - **Steps**: Float two windows (`toggle-floating`), verify `min_size`/`max_size` clamping during resize, overlap them, and click/focus each to verify stacking raise. Test `toggle-layer` focus switching between tiled and floating layers.
  - **Pass Criteria**: Floating windows render above the tiled layer, obey client size hints, and reorder cleanly on focus/click.
- **`TILE-07` — Fullscreen & Transient Dialog Sublayer**
  - **Steps**: Fullscreen `firefox` (`toggle-fullscreen`), then open a modal/transient dialog (e.g., `Ctrl+O` Open File or `Ctrl+P` Print). Verify dialog visibility and input focus. Exit fullscreen.
  - **Pass Criteria**: Fullscreen covers the status bar (full output geometry); transient dialog renders *above* the fullscreen window and receives input; exiting fullscreen restores the bar and tiled geometry.
- **`TILE-08` — The Ring (Global Circular Overlay)**
  - **Steps**: Add a terminal window to the Ring (`leafctl ring toggle-window`), switch to another workspace, run `leafctl ring toggle`, verify it stays visible across another workspace switch, add a second window, and rotate with `leafctl ring next` / `leafctl ring prev`.
  - **Pass Criteria**: Ring windows persist across workspace switches, are queryable via `leafctl query windows --ring`, rotate bidirectionally, and toggle cleanly as a floating overlay.
- **`TILE-09` — Workspaces & Focus History**
  - **Steps**: Switch across workspaces `1`, `2`, `3` (`focus`, `next`, `prev`), send a window to workspace `2` (`workspace send-window`), test `node focus-mru` between recent windows, and trigger an urgent window on workspace `3` then run `node focus-urgent`.
  - **Pass Criteria**: Active workspace swaps cleanly; status bar updates immediately; `focus-mru` and `focus-urgent` jump accurately (including cross-workspace jump for urgent windows).
- **`TILE-10` — Window Rules (Static & One-Shot) & Layout Save/Restore**
  - **Steps**:
    1. Add a one-shot rule: `leafctl rule add --app-id foot --floating --size 800x500`, spawn `foot`, verify it opens floating at `800x500`, spawn a second `foot` and verify it tiles normally.
    2. Test a static `window-rule` in `config.kdl` (e.g., `border "none"`, `workspace "3"`, `inhibit-idle "visible"`).
    3. Build a 3-window layout on workspace `4`, run `leafctl layout save --workspace 4 --with-apps > /tmp/ws4.json`, close the windows, and run `leafctl layout restore --workspace 4 --file /tmp/ws4.json --spawn`.
  - **Pass Criteria**: One-shot rule consumes once; static rules apply deterministically; layout restore recreates receptacles/splits and repopulates spawned apps.
- **`TILE-11` — The HUD (Monitor-Anchored Floating Overlay)**
  - **Steps**:
    1. Pin two windows into the HUD (`Mod4+p` or `leafctl hud toggle-window`), drag/resize them to distinct corners, and verify distinct `hud-border` / `hud-focused-border` colors in both Passthrough and Layout mode.
    2. Switch workspaces (`1` → `2` → `1`), toggle HUD visibility (`Mod4+\` or `leafctl hud toggle`) confirming showing the HUD does not steal keyboard focus, and inspect `leafctl query hud` and `leafctl query windows --hud`.
    3. Fullscreen a workspace window (`F11`) on the HUD's monitor and verify the HUD is cleanly occluded underneath fullscreen; summon The Ring (`Mod4+-`) and verify The Ring renders above the HUD.
    4. *(Multi-monitor)* `Mod4 + left-drag` a HUD window onto another monitor to re-anchor `hud_output`; unpin a HUD window (`Mod4+p`) and verify it drops into the active workspace's floating layer at its exact rect.
  - **Pass Criteria**: HUD windows persist across workspace switches, anchor to their physical monitor, render above workspace floating and below Top layer-shell / fullscreen / The Ring, never steal focus on `hud-toggle`, and unpin cleanly.

---

## Suite D — Interaction Model, Keyboard & Mouse (`INPUT`)

- **`INPUT-01` — Quasi-Mode, Latched Modes & Zero Key-Leak**
  - **Steps**: In a terminal, hold `Mod4` (quasi-mode) and press layout keys (`h/j/k/l`, etc.), then release `Mod4`. Latch `layout` mode, transition to `visual` and `resize` modes, press `Escape` (`StepBackMode`) step-by-step back to `default`. Test a `one-shot=#true` custom mode.
  - **Pass Criteria**: Zero stray characters or key-release events leak to the focused client; border color reflects active mode (`mode-layout`, `mode-visual`, `mode-resize`); status bar mode indicator updates live; `StepBackMode` unwinds cleanly.
- **`INPUT-02` — Key Repeat, Media Keys, Keyboard LEDs & Multi-Layout / Non-Latin XKB Switching**
  - **Steps**: Hold a `repeat=#true` resize keybind to confirm smooth repeat. Toggle `Caps Lock`, `Num Lock`, and `Scroll Lock` (and optionally hotplug a USB keyboard with Caps Lock active). Press keyboard media keys (volume/mute/play-pause) if bound. Configure 2 XKB layouts including a non-Latin layout (e.g., `us,ru`) in `config.kdl`, reload, run `leafctl input switch-layout next`, and press `Mod4+h/j/k/l` and `Mod4+q`.
  - **Pass Criteria**: `repeat=#true` fires continuously until release; physical keyboard LEDs stay in sync with XKB state (including on USB attach); media keys trigger bound actions; XKB layout switches live without restarting apps and Latin compositor keybindings continue working while a non-Latin layout is active.
- **`INPUT-03` — Pointer `libinput` Live Tuning, `SendEventsMode` & Hi-Res Scroll Detents**
  - **Steps**:
    1. In `config.kdl`, adjust `input { pointer { accel-profile "flat"; accel-speed 0.2; natural-scroll #true; scroll-factor 1.5; } }` → `leafctl reload`. Verify natural-scroll direction reporting in a GTK4/browser client (`wl_pointer::axis_relative_direction`).
    2. Hold `Mod4` (or latch `layout` mode) and slowly scroll a hi-res wheel (e.g. Logitech MX Master / G502) to step `FocusParent`/`FocusChild`, reversing direction and releasing `Mod4` mid-detent.
    3. Test `off #true` (and `disabled-on-external-mouse #true` on a laptop touchpad) and a 6-float `calibration-matrix` via `leafctl reload`, then revert and reload.
  - **Pass Criteria**: `libinput` properties, `SendEventsMode`, and `calibration-matrix` apply live on `leafctl reload` without replugging; modal scroll steps once per physical `v120` detent and resets on direction reversal or `Mod4` release; `leafctl query inputs` lists attached keyboard and pointer devices accurately.
- **`INPUT-04` — Unified Mouse Gestures (Tiled, Floating, Divider, Marquee)**
  - **Steps**:
    1. `Mod4 + left-drag` on a floating window (move); `Mod4 + right-drag` (resize).
    2. `Mod4 + left-drag` on a tiled window over another tiled window: hover center 40% (Swap preview) and edges (Split preview), release to drop.
    3. `Mod4 + right-drag` on a tiled window (two-axis ancestor resize).
    4. Direct left-drag on the gap/divider between two tiled windows (verify resize cursor shape on hover).
    5. In latched/quasi layout mode, `Shift + left-drag` across 2+ tiled windows (marquee select).
  - **Pass Criteria**: Drop-zone and marquee overlays render accurately; interactive resize coalesces configures smoothly without lag; divider hover updates cursor shape.
- **`INPUT-05` — Focus-Follows-Mouse, Cursor Auto-Hide & High-Polling-Rate Stability**
  - **Steps**: Enable `focus-follows-mouse` and `cursor { hide-when-typing #true; hide-after-inactive-ms 3000 }`. Move mouse between tiled windows, type in a terminal (cursor hides), move mouse (cursor reappears), then sweep a high-polling-rate mouse (1000+ Hz) rapidly over a busy Wayland client for >3 s, stop moving and wait 3 s idle (cursor hides), and move again.
  - **Pass Criteria**: Focus tracks pointer entry cleanly; continuous high-rate pointer motion keeps the cursor visible past 3 s with low/steady compositor CPU and zero client socket-buffer disconnects (`libwayland-server` 1 MiB buffer); stopping motion auto-hides the cursor deterministically after 3 s with immediate reappear on motion.
- **`INPUT-06` — Cursor Shape Protocol (`wp_cursor_shape_manager_v1`)**
  - **Steps**: Hover over text, links, resize edges, and draggable areas in `firefox`, `foot`, and `leaf` split dividers.
  - **Pass Criteria**: Cursor theme/size matches `XCURSOR_THEME`/`XCURSOR_SIZE` and switches shapes cleanly via `wp_cursor_shape_manager_v1`.
- **`INPUT-07` — Gaming Pointer Protocols (Lock, Confine, Relative, Warp)**
  - **Steps**: Open a WebGL FPS / pointer-lock demo (e.g., `https://mdn.github.io/dom-examples/pointer-lock/`) in `firefox` or `google-chrome` (or a native Wayland game) requesting `zwp_pointer_constraints_v1` + `zwp_relative_pointer_manager_v1` (and `wp_pointer_warp_v1` if applicable). Rotate 360° continuously, then press `Escape` to release lock.
  - **Pass Criteria**: Pointer locks/confines cleanly inside the surface, relative deltas are smooth and unbounded (never hitting output edges), and unlocking restores normal cursor control.
- **`INPUT-08` — Keyboard Shortcuts Inhibit (`zwp_keyboard_shortcuts_inhibit_manager_v1`)**
  - **Steps**: Focus a client requesting shortcut inhibition (e.g., a Wayland VM/remote desktop viewer like `virt-viewer`/`remmina`, or a fullscreen page in `google-chrome`/`chromium` calling `navigator.keyboard.lock()`). Press `Mod4` bindings, an `allow-when-inhibited=#true` bind, and `Ctrl+Alt+F3`.
  - **Pass Criteria**: Normal compositor keybinds and quasi-mode pass through to the inhibiting client; `allow-when-inhibited=#true` binds, session-lock, and VT switching still work.
- **`INPUT-09` — Input Method / IME (`zwp_text_input_manager_v3`, `zwp_input_method_manager_v2`)** *(Requires `fcitx5` or `ibus`)*
  - **Steps**: Start `fcitx5`, focus `foot` or `firefox`, toggle IME, type preedit text with candidate popup near the right/bottom edge of the output. Test a compositor keybind while IME is active.
  - **Pass Criteria**: Preedit & commit work; candidate popup clamps inside output bounds; compositor keybinds and VT switching take priority over `InputMethodKeyboardGrab`.
- **`INPUT-10` — Virtual Keyboard & Pointer (`zwp_virtual_keyboard_manager_v1`, `zwlr_virtual_pointer_manager_v1`)** *(Requires `wtype`)*
  - **Steps**: Focus a terminal and run `sleep 1 && wtype "hello leaf"`. Verify virtual input is blocked while `swaylock` is active.
  - **Pass Criteria**: Text injects cleanly into the focused client; virtual input cannot bypass session lock.

---

## Suite E — Desktop Shell, Security, Capture & Selection (`SHELL`)

- **`SHELL-01` — `xdg-shell` Lifecycle, Decorations (XDG & KDE), Popups, Dialogs & Foreign**
  - **Steps**: Launch CSD (`firefox`, `google-chrome`), SSD (`foot`, `alacritty`), and legacy KDE-decoration / SDL2 clients if available. Open nested/reactive context menus near output edges and resize the parent window. Open a fixed-size GTK dialog (e.g., GTK About) and a modal file picker (`xdg_wm_dialog_v1` / `xdg_foreign_v2` via `xdg-desktop-portal-gtk`). Move a window to an unviewed workspace to exercise v6 `State::Suspended`.
  - **Pass Criteria**: SSD and `org_kde_kwin_server_decoration_manager` apps have crisp borders with no double titlebars; explicit `ClientSide` requests (e.g., SDL2) map cleanly without hanging hidden; CSD `window_geometry` offsets align cleanly with borders; popups constrain inside the output, re-constrain when reactive on parent resize, and dismiss on outside click; fixed-size GTK dialogs open floating and portal file dialogs parent properly over their caller.
- **`SHELL-02` — Toplevel Drag / Tab Tear-Off (`xdg_toplevel_drag_manager_v1`) & DnD Drop Focus**
  - **Steps**: Open `firefox` or `google-chrome` with 3 tabs; drag a tab out of the tab bar into empty space (or onto another monitor in multi-monitor setups), then drag it back into the tab bar. Also drag content from a floating GTK window onto another unfocused window.
  - **Pass Criteria**: Detached tab smoothly spawns/moves as a dragged toplevel (on the target monitor if dropped on another output) without pointer hit-testing snagging on the dragged window itself; validated drops focus the target window; GTK DnD never spuriously hijacks into a floating window move grab; re-attaching succeeds cleanly.
- **`SHELL-03` — Layer Shell (`zwlr_layer_shell_v1`)**
  - **Steps**: Verify all layers simultaneously: `swaybg` (`Background`), `waybar` (`Top`, exclusive zone), `mako` (`Overlay` via `notify-send "Test" "Hello"`), an `OnDemand` launcher/popover if available, and `fuzzel` (`Overlay`, `KeyboardInteractivity::Exclusive`). Dismiss `fuzzel` with `Escape` and verify focus returns to the prior window.
  - **Pass Criteria**: Z-ordering is `Background < Bottom < Tiled/Floating < HUD < Top < Fullscreen < Ring < Overlay`; `waybar` reserves its exclusive workarea; newly mapped `OnDemand` surfaces receive initial keyboard focus without re-stealing focus on subsequent commits; `fuzzel` (`Exclusive`) takes precedence over `OnDemand` and restores focus cleanly on close.
- **`SHELL-04` — Session Lock (`ext_session_lock_manager_v1`), DPMS Wake & Crash Safety**
  - **Steps**:
    1. Take a pre-lock screenshot (`grim /tmp/prelock.png`), then run `swaylock`. Verify desktop is hidden, normal keybinds are blocked, and an `allow-when-locked=#true` bind (e.g., volume) still works.
    2. While locked (via a delayed script or another VT), run a mutating IPC command (`leafctl spawn foot`), a read-only query (`leafctl query focused`), and `grim /tmp/locked.png`.
    3. Trigger DPMS off (`wlopm --off ...` or `swayidle` timeout) while locked, then unlock (via password or PAM/fingerprint).
    4. **Crash-safety test**: Run `swaylock & sleep 2 && kill -9 $!` (keep a TTY or delayed unlock ready to re-lock/unlock).
  - **Pass Criteria**: Mutating IPC is rejected while locked; read-only queries succeed; `grim` capture is suppressed/blanked while locked (never leaking a cached pre-lock frame); unlocking wakes DPMS-off displays immediately and resets the idle notifier so `swayidle` does not immediately re-lock; `SIGKILL` on `swaylock` leaves an opaque black lock screen (never exposing desktop windows) until a new lock client unlocks.
- **`SHELL-05` — Workspace & Foreign Toplevel Protocols**
  - **Steps**: Verify `waybar` (or an `ext_workspace_manager_v1` / `zwlr_foreign_toplevel_manager_v1` taskbar module) reflects workspace switches, window titles, and active/urgent states, and can activate/close a window.
  - **Pass Criteria**: State stays synchronized with `leafctl query workspaces` and `leafctl query windows`; mutating toplevel actions are rejected while locked.
- **`SHELL-06` — Activation (`xdg_activation_v1`) & Idle (`ext_idle_notifier_v1`, `zwp_idle_inhibit_manager_v1`)**
  - **Steps**:
    1. From workspace 1, launch a slow-starting app (e.g., `firefox`) and immediately switch to workspace 2 before its window maps.
    2. Start `swayidle -w timeout 5 'notify-send Idle' resume 'notify-send Active'`. Verify idle triggers after 5s with no input, then play a video in `mpv` (or fullscreen video in `firefox`) and verify idle is inhibited while visible.
  - **Pass Criteria**: `firefox` opens on originating workspace 1 (without hijacking workspace 2) or sets urgency if unverified; `swayidle` fires after 5s and is cleanly inhibited by `mpv`/`firefox`.
- **`SHELL-07` — Clipboard, Primary Selection & Drag-and-Drop**
  - **Steps**: Copy text with `wl-copy "test-clip"` → paste into `foot` and `firefox` → read via `wl-paste`. Highlight text in `foot` → middle-click paste in `alacritty` (`zwp_primary_selection_device_manager_v1`). Drag a URL/image/file between `firefox` and `foot`/`google-chrome`.
  - **Pass Criteria**: Clipboard and primary selection transfer accurately across native Wayland apps and `wl-copy`/`wl-paste` (`zwlr_data_control` / `ext_data_control`); drag icon renders smoothly under the pointer during DnD.
- **`SHELL-08` — Screen Capture (`zwlr_screencopy`, `ext_image_copy_capture`, `zwlr_export_dmabuf`)**
  - **Steps**:
    1. Full output capture: `grim /tmp/full.png`
    2. Interactive region capture: `grim -g "$(slurp)" /tmp/region.png`
    3. Cursor-included capture: `grim -c /tmp/cursor.png`
    4. Inspect images for color channel swaps, scaling distortion, or missing layers.
    5. *(If `xdg-desktop-portal-wlr` / PipeWire screencast is available)* Test screen sharing in `firefox` (WebRTC screen-share test) to exercise `ext_image_copy_capture_manager_v1` / DMABUF capture.
  - **Pass Criteria**: Screenshots match live display pixel-for-pixel (no R/B swap, no black borders, cursor accurately placed); screen-share stream runs smoothly with zero compositor stalls.
- **`SHELL-09` — Security Context Sandboxing (`wp_security_context_manager_v1`)**
  - **Steps**: Launch a sandboxed Flatpak app (if installed) or connect a test client through a `wp_security_context_manager_v1` socket and list advertised globals.
  - **Pass Criteria**: Sandboxed client connects and renders normally, but all 19 privileged globals (`zwlr_layer_shell_v1`, `ext_session_lock_manager_v1`, `zwlr_screencopy_manager_v1`, `ext_image_copy_capture_manager_v1`, `zwlr_data_control_manager_v1`, `zwlr_output_manager_v1`, `zwlr_gamma_control_manager_v1`, `zwp_virtual_keyboard_manager_v1`, etc.) are filtered out of its registry.

---

## Suite F — XWayland (`XWL`)

- **`XWL-01` — Rootless XWayland Lifecycle & Metadata**
  - **Steps**: Run `xdpyinfo | head -n 20` and `xrandr --query`. Launch an X11 client (e.g., `GDK_BACKEND=x11 firefox`, `xeyes`, or `glxgears`). Inspect `leafctl query windows --json` and `xprop`.
  - **Pass Criteria**: `DISPLAY=:0` is active; `xrandr` reports active output geometry; `leafctl query windows --json` shows `is_xwayland: true` with accurate `class`, `instance`, and `title`.
- **`XWL-02` — XWayland HiDPI Scaling & XSettings**
  - **Steps**: Set an output to `scale 1.5` and test `xwayland { scale "auto" }`, `"integer"`, and `"none"` via `leafctl reload`. Check `xrdb -query | grep Xft.dpi` and inspect an X11 app for crispness and pointer alignment. Restore native scale.
  - **Pass Criteria**: `Xft.dpi` and XSettings update per `xwayland.scale` policy; X11 window coordinates and mouse hits align accurately.
- **`XWL-03` — EWMH/ICCCM & Override-Redirect Popups**
  - **Steps**: In an X11 app, open dropdown menus and tooltips (override-redirect popups), trigger a dialog (`WM_TRANSIENT_FOR`), and verify floating `WM_NORMAL_HINTS` min/max clamping.
  - **Pass Criteria**: Override-redirect menus render at exact positions and clean up damage immediately on close (no ghost artifacts); dialogs stack above parent.
- **`XWL-04` — Bidirectional Wayland ↔ X11 Selection & DnD**
  - **Steps**: Copy text in a Wayland app (`foot`) → paste into an X11 app. Copy text in the X11 app → `wl-paste` and paste into `firefox`. Test primary selection (middle-click) both ways.
  - **Pass Criteria**: Bidirectional clipboard and primary selection work in both directions and are blocked while session-locked.
- **`XWL-05` — XWayland Crash Respawn**
  - **Steps**: Find `Xwayland` PID (`pgrep Xwayland`), run `kill -9 <PID>`, wait 2 seconds, then run `xdpyinfo | head -n 5` and launch an X11 app.
  - **Pass Criteria**: `leaf` stays alive and unaffected; `Xwayland` automatically respawns on `:0` and accepts new X11 clients.

---

## Suite G — Configuration, Atomic Reload & `leafctl` IPC (`CFG`)

- **`CFG-01` — Offline Validation & Atomic Reload (Valid + Invalid)**
  - **Steps**:
    1. Run `leafctl validate --config ~/.config/leaf/config.kdl`.
    2. Introduce a deliberate syntax/schema error into `~/.config/leaf/config.kdl`, run `leafctl reload`. Verify error diagnostics (`miette`) and confirm live session/keybinds/theme are **completely untouched**.
    3. Fix the config (e.g., change `border-width` or `inner-gap`), run `leafctl reload`. Verify live update.
    4. Restore `/tmp/leaf-config.backup.kdl` and `leafctl reload`.
  - **Pass Criteria**: Invalid reload is a strict no-op on live state with clear error output; valid reload updates geometry, theme, keybinds, rules, and `libinput` atomically.
- **`CFG-02` — `include` & `spawn-on-reload`**
  - **Steps**: Split a theme or keybind snippet into an `include`d `.kdl` file, add a benign `spawn-on-reload "notify-send" "Reloaded"`, and run `leafctl reload`.
  - **Pass Criteria**: Included file merges cleanly; `spawn-on-reload` executes on reload.
- **`CFG-03` — `leafctl` Query, Subscribe & IPC Robustness**
  - **Steps**:
    1. Check socket permissions: `ls -la "$LEAF_SOCKET"` (expect `srw-------` / `0o600`).
    2. Run `leafctl query monitors`, `workspaces`, `windows`, `hud`, `tree`, `focused`, `inputs` (both text and `--json`).
    3. Run `leafctl subscribe --json all` in one terminal while switching workspaces, changing modes, and opening/closing windows.
    4. **Wedged subscriber test**: Pipe `leafctl subscribe --json all | sleep 10` while rapidly switching workspaces/focus 300+ times.
  - **Pass Criteria**: All queries return valid JSON; live events stream immediately; wedged subscriber is cleanly evicted by the 64 KiB / 256-item queue cap without stalling `leaf` or `waybar`.
