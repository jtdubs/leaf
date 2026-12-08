# Configuration (`config.kdl`)

`leaf` is configured declaratively in **`~/.config/leaf/config.kdl`** using [KDL](https://kdl.dev/). Config reloads (`leafctl reload` or <kbd>Mod4</kbd>+<kbd>Shift</kbd>+<kbd>c</kbd>) are **atomic**: parsing and semantic validation run to completion before touching live state, with rich [`miette`](https://github.com/zkat/miette) diagnostics on errors.

See also the installed man page `man 5 leaf-config`.

---

## Full Schema Example

```kdl
// General behavior
general {
    focus-follows-mouse #false
    floating-modifier "Mod4"
    quasi-modifier "Mod4"            // Hold to enter `quasi-mode` (or "none" to disable)
    quasi-mode "layout"              // Mode entered while `quasi-modifier` is held
    automatic-scheme "longest-side"  // or "spiral"
    smart-borders #true
    smart-gaps #true
    inner-gap 0
    outer-gap 0
    background "#161920"
    default-floating-size width=960 height=640
}

// Borders & interaction-model indicators
theme {
    border-width 2
    focused-border "#28303D"
    focused-inactive-border "#161920"
    unfocused-border "#161920"
    preselect-color "#4C566A80"
    mark-border "#EBCB8B"
    resize-edge-color "#88C0D0"
    mode-layout-border "#81A1C1"
    mode-visual-border "#B48EAD"
    mode-resize-border "#D08770"
    mode-unfocused-border "#4C566A"
    urgent-border "#BF616A"
}

// Cursor theme & size (exported via XCURSOR_THEME / XCURSOR_SIZE)
cursor {
    theme "Adwaita"
    size 24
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
        tap #true
        dwt #false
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
        scroll-factor 1.0                // > 0.0
    }
    pointer {
        accel-profile "flat"
        accel-speed 0.0
        natural-scroll #false
        left-handed #false
        middle-emulation #false
        scroll-factor 1.0
    }
    trackpoint {
        accel-profile "adaptive"
        accel-speed 0.3
        scroll-method "on-button-down"
        scroll-button 274                // Linux evdev button code (274 = BTN_MIDDLE)
    }
    tablet {
        output "DP-1"                    // Optional output connector to map stylus coordinates onto
    }
    // Per-device rules override type-level settings (matched by regex `name` and/or `type`)
    device {
        match name="Logitech.*MX.*" type="pointer"
        accel-profile "flat"
        scroll-factor 1.5
    }
}

// Multi-finger touchpad swipe bindings (`zwp_pointer_gestures_v1`)
gestures {
    swipe-threshold 120
    swipe fingers=3 direction="left"  { workspace-next }
    swipe fingers=3 direction="right" { workspace-prev }
}

// Output layouts
output "eDP-1" {
    mode "2256x1504@59.999"
    position x=1920 y=0
    scale 1.5
}

output "DP-1" {
    mode "3840x2160@60"
    position x=0 y=0
    scale 2.0
    vrr "on-demand"         // "off", "on", or "on-demand"
    allow-tearing #false    // Opt-in tearing for unoccluded fullscreen async clients
}

output "HDMI-A-1" {
    mode "1920x1080@60"
    mirror "eDP-1"          // Mirror/clone eDP-1
}

// Integrated XWayland HiDPI scaling ("auto", "integer", "none", or positive finite factor)
xwayland {
    scale "auto"
}

// Workspace monitor affinity hints (not hard ownership)
workspace "1" output="DP-1"
workspace "2" output="eDP-1"

// Startup commands (run once at startup, never on reload)
spawn-at-startup "waybar"
spawn-at-startup "/usr/libexec/hyprpolkitagent"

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
    scratchpad #true
}
```

---

## Keybinding Modes

The keybinding engine supports three complementary styles:

- **Top-level `binds { ... }`:** Active in Passthrough (`"default"` mode). Add `allow-when-locked=#true` for media/brightness/screenshot keys that should work while locked.
- **Named `mode "<name>" { ... }`:** Used for `"layout"` (entered via `quasi-modifier` or `enter-mode`), `"visual"`, `"resize"`, or any custom mode you define.
- **One-shot leader modes:** `mode "leader" one-shot=#true { ... }` executes a single matching action and immediately returns to `"default"`.

---

## Atomic Reload & Reconciliation Rules

When you run `leafctl reload` (or press <kbd>Mod4</kbd>+<kbd>Shift</kbd>+<kbd>c</kbd>):

1. If `--config` was omitted at startup, `leaf` re-evaluates the lookup chain (`$XDG_CONFIG_HOME/leaf/config.kdl` → `/etc/leaf/config.kdl`) so newly created user configs take effect immediately.
2. The root config and all `include`d files are parsed and semantically validated (valid key names, hex colors, known actions, regexes, mode references, cycle detection up to depth 16).
3. If validation fails, the live session is **untouched** and structured errors are returned.
4. If valid, updates apply immediately:
   - `general`, `theme`, `cursor`, `input`, `gestures`, `xwayland`, `switches`, `binds`, `mode`: applied live (`libinput` properties and per-device rules re-apply to all attached devices); current mode resets to `"default"`.
   - `output` blocks: diffed and applied; removed outputs fall back to preferred/auto mode.
   - `workspace ... output=...`: updates `preferred_output` metadata only without shuffling currently viewed workspaces.
   - `window-rule`: applies to newly mapped windows only.
   - `spawn-at-startup`: startup only; never re-run on reload.
