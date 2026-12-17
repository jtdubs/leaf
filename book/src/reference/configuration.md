# Configuration (`config.kdl`)

`leaf` is configured declaratively in **`~/.config/leaf/config.kdl`** using [KDL](https://kdl.dev/). Config reloads (`leafctl reload` or <kbd>Mod4</kbd>+<kbd>Shift</kbd>+<kbd>c</kbd>) are **atomic**: parsing and semantic validation run to completion before touching live state, with rich [`miette`](https://github.com/zkat/miette) diagnostics on errors.

See also the installed man page `man 5 leaf-config`.

---

## Full Schema Example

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
    skip-cursor-only-updates-during-vrr #false // #true to skip cursor-only DRM commits while VRR is active
}

// Borders & interaction-model indicators
theme {
    border-width 2
    focused-border "#28303D"
    focused-inactive-border "#161920"
    unfocused-border "#161920"
    drop-preview-color "#4C566A80"
    mark-border "#EBCB8B"
    resize-edge-color "#88C0D0"
    mode-layout-border "#81A1C1"
    mode-visual-border "#B48EAD"
    mode-resize-border "#D08770"
    mode-unfocused-border "#4C566A"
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

// Modular includes (resolved relative to this file; supports `~/`)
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
        off #false                       // Disable all events from this device class
        disabled-on-external-mouse #false // Disable touchpad automatically when an external mouse is connected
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
        // calibration-matrix 1.0 0.0 0.0 0.0 1.0 0.0
    }
    pointer {
        off #false
        accel-profile "flat"
        accel-speed 0.0
        natural-scroll #false
        left-handed #false
        middle-emulation #false
        scroll-button-lock #false
        scroll-factor 1.0
        // calibration-matrix 1.0 0.0 0.0 0.0 1.0 0.0
    }
    trackpoint {
        off #false
        accel-profile "adaptive"
        accel-speed 0.3
        scroll-method "on-button-down"
        scroll-button 274                // Linux evdev button code (274 = BTN_MIDDLE)
        scroll-button-lock #false
        // calibration-matrix 1.0 0.0 0.0 0.0 1.0 0.0
    }
    tablet {
        off #false
        output "DP-1"                    // Optional output connector to map stylus coordinates onto
        // calibration-matrix 1.0 0.0 0.0 0.0 1.0 0.0 // 2x3 libinput affine calibration matrix
    }
    touch {
        off #false
        output "eDP-1"                   // Optional output connector to map touchscreen coordinates onto
        // calibration-matrix 1.0 0.0 0.0 0.0 1.0 0.0 // 2x3 libinput affine calibration matrix
    }
    // Per-device rules override type-level settings (matched by regex `name` and/or `type`:
    // "touchpad", "pointer", "trackpoint", "touch", or "tablet"). Supports `off`,
    // `disabled-on-external-mouse`, `calibration-matrix`, and all pointer/touchpad options.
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
    allow-overlay-scanout #false // Opt-in DRM hardware overlay plane scanout (disable globally with LEAF_NO_OVERLAY_SCANOUT=1)
}

output-port "HDMI-A-1" {
    mode "1920x1080@60"
    mirror "eDP-1"          // Mirror/clone eDP-1 (or an `output-device` friendly name)
}

// Runtime virtual outputs (created via `leafctl output create` or `--backend headless`;
// never auto-spawned by config. Rejects hardware-only `vrr`, `allow-tearing`,
// `allow-overlay-scanout`, and `mirror`.)
output-virtual "VIRTUAL-1" {
    mode "1920x1080@60"
    scale 1.0
    position x=3840 y=0
}

// Integrated XWayland (`enabled #false` skips launching Xwayland for pure-Wayland sessions;
// `scale`: "auto", "integer", "none", or positive finite factor)
xwayland {
    enabled #true
    scale "auto"
}

// Workspace monitor affinity hints (matches `output-device` names first, then connector names)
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
```

---

## Keybinding Modes & Properties

The keybinding engine supports three complementary styles:

- **Top-level `binds { ... }`:** Active in Passthrough (`"default"` mode). Individual bindings accept boolean properties:
  - `allow-when-locked=#true` — execute even while the session is locked (`ext-session-lock-v1`).
  - `repeat=#true` — auto-repeat at `input.keyboard.repeat-delay` / `repeat-rate` while held (e.g. volume, brightness, or resize binds).
  - `allow-when-inhibited=#true` — execute even when the focused surface has an active `zwp_keyboard_shortcuts_inhibit_v1` inhibitor (e.g. media/lock keys inside VMs or remote-desktop clients).
- **Named `mode "<name>" { ... }`:** Used for `"layout"` (entered via `quasi-modifier` or `enter-mode`), `"visual"`, `"resize"`, or any custom mode you define.
- **One-shot leader modes:** `mode "leader" one-shot=#true { ... }` executes a single matching action and immediately returns to `"default"`.

---

## Atomic Reload & Reconciliation Rules

When you run `leafctl reload` (or press <kbd>Mod4</kbd>+<kbd>Shift</kbd>+<kbd>c</kbd>):

1. If `--config` was omitted at startup, `leaf` re-evaluates the lookup chain (`$XDG_CONFIG_HOME/leaf/config.kdl` → `/etc/leaf/config.kdl`) so newly created user configs take effect immediately.
2. The root config and all `include`d files are parsed and semantically validated (valid key names, hex colors, known actions, non-negative sizes/borders, valid `environment` keys, regexes, mode references, cycle detection up to depth 16).
3. If validation fails, the live session is **untouched**, `spawn-on-reload` is skipped, and structured errors are returned.
4. If valid, updates apply immediately:
   - `general`, `theme`, `cursor`, `input`, `gestures`, `xwayland`, `switches`, `binds`, `mode`: applied live (`libinput` properties and per-device rules re-apply to all attached devices, cursor inactivity timers are reconciled); current mode resets to `"default"`. (`xwayland.enabled` takes effect at session startup.)
   - `environment`: updated keys are exported to systemd/D-Bus and keys set to `#null` or removed are unset (while keeping `WAYLAND_DISPLAY`, `LEAF_SOCKET`, and `XDG_ACTIVATION_TOKEN` intact).
   - `output` blocks: diffed and applied; removed outputs fall back to preferred/auto mode.
   - `workspace ... output=...`: updates `preferred_output` metadata only without shuffling currently viewed workspaces.
   - `window-rule`: applies to newly mapped windows only.
   - `spawn-at-startup`: startup only; never re-run on reload.
   - `spawn-on-reload`: runs at startup (after `spawn-at-startup`) and after every valid reload.
