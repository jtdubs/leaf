# Configuration & IPC Design

## 1. Division of Responsibility

- **Declarative KDL Config (`~/.config/leaf/config.kdl`)**: Owns persistent setup — inputs, outputs, keybindings/modes, appearance/borders, startup commands, workspace preferences, and static window rules. Reloaded atomically (`leafctl reload` or keybind).
- **IPC (`leafctl ...`)**: A tiny, zero-Smithay CLI binary that owns live state interrogation, tree/window/workspace manipulation, event subscriptions (e.g., for `waybar`), ephemeral runtime commands (like one-shot window rules), and offline config validation (`leafctl validate`). It does **not** mutate or persist the config file.

---

## 2. Declarative KDL Configuration

KDL provides clean block nesting similar to `sway`/`niri`, with a battle-tested Rust parser and rich error diagnostics (`miette`).

### Illustrative Config Sketch

```kdl
// General behavior
general {
    focus-follows-mouse #false
    warp-cursor "none"               // "none", "monitor", or "window" (keyboard/IPC focus switches only)
    floating-modifier "Mod4"
    quasi-modifier "Mod4"            // Hold to enter `quasi-mode` (or "none" to disable)
    quasi-mode "layout"              // Mode entered while `quasi-modifier` is held
    automatic-scheme "longest-side"  // or "spiral"
    monocle-cycle-axis "both"        // "both", "horizontal", "vertical", or "none"
    smart-borders #true
    smart-gaps #true
    inner-gap 0
    outer-gap 0
    background "#161920"
    default-floating-size width=960 height=640
    ring-show-on-add #false          // #true to auto-show the Ring when adding a window while hidden
    hud-show-on-add #true            // #true (default) to auto-show the HUD when pinning a window while hidden
}

// Minimalist borders, drop-preview & interaction-model indicators
theme {
    border-width 2
    focused-border "#28303D"
    focused-inactive-border "#161920"
    unfocused-border "#161920"
    drop-preview-color "#4C566A80"
    mark-border "#EBCB8B"
    resize-edge-color "#BF616A"
    mode-layout-border "#88C0D0"
    mode-visual-border "#B48EAD"
    mode-resize-border "#D08770"
    mode-unfocused-border "#434C5E"
    hud-border "#5E81AC"
    hud-focused-border "#A3BE8C"
    urgent-border "#BF616A"
}

// Cursor theme, size & auto-hide (exported via XCURSOR_THEME / XCURSOR_SIZE)
cursor {
    theme "Adwaita"
    size 24
    hide-when-typing #false          // Hide cursor on non-modifier keypress; unhide on pointer activity
    hide-after-inactive-ms 5000      // Optional inactivity timeout in ms (0 or omit to disable)
}

// Optional session environment exported to systemd/D-Bus and spawned child processes
environment {
    QT_QPA_PLATFORM "wayland"
    MOZ_ENABLE_WAYLAND "1"
    LEGACY_VAR #null                 // `#null` unsets a variable for spawned children and systemd user env
}

// Optional modular includes (resolved relative to this file; supports `~/`)
include "theme.kdl"
include "local.kdl" optional=#true

// Input devices
input {
    keyboard {
        xkb-layout "us,de"
        xkb-options "caps:escape"
        numlock #true
        repeat-delay 300
        repeat-rate 30
    }
    touchpad {
        tap #true
        dwt #true                        // Omit to use libinput's default (enabled on internal touchpads)
        disable-while-trackpointing #true
        click-method "clickfinger"       // "button-areas" or "clickfinger"
        tap-button-map "lrm"             // "lrm" or "lmr"
        drag #true
        drag-lock #false
        accel-profile "adaptive"         // "flat" or "adaptive"
        accel-speed 0.2                  // -1.0..=1.0
        natural-scroll #true
        left-handed #false
        middle-emulation #false
        scroll-method "two-finger"       // "two-finger", "edge", "on-button-down", or "no-scroll"
        scroll-button-lock #false        // Lock scroll-on-button-down on click instead of hold
        scroll-factor 1.0                // > 0.0
    }
    pointer {
        accel-profile "flat"
        accel-speed 0.0
        natural-scroll #false
        left-handed #false
        middle-emulation #false
        scroll-button-lock #false
        scroll-factor 1.0
    }
    trackpoint {
        accel-profile "adaptive"
        accel-speed 0.3
        scroll-method "on-button-down"
        scroll-button 274                // Linux evdev button code (274 = BTN_MIDDLE)
        scroll-button-lock #false
    }
    tablet {
        output "DP-1"                    // Optional output connector to map stylus coordinates onto
    }
    touch {
        output "eDP-1"                   // Optional output connector to map touchscreen coordinates onto
    }
    // Per-device rules override type-level settings (matched by regex `name` and/or `type`:
    // "touchpad", "pointer", "trackpoint", or "touch")
    device {
        match name="Logitech.*MX.*" type="pointer"
        accel-profile "flat"
        scroll-factor 1.5
    }
    device {
        match name="ELAN.*Touchscreen" type="touch"
        map-to-output "eDP-1"
    }
}

// Multi-finger touchpad swipe bindings (`zwp_pointer_gestures_v1`)
gestures {
    swipe-threshold 120
    swipe fingers=3 direction="left"  { workspace-next }
    swipe fingers=3 direction="right" { workspace-prev }
}

// Output layouts (`output-device` matches by EDID and takes precedence over `output-port`;
// run `leafctl query monitors` to inspect connector names and EDID `make`/`model`/`serial`)
output-port "eDP-1" {
    mode "2256x1504@59.999"
    position x=1920 y=0
    scale 1.5
}

output-device "desk-4k" {
    match make="DEL" model="DELL U2723QE" serial="CN0ABC12345"
    mode "3840x2160@60"
    position x=0 y=0
    scale 2.0
    vrr "on-demand"         // "off", "on", or "on-demand"
    allow-tearing #false    // Opt-in tearing for unoccluded fullscreen async clients
    allow-overlay-scanout #false // Opt-in DRM overlay plane scanout (LEAF_NO_OVERLAY_SCANOUT=1 disables globally; LEAF_NO_HW_CURSOR=1 forces software cursor)
}

output-port "HDMI-A-1" {
    mode "1920x1080@60"
    mirror "eDP-1"  // Mirror/clone eDP-1 (or an `output-device` friendly name; falls back if source disconnects)
}

// Integrated XWayland (`enabled #false` skips launching Xwayland for pure-Wayland sessions;
// `scale`: "auto", "integer", "none" [= 1.0], or positive finite factor)
xwayland {
    enabled #true
    scale "auto"
}

// Workspace monitor affinity (optional hints; matches `output-device` names first, then connector names)
workspace "1" output="desk-4k"
workspace "2" output="eDP-1"

// Startup commands (run once at startup, never on reload)
spawn-at-startup "waybar"
spawn-at-startup "/usr/libexec/hyprpolkitagent"

// Reload hooks (run at startup after `spawn-at-startup` and after every valid config reload)
spawn-on-reload "pkill" "-USR2" "waybar"

// Hardware switch bindings
switches {
    lid-close { output-disable "eDP-1" }
    lid-open  { output-enable  "eDP-1" }
}

// Static window rules (evaluated once at initial window placement)
window-rule {
    match app-id="polkit-gnome-authentication-agent-1"
    floating #true
}

window-rule {
    match window-type="dialog"
    floating #true
}

window-rule {
    match app-id="^dropdown-term$"
    ring #true
}

window-rule {
    match title="^Picture-in-Picture$"
    hud #true                        // Mutually exclusive with `ring #true`
    floating-rect x=1420 y=740 width=480 height=270
}

window-rule {
    match app-id="^mpv$"
    floating #true
    floating-rect x=100 y=80 width=1280 height=720
    border "none"                    // "none", "pixel" <px>, or <px> (non-negative)
    inhibit-idle "fullscreen"        // "none", "visible", "focus", "fullscreen", "open" (or #true/#false)
}

window-rule {
    match tag="^settings$"           // Matches `xdg_toplevel_tag_v1` tag (regex)
    floating #true
}

// Keybindings (see Section 3 for mode/leader support)
binds {
    Mod4+Return  { spawn "alacritty" }
    Mod4+w       { close-window }
    Mod4+f       { toggle-fullscreen }
    Mod4+m       { toggle-monocle }
    Mod4+Shift+t { toggle-floating }
    Mod4+t       { focus-layer-toggle }
    Mod4+u       { focus-urgent }
    Mod4+Shift+c { reload-config }
    Mod4+Space   { switch-xkb-layout "next" } // "next", "prev", or 0-based index

    // The Ring, The HUD & output mirroring
    Mod4+minus        { ring-toggle }
    Mod4+Shift+minus  { ring-toggle-window }
    Mod4+bracketleft  { ring-prev }
    Mod4+bracketright { ring-next }
    Mod4+p            { hud-toggle-window }
    Mod4+backslash    { hud-toggle }
    Mod4+Shift+m      { output-mirror "HDMI-A-1" "eDP-1" } // or "off"

    // Spatial & tree navigation
    Mod4+h { focus-direction "west" }
    Mod4+j { focus-direction "south" }
    Mod4+k { focus-direction "north" }
    Mod4+l { focus-direction "east" }
    Mod4+a { focus-parent }
    Mod4+Shift+a { focus-child }
    Mod4+Alt+h { select-extend "west" }
    Mod4+Alt+j { select-extend "south" }
    Mod4+Alt+k { select-extend "north" }
    Mod4+Alt+l { select-extend "east" }
    Mod4+Alt+Space { select-shrink }

    // Workspaces (always bring into view on focused monitor)
    Mod4+1 { workspace "1" }
    Mod4+Shift+1 { move-to-workspace "1" }
    Mod4+BracketRight { workspace-next }
    Mod4+BracketLeft  { workspace-prev }
    Mod4+Shift+BracketRight { move-workspace-to-output "next" }

    // Locked-screen, hold-to-repeat, and shortcut-inhibitor-bypassing media keys
    XF86AudioRaiseVolume allow-when-locked=#true repeat=#true allow-when-inhibited=#true {
        spawn "wpctl" "set-volume" "@DEFAULT_AUDIO_SINK@" "5%+"
    }
}
```

### Startup Config Lookup, Fallback & `include` Directives
- **Lookup chain (when `--config` is omitted):** `$XDG_CONFIG_HOME/leaf/config.kdl` (or `~/.config/leaf/config.kdl`) → `/etc/leaf/config.kdl` → built-in safe fallback (`Config::fallback_default()`), ensuring display-manager users without a config file always have working terminal, navigation, close, workspace, reload, and exit bindings.
- **`include "<path>" [optional=#true]`:** Resolves relative to the including file's parent directory (with `~/` expansion), enforces cycle detection and bounded nesting depth (16), and merges repeated blocks across files (last-wins for scalar fields in `general`/`theme`/`cursor`/`input`/`switches`/`xwayland`/`environment`, appending `spawn-at-startup` and `spawn-on-reload`, while still rejecting duplicate output names, duplicate workspace names, or duplicate keybindings in the same mode). Syntax and semantic errors report the exact included file and span via `miette`.

### Atomic Reload & Live-State Reconciliation
1. When `--config` was omitted at startup, re-evaluate the lookup chain (`$XDG_CONFIG_HOME/leaf/config.kdl` → `/etc/leaf/config.kdl`) so newly created user configs take effect immediately on reload.
2. Read and parse the root config and all `include`d files in `leaf-config`.
3. Run semantic validation (valid key names, valid hex colors, known actions, non-negative sizes/borders, valid `environment` keys, `accel-speed` in `-1.0..=1.0`, finite `scroll-factor > 0.0`, valid regexes, valid mode references).
4. If validation fails: keep the existing live config untouched, skip `spawn-on-reload`, and return structured errors (logged + returned to `leafctl reload`).
5. If valid, apply updates with explicit reconciliation rules:
   - **`general`, `theme`, `cursor`, `input`, `gestures`, `xwayland`, `switches`, `binds`**: Applied immediately (`libinput` properties and per-device rules are re-applied live to all attached devices, cursor inactivity timers are re-armed/canceled); `current_mode` is always reset to `"default"` (with `mode_changed` emitted) so renaming/removing a mode can never trap the user. (`xwayland.enabled` takes effect at session startup.)
   - **`environment`**: Diffed against the previous environment block; updated values are exported via `dbus-update-activation-environment --systemd`, and keys set to `#null` or removed are unset via `systemctl --user unset-environment` (while keeping `WAYLAND_DISPLAY`, `LEAF_SOCKET`, `XDG_ACTIVATION_TOKEN`, and `DESKTOP_STARTUP_ID` authoritative).
   - **`output` blocks**: Diffed and applied (mode/position/scale); outputs whose block was removed fall back to preferred/auto mode.
   - **`workspace ... output=...`**: Updates `preferred_output` metadata only; never forcibly shuffles currently viewed workspaces.
   - **`window-rule`**: Applies to newly mapped windows only; never retroactively moves/floats existing windows.
   - **`spawn-at-startup`**: Startup only; never re-run on reload.
   - **`spawn-on-reload`**: Runs at startup (after `spawn-at-startup`) and after every successful reload; never runs when reload validation fails.

---

## 3. Keybinding Engine & Interaction Model

The keybinding engine is built around **named modes** with optional `one-shot=#true`, **quasi-mode** (`quasi-modifier` + `quasi-mode`), and **latched modes** (`latch-normal`, `step-back-mode`):
- **Standard chords**: Live in the `"default"` mode (`Mod4+h`, `Mod4+Shift+1`, etc.).
- **Quasi-mode & Latched Layout / Visual / Resize**: Holding `quasi-modifier` (`Mod4`) temporarily enters `quasi-mode` (`layout`); pressing `Escape` latches modifier-free Layout mode, while `step-back-mode` steps out one level (`visual`/`resize` → `layout` → `default`). See [docs/interaction-model.md](interaction-model.md) for the complete interaction specification.
- **One-shot leader**: `mode "leader" one-shot=#true { ... }` executes a single matching action and automatically returns to `"default"`.

Because all actions in `binds` map directly to `leaf_ipc::ShellAction` (wrapping `leaf_core::CoreAction`), internal bindings execute with **zero fork/exec latency** using a pre-compiled `CompiledKeymap`.

---

## 4. `leafctl` Subcommand CLI & IPC Protocol

### Transport & Framing
- Unix domain socket at `$XDG_RUNTIME_DIR/leaf-<wayland-display>.sock` (`0o600`, peer-UID verified via `SO_PEERCRED`, exported to child processes as `$LEAF_SOCKET`).
- **Newline-delimited JSON** (NDJSON) framing:
  - Query request: one JSON line → Response: `{ "ok": true, "data": ... }` (or `{ "ok": false, "error": "..." }`).
  - Action request (`Request::Action`): one JSON line → Response: `{ "ok": true, "changed": true|false }` (keeping `ok: true` with `changed: false` for non-fatal boundary no-ops like focusing at an edge, `focus-urgent` with no urgent window, or resizing at a size clamp; `{ "ok": false, "error": "..." }` on error).
  - Subscription: client sends `{ "subscribe": ["workspace", "focus", "window"] }` → server replies with an initial `{ "ok": true }` ack line, then streams one JSON event per line until disconnect.
  - **Non-blocking backpressure**: Subscriber writes are non-blocking with a bounded per-client queue on the `calloop` event loop; slow/wedged subscribers are disconnected rather than stalling the compositor.
- **Wire ID format**: All `SlotMap` IDs (`NodeId`, `WindowId`, `WorkspaceId`, `MonitorId`) serialize as opaque `u64` integers (`KeyData::as_ffi()`).
- **Session-lock IPC policy**: While `ext-session-lock-v1` is active, read-only `query`, `subscribe`, `rule list`, and `layout save` requests are allowed; mutating commands (`node`, `workspace`, `ring`, `hud`, `monitor`, `output`, `input`, `rule add/remove`, `layout restore`, `spawn`, `reload`, `exit`) are rejected with an error.

### CLI Design (`leafctl ...`)
Modern, readable subcommands via `clap`. Human-readable output by default (silent exit 0 for actions); global `--json` flag outputs machine-readable JSON for queries, subscriptions, and action responses (`{"ok":true,"changed":...}`).

```text
# State interrogation
leafctl query monitors [--json]
leafctl query workspaces [--json]
leafctl query windows [--workspace <name>] [--floating] [--ring] [--hud] [--json]
leafctl query hud [--json]
leafctl query tree [--workspace <name>] [--json]
leafctl query focused [--json]
leafctl query inputs [--json]
leafctl query version [--json]
leafctl query keybinds [--mode <name>] [--json]

# Tree & window manipulation (all targetable ops accept optional --node <id> or --window <id>)
leafctl node focus <west|south|north|east|next|prev|parent|child|tiled|floating|toggle-layer>
leafctl node focus-mru
leafctl node focus-urgent
leafctl node collapse
leafctl node select-extend <west|south|north|east>
leafctl node select-shrink
leafctl node open-receptacle <west|south|north|east>
leafctl node insert-receptacle
leafctl node kill-receptacles
leafctl node mark [--clear]
leafctl node swap <west|south|north|east|biggest|last|--mark>
leafctl node move <west|south|north|east|--mark>
leafctl node rotate <90|180|270>
leafctl node flip <horizontal|vertical>
leafctl node balance
leafctl node equalize
leafctl node resize <west|south|north|east> <delta-px>
leafctl node close
leafctl node toggle-floating
leafctl node toggle-fullscreen

# Workspaces, Ring, HUD, monitors, outputs & input
leafctl workspace focus <name>
leafctl workspace next
leafctl workspace prev
leafctl workspace move-to-output <west|south|north|east|next|prev|<name>>
leafctl workspace send-window <name>
leafctl workspace layout <tiled|monocle|toggle>
leafctl ring toggle
leafctl ring toggle-window [--node <id> | --window <id>]
leafctl ring prev
leafctl ring next
leafctl hud toggle
leafctl hud toggle-window [--node <id> | --window <id>]
leafctl monitor focus <west|south|north|east|next|prev|name>
leafctl output enable <name>
leafctl output disable <name>
leafctl output toggle <name>
leafctl output mirror <output> <source|off|--off>
leafctl input switch-layout <next|prev|<index>>

# Ephemeral runtime rules
leafctl rule add --one-shot [--app-id <re>] [--title <re>] [--class <re>] [--instance <re>] [--role <re>] [--tag <re>] [--window-type <type>] [--xwayland <bool>] [--floating] [--fullscreen] [--ring] [--hud] [--focus <bool>] [--size <w>x<h>] [--floating-rect <x>,<y>,<w>x<h>] [--border <none|px>] [--inhibit-idle <none|visible|focus|fullscreen|open>] [--workspace <name>] [--receptacle <id>]
leafctl rule list [--json]
leafctl rule clear

# Layout templates & session save/restore
leafctl layout save [--workspace <name> | --all] [--with-apps]
leafctl layout restore [--workspace <name>] [--spawn] [--replace]   # Reads JSON template from stdin (or --file <path>)

# Session, process launch & config
leafctl spawn [--] <command> [args...]   # Launch through compositor session env (flags after <command> forwarded verbatim)
leafctl reload
leafctl exit
leafctl subscribe <event-types...>   # Streams NDJSON events (`all`, `monitor`, `workspace`, `focus`, `window`, `mode`)

# Offline config validation, version info, shell completions & man pages (zero-Smithay, no running compositor needed)
leafctl validate [--config <path>]
leafctl version [--json]
leafctl completions <bash|zsh|fish>
leafctl man <out-dir>
```

Man pages are also shipped as `leaf(1)`, `leafctl(1)`, and `leaf-config(5)` (`docs/man/leaf-config.5`).

### Event Stream (for `waybar` & Scripting)
Events emitted on subscription:
- `monitor_changed` (added/removed/geometry/active workspace)
- `workspace_changed` (created/focused/layout changed/window count changed)
- `focus_changed` (focused monitor, workspace, window)
- `window_changed` (mapped/unmapped/title/floating/fullscreen)
- `mode_changed` (current keybinding mode name — great for a `waybar` mode indicator if experimenting with modal/leader bindings)
