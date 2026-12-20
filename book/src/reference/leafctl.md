# CLI & IPC (`leafctl`)

`leafctl` is a lightweight, zero-Smithay CLI binary that communicates with `leaf` over a newline-delimited JSON (NDJSON) Unix domain socket (`$LEAF_SOCKET`, located at `$XDG_RUNTIME_DIR/leaf-<wayland-display>.sock` with `0o600` permissions and `SO_PEERCRED` peer-UID verification).

All query commands print human-readable output by default; pass the global `--json` flag for machine-readable JSON on queries, event streams, and action responses (`{"ok":true,"changed":true|false}`, where `changed: false` denotes a non-fatal boundary no-op). See also `man 1 leafctl`.

---

## Command Reference

### State Queries

```bash
leafctl query monitors [--json]
leafctl query workspaces [--json]
leafctl query windows [--workspace <name>] [--floating] [--ring] [--hud] [--json]
leafctl query hud [--json]
leafctl query tree [--workspace <name>] [--json]
leafctl query focused [--json]
leafctl query inputs [--json]
leafctl query version [--json]
leafctl query keybinds [--mode <name>] [--json]
```

### Tree & Window Manipulation

All targetable operations accept an optional `--node <id>` or `--window <id>` (opaque `u64` IDs from `leafctl query`):

```bash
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
```

### Workspaces, The Ring, The HUD, Monitors, Outputs & Input

```bash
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
leafctl output create [--name <name>] [--mode <WxH[@Hz]>] [--scale <factor>] [--pos <X,Y>]
leafctl output destroy <name>
leafctl output mirror <output> <source|off|--off>
leafctl input switch-layout <next|prev|<index>>
```

> **Virtual Outputs:** `leafctl output create` attaches a runtime virtual display (auto-named `VIRTUAL-1`, `VIRTUAL-2`, ... unless `--name` is specified) and inherits omitted `--mode`/`--scale`/`--pos` settings from any matching `output-virtual "<name>"` block in `config.kdl`. Virtual outputs are marked `[virtual]` in `leafctl query monitors` (`"is_virtual": true` with `--json`) and can be detached cleanly with `leafctl output destroy <name>` without losing windows.

### Ephemeral One-Shot Rules

```bash
leafctl rule add --one-shot \
    [--app-id <re>] [--title <re>] [--class <re>] [--instance <re>] [--role <re>] \
    [--window-type <type>] [--xwayland <bool>] \
    [--floating] [--fullscreen] [--ring] [--hud] [--focus <bool>] \
    [--size <w>x<h>] [--floating-rect <x>,<y>,<w>x<h>] \
    [--border <none|px>] [--inhibit-idle <none|visible|focus|fullscreen|open>] \
    [--workspace <name>] [--receptacle <id>]
leafctl rule list [--json]
leafctl rule clear
```

### Layout Save & Restore

```bash
# Save a workspace (or all workspaces) with optional app launch metadata
leafctl layout save [--workspace <name> | --all] [--with-apps] > layout.json

# Restore from file or stdin
leafctl layout restore --file layout.json [--workspace <name>] [--spawn] [--replace]
```

### Session, Process Launch, Events & Offline Tools

```bash
# Launch a command through the compositor's session environment
# (flags after <command> are forwarded verbatim to the spawned process)
leafctl spawn [--] <command> [args...]

leafctl reload
leafctl exit

# Stream NDJSON events (`all`, `monitor`, `workspace`, `focus`, `window`, `mode`)
leafctl subscribe workspace focus mode

# Stream Waybar `custom/leaf` JSON status (mode + monocle badge)
leafctl waybar

# Offline tools (no running compositor required)
leafctl validate [--config <path>]
leafctl version [--json]
leafctl completions <bash|zsh|fish>
leafctl man <out-dir>
```

---

## Event Stream & Session-Lock Policy

- **Events:** `monitor_changed`, `workspace_changed`, `focus_changed`, `window_changed`, and `mode_changed` stream as NDJSON lines over a non-blocking, bounded per-client queue (slow subscribers are disconnected rather than stalling the compositor).
- **Session-lock security:** While `ext-session-lock-v1` is active, read-only `query`, `subscribe`, `rule list`, and `layout save` requests are allowed, while mutating commands (`node`, `workspace`, `ring`, `hud`, `monitor`, `output`, `input`, `rule add/remove`, `layout restore`, `spawn`, `reload`, `exit`) are rejected.
