"""Lesson 9b: The Ring is orthogonal to workspaces and floats above fullscreen."""

from __future__ import annotations

from recorder import DemoSession

NOTES_LINES = [
    "# Release Notes Draft",
    "  - Global Ring overlay (orthogonal to workspaces)",
    "  - Persists across workspace switches",
    "  - Floats cleanly above fullscreen windows",
    "  - Multi-monitor summon with Mod4 + -",
]


def record(session: DemoSession) -> None:
    ipc = session.ipc
    clip = session.clip("09-ring-orthogonal")

    # Prepare Workspace 2 with [C] tiled.
    ipc.core("focus-workspace", name="2")
    session.spawn_pane("C")

    # Return to Workspace 1 with [A | B] tiled and [N] stashed & visible in the Ring.
    ipc.core("focus-workspace", name="1")
    session.spawn_pane("A")
    ipc.core("open-receptacle", direction="east")
    session.spawn_pane("B")
    ipc.core("open-receptacle", direction="east")
    session.spawn_pane("N", color="36", title="notes   release.md", lines=NOTES_LINES)
    ipc.core("ring-toggle-window", target=None)
    ipc.core("ring-toggle")

    ipc.enter_mode("layout")
    clip.capture(
        1.2,
        "Workspace 1",
        "Ring window [N] open above [A | B] on Workspace 1",
    )

    # Switch to Workspace 2: Ring stays visible and focused.
    ipc.core("focus-workspace", name="2")
    clip.capture(
        1.4,
        "2",
        "Switch to Workspace 2 — [N] stays visible & focused over [C]",
    )

    # Hide Ring, then fullscreen [C].
    ipc.core("ring-toggle")
    clip.capture(
        1.0,
        "-",
        "Hide the Ring — focus returns to [C] on Workspace 2",
    )

    ipc.core("toggle-fullscreen", target=None)
    clip.capture(
        1.2,
        "F11",
        "Fullscreen [C] — covers the entire monitor above the bar",
    )

    # Summon the Ring right over fullscreen [C]!
    ipc.core("ring-toggle")
    clip.capture(
        1.5,
        "-",
        "Summon the Ring — [N] floats cleanly above fullscreen [C]",
    )

    # Hide the Ring again — still in uninterrupted fullscreen.
    ipc.core("ring-toggle")
    ipc.enter_mode("default")
    clip.capture(
        1.2,
        "-, Esc",
        "Hide the Ring — back to uninterrupted fullscreen [C]",
    )

    # Restore clean state on Workspace 1.
    ipc.core("toggle-fullscreen", target=None)
    ipc.core("focus-workspace", name="1")

    clip.save()
