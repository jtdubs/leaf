# Waybar Integration for `leaf`

`leaf-waybar.sh` is a lightweight Waybar `custom` module script that streams
live `workspace`, `focus`, and `mode` events from `leaf` via
`leafctl subscribe workspace focus mode` and emits Waybar JSON lines.

## Requirements

- `leafctl` in `$PATH` (or override via `LEAFCTL=/path/to/leafctl`)
- `jq`

## Waybar Configuration (`~/.config/waybar/config.jsonc`)

```jsonc
{
  "layer": "top",
  "position": "top",
  "modules-left": ["custom/leaf"],
  "custom/leaf": {
    "exec": "/path/to/leaf/contrib/waybar/leaf-waybar.sh",
    "return-type": "json",
    "restart-interval": 2
  }
}
```

## Styling (`~/.config/waybar/style.css`)

The script emits CSS classes `"leaf"`, `"tiled"` or `"monocle"`, and
`"mode-<name>"` whenever a non-default keybinding mode (e.g. `resize`) is active:

```css
#custom-leaf {
  padding: 0 10px;
}

#custom-leaf.monocle {
  font-weight: bold;
}

#custom-leaf.mode-resize {
  background-color: #d79921;
  color: #1d2021;
}
```

## Output Format

- `[1]` — currently focused workspace
- `(2)` — visible workspace on another monitor
- `3` — background workspace with open windows
- `[T]` / `[M]` — focused workspace layout mode (`tiled` / `monocle`)
- `[resize]` — active keybinding mode badge (hidden in `default` mode)
