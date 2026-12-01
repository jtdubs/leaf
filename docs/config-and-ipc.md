# Configuration & IPC Design

## 1. Division of Responsibility

- **Declarative KDL Config (`~/.config/leaf/config.kdl`)**: Owns persistent setup — inputs, outputs, keybindings/modes, appearance/borders, startup commands, workspace preferences, and static window rules. Reloaded atomically (`leaf msg reload` or keybind).
- **IPC (`leaf msg ...`)**: Owns live state interrogation, tree/window/workspace manipulation, event subscriptions (e.g., for `waybar`), and ephemeral runtime commands (like one-shot window rules). It does **not** mutate or persist the config file.

---

## 2. Declarative KDL Configuration

KDL provides clean block nesting similar to `sway`/`niri`, with a battle-tested Rust parser and rich error diagnostics (`miette`).

### Illustrative Config Sketch

```kdl
// General behavior
general {
    focus-follows-mouse false
    floating-modifier "Mod4"
    automatic-scheme "longest-side" // or "spiral"
    smart-borders true
    smart-gaps true
    inner-gap 0
    outer-gap 0
    background "#161920"
}

// Minimalist borders & preselection indicator
theme {
    border-width 2
    focused-border "#28303D"
    focused-inactive-border "#161920"
    unfocused-border "#161920"
    preselect-color "#4C566A80"
}

// Input devices
input {
    keyboard {
        xkb-options "caps:escape"
        numlock true
    }
    touchpad {
        tap true
        dwt false
    }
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
}

output "HDMI-A-1" {
    mode "3840x2160@60"
    position x=0 y=0
    scale 1.0
}

// Workspace monitor affinity (optional hints, not hard ownership)
workspace "1" output="DP-1"
workspace "2" output="eDP-1"

// Startup commands
spawn-at-startup "waybar"
spawn-at-startup "/usr/libexec/hyprpolkitagent"

// Hardware switch bindings
switches {
    lid-close { output-disable "eDP-1" }
    lid-open  { output-enable  "eDP-1" }
}

// Static window rules
window-rule {
    match app-id="polkit-gnome-authentication-agent-1"
    floating true
}

window-rule {
    match window-type="dialog"
    floating true
}

// Keybindings (see Section 3 for mode/leader support)
binds {
    Mod4+Return { spawn "alacritty" }
    Mod4+w      { close-window }
    Mod4+f      { toggle-fullscreen }
    Mod4+m      { toggle-monocle }
    Mod4+Shift+t { toggle-floating }
    Mod4+Shift+c { reload-config }

    // Focus & move
    Mod4+h { focus-direction "west" }
    Mod4+j { focus-direction "south" }
    Mod4+k { focus-direction "north" }
    Mod4+l { focus-direction "east" }

    // Preselection
    Mod4+Ctrl+h { preselect "west" }
    Mod4+Ctrl+j { preselect "south" }
    Mod4+Ctrl+k { preselect "north" }
    Mod4+Ctrl+l { preselect "east" }
    Mod4+Ctrl+Space { preselect-cancel }

    // Workspaces (always bring into view on focused monitor)
    Mod4+1 { workspace "1" }
    Mod4+Shift+1 { move-to-workspace "1" }

    // Locked-screen media / brightness / screenshot keys
    XF86AudioRaiseVolume allow-when-locked=true { spawn "sh" "-c" "..." }
}
```

### Atomic Reload Semantics
1. Read and parse `config.kdl` in `leaf-config`.
2. Run semantic validation (valid key names, valid hex colors, known actions, non-negative sizes).
3. If validation fails: keep the existing live config untouched and return structured errors (logged + returned to `leaf msg reload` / desktop notification).
4. If valid: diff and apply updated settings, bindings, outputs, and rules to `leaf-core` and the Smithay shell.

---

## 3. Keybinding Engine (Deferred Ergonomics: Chords vs. Modal vs. Leader)

The ergonomic question of **modifier chords** vs. **vim-style persistent modes** vs. **tmux-style one-shot leader keys** is intentionally deferred until `leaf` is usable enough to experiment with in practice.

To keep all three options effortless without rewriting input handling later, the keybinding engine will be built around **named modes** with an optional `one-shot=true` flag:
- **Standard chords**: Live in the `"default"` mode (`Mod4+h`, `Mod4+Shift+1`, etc.).
- **Vim-style modal**: `Mod4+p { enter-mode "preselect" }` enters a persistent mode until `Escape` returns to `"default"`.
- **Tmux-style leader**: `mode "leader" one-shot=true { ... }` executes a single matching action and automatically returns to `"default"`.

Because all actions in `binds` map directly to the same `Action` enum used by `leaf-core`, internal bindings execute with **zero fork/exec latency**.

---

## 4. `leaf msg` Subcommand CLI & IPC Protocol

### Transport
- Unix domain socket at `$XDG_RUNTIME_DIR/leaf-<wayland-display>.sock` (exported to child processes as `$LEAF_SOCKET`).
- **Newline-delimited JSON** (NDJSON) framing:
  - Request: one JSON line → Response: one JSON line (`{ "ok": true, "data": ... }` or `{ "ok": false, "error": "..." }`).
  - Subscription: client sends `{ "subscribe": ["workspace", "focus", "window"] }` → server streams one JSON event per line until disconnect.

### CLI Design (`leaf msg ...`)
Modern, readable subcommands via `clap`. Human-readable output by default; `--json` flag on all query/subscribe commands for scripting and `waybar` integration.

```text
# State interrogation
leaf msg query monitors [--json]
leaf msg query workspaces [--json]
leaf msg query windows [--workspace <name>] [--floating] [--json]
leaf msg query tree [--workspace <name>] [--json]
leaf msg query focused [--json]

# Tree & window manipulation
leaf msg node focus <west|south|north|east|next|prev|parent|child>
leaf msg node preselect <west|south|north|east> [--ratio <0.1..0.9>]
leaf msg node preselect cancel
leaf msg node insert-receptacle
leaf msg node kill-receptacles
leaf msg node swap <west|south|north|east|biggest|last>
leaf msg node rotate <90|180|270>
leaf msg node flip <horizontal|vertical>
leaf msg node balance
leaf msg node equalize
leaf msg node resize <west|south|north|east> <delta>
leaf msg node close
leaf msg node toggle-floating
leaf msg node toggle-fullscreen

# Workspaces & monitors
leaf msg workspace focus <name>
leaf msg workspace send-window <name>
leaf msg workspace layout <tiled|monocle|toggle>
leaf msg monitor focus <west|south|north|east|next|prev|name>

# Ephemeral runtime rules
leaf msg rule add --one-shot [--app-id <re>] [--title <re>] [--floating] [--workspace <name>] [--receptacle <id>]

# Session & config
leaf msg reload
leaf msg exit
leaf msg subscribe <event-types...>   # Streams NDJSON events for waybar/scripts

# Offline config validation (no running compositor needed)
leaf validate [--config <path>]
```

### Event Stream (for `waybar` & Scripting)
Events emitted on subscription:
- `monitor_changed` (added/removed/geometry/active workspace)
- `workspace_changed` (created/focused/layout changed/window count changed)
- `focus_changed` (focused monitor, workspace, window)
- `window_changed` (mapped/unmapped/title/floating/fullscreen)
- `mode_changed` (current keybinding mode name — great for a `waybar` mode indicator if experimenting with modal/leader bindings)
