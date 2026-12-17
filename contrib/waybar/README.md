# Waybar Integration for `leaf`

`leaf` implements the standard **`ext-workspace-v1`** Wayland protocol natively, so
Waybar (>= 0.12) renders clickable per-workspace buttons via its built-in
`ext/workspaces` module — matching `sway/workspaces` in appearance and behavior with
zero polling scripts.

Pair it with `leafctl waybar` (`custom/leaf`) for an optional `sway/mode`-style badge
that stays hidden during normal tiled operation and appears only in monocle layout or
non-default keybinding modes (`layout`, `visual`, `resize`)—with no external scripts or
extra runtime dependencies.

## Waybar Configuration (`~/.config/waybar/config`)

```jsonc
{
  "layer": "top",
  "position": "top",
  "modules-left": [
    "ext/workspaces",
    "custom/leaf"
  ],
  "ext/workspaces": {
    "format": "{name}",
    "on-click": "activate",
    "sort-by-coordinates": true
  },
  "custom/leaf": {
    "exec-if": "test -n \"$LEAF_SOCKET\"",
    "exec": "leafctl waybar",
    "return-type": "json",
    "format": "<span style=\"italic\">{}</span>",
    "restart-interval": 2
  }
}
```

## Styling (`~/.config/waybar/style.css`)

`ext/workspaces` uses `#workspaces button` and `.active` (equivalent to `sway/workspaces`'s
`.focused`):

```css
#workspaces button {
    padding: 0 8px;
    background-color: transparent;
    color: #ECEFF4;
    border-bottom: 3px solid transparent;
}

#workspaces button:hover {
    background: #222838;
    box-shadow: inherit;
    border-bottom: 3px solid #ECEFF4;
}

#workspaces button.focused,
#workspaces button.active {
    background-color: #28303D;
    border-bottom: 3px solid #ECEFF4;
}

#workspaces button.urgent {
    background-color: #D08770;
}

#custom-leaf {
    padding: 0 10px;
    margin: 0 4px;
    color: #ECEFF4;
}

#custom-leaf.monocle {
    background-color: #28303D;
    border-bottom: 3px solid #ECEFF4;
    font-weight: bold;
}

#custom-leaf.mode-resize {
    background-color: #EBCB8B;
    color: #161920;
    font-weight: bold;
}
```
