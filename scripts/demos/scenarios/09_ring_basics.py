"""Lesson 9a: Building, toggling, rotating, and ejecting windows in the Ring."""

from __future__ import annotations

from recorder import DemoSession

NOTES_LINES = [
    "# Sprint Checklist",
    "  [x] Canonical alternating N-ary tree",
    "  [x] Global Ring overlay (orthogonal)",
    "  [ ] Write Lesson 9 book walkthrough",
    "  [ ] Record interactive slide decks",
    "",
    "Tip: Mod4 + - toggles the Ring anytime.",
]

CALC_LINES = [
    "> 3840 / 1.5",
    "  2560",
    "> 2160 / 1.5",
    "  1440",
    "> (2560 - 20) / 3",
    "  846.6667",
]


def record(session: DemoSession) -> None:
    ipc = session.ipc
    clip = session.clip("09-ring-basics")

    # Start on Workspace 1 with tiled [A | B] and a utility window [N] tiled on the right.
    session.spawn_pane("A")
    ipc.core("open-receptacle", direction="east")
    session.spawn_pane("B")
    ipc.core("open-receptacle", direction="east")
    session.spawn_pane("N", color="36", title="notes   scratch.md", lines=NOTES_LINES)

    ipc.enter_mode("layout")
    clip.capture(
        1.1,
        "Workspace 1",
        "Tiled [A | B | N] — cursor on utility window [N]",
    )

    # Stash [N] quietly into the Ring (ring-show-on-add defaults to #false).
    ipc.core("ring-toggle-window", target=None)
    clip.capture(
        1.2,
        "Shift + -",
        "Stash [N] into the Ring — hidden quietly, [A | B] expands",
    )

    # Toggle the Ring open.
    ipc.core("ring-toggle")
    clip.capture(
        1.3,
        "-",
        "Toggle Ring open — [N] floats centered above [A | B]",
    )

    # Hide the Ring, spawn a second utility [K], and stash it too.
    ipc.core("ring-toggle")
    ipc.core("open-receptacle", direction="east")
    session.spawn_pane("K", color="33", title="calc    qalc", lines=CALC_LINES)
    clip.capture(
        1.0,
        "a, Return",
        "Open a second utility [K] on Workspace 1",
    )

    ipc.core("ring-toggle-window", target=None)
    clip.capture(
        1.1,
        "Shift + -",
        "Stash [K] into the Ring — Ring now holds [N, K]",
    )

    # Rotate forward from hidden: automatically shows & focuses the Ring.
    ipc.core("ring-next")
    clip.capture(
        1.3,
        "]",
        "Rotate forward — auto-shows the Ring and cycles to [N]",
    )

    ipc.core("ring-next")
    clip.capture(
        1.3,
        "]",
        "Rotate forward again — cycles to [K] (at most one visible)",
    )

    # Eject [K] back into the active workspace's tiled tree.
    ipc.core("ring-toggle-window", target=None)
    clip.capture(
        1.3,
        "Shift + -",
        "Eject [K] back to the tiled tree — [K] focuses while [N] stays in the Ring",
    )

    # Hide the Ring and return to Passthrough.
    ipc.core("ring-toggle")
    ipc.enter_mode("default")
    clip.capture(
        1.2,
        "-, Esc",
        "Hide the Ring and return to Passthrough",
    )

    clip.save()
