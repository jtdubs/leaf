#!/usr/bin/env bash
# Waybar custom-module script for `leaf` keybinding mode and monocle layout status.
#
# Pair with Waybar's built-in `ext/workspaces` module (backed by `leaf`'s native
# `ext-workspace-v1` protocol) for clickable sway-style workspace buttons.
#
# Emits empty `text` in `default` mode + `tiled` layout so the module stays hidden
# (matching `sway/mode`), and displays a clean badge when in monocle layout or a
# non-default keybinding mode (e.g. `preselect`, `leader`, `resize`).
#
# Dependencies: `leafctl` (in PATH or $LEAFCTL) and `jq`.

set -euo pipefail

LEAFCTL="${LEAFCTL:-leafctl}"
CURRENT_MODE="default"

if ! command -v "$LEAFCTL" >/dev/null 2>&1; then
    printf '{"text":"leafctl not found","class":"error"}\n'
    exit 1
fi

if ! command -v jq >/dev/null 2>&1; then
    printf '{"text":"jq not found","class":"error"}\n'
    exit 1
fi

emit_status() {
    local ws_json
    if ! ws_json="$("$LEAFCTL" query --json workspaces 2>/dev/null)"; then
        return 0
    fi

    jq -cn --arg mode "$CURRENT_MODE" --argjson workspaces "$ws_json" '
        ($workspaces | map(select(.focused)) | first) as $focused
        | ($focused.layout // "tiled") as $layout
        | (
            (if $layout == "monocle" then ["monocle"] else [] end)
            + (if $mode != "default" then [$mode] else [] end)
          ) as $badges
        | {
            text: ($badges | join(" · ")),
            tooltip: (
                "Workspace: " + ($focused.name // "-")
                + "\nLayout: " + $layout
                + "\nMode: " + $mode
            ),
            class: (
                ["leaf", $layout]
                + (if $mode != "default" then ["mode-" + $mode] else [] end)
            )
        }
    '
}

emit_status

"$LEAFCTL" subscribe --json workspace focus mode | while IFS= read -r line; do
    if [[ -z "$line" ]]; then
        continue
    fi

    event_type="$(jq -r '.event // empty' <<<"$line" 2>/dev/null || true)"
    if [[ "$event_type" == "mode_changed" ]]; then
        new_mode="$(jq -r '.mode // "default"' <<<"$line" 2>/dev/null || true)"
        if [[ -n "$new_mode" ]]; then
            CURRENT_MODE="$new_mode"
        fi
    fi

    emit_status
done
