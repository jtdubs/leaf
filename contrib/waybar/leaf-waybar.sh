#!/usr/bin/env bash
# Waybar custom-module script for the `leaf` Wayland compositor.
#
# Consumes `leafctl subscribe workspace focus mode` and emits single-line
# Waybar JSON objects (`text`, `tooltip`, `class`) reflecting:
#   - active / occupied workspaces (highlighting focused and visible ones)
#   - active workspace layout indicator (`tiled` / `monocle`)
#   - active keybinding mode badge when not in `default`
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
        ($workspaces | map(select(.focused or .monitor_id != null or .window_count > 0))) as $active
        | ($workspaces | map(select(.focused)) | first) as $focused
        | ($focused.layout // "tiled") as $layout
        | (
            $active
            | map(
                if .focused then "[" + .name + "]"
                elif .monitor_id != null then "(" + .name + ")"
                else .name
                end
            )
            | join(" ")
          ) as $ws_text
        | (if $layout == "monocle" then " [M]" else " [T]" end) as $layout_badge
        | (if $mode != "default" then " [" + $mode + "]" else "" end) as $mode_badge
        | {
            text: ($ws_text + $layout_badge + $mode_badge),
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

# Emit initial state immediately so Waybar renders before the first event arrives.
emit_status

# Stream workspace, focus, and mode events from `leaf` and update on each event.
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
