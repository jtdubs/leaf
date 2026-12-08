"""Lesson 7: Workspaces, sending windows across workspaces, floating, and Monocle."""

from __future__ import annotations

from recorder import DemoSession


def record(session: DemoSession) -> None:
    ipc = session.ipc
    clip = session.clip("08-workspaces")

    # Build [A | B] on workspace 1.
    session.spawn_pane("A")
    ipc.core("open-receptacle", direction="east")
    session.spawn_pane("B")

    ipc.enter_mode("layout")
    clip.capture(1.0, "Workspace 1", "Two tiled windows [A | B] on Workspace 1")

    ipc.core("move-to-workspace", name="2", target=None)
    clip.capture(1.1, "Shift + 2", "Send [B] to Workspace 2 — [A] expands on Workspace 1")

    ipc.core("focus-workspace", name="2")
    clip.capture(1.1, "2", "Switch to Workspace 2 — [B] is waiting here")

    ipc.core("open-receptacle", direction="east")
    session.spawn_pane("C")
    clip.capture(1.0, "a, Return", "Open [C] alongside [B] on Workspace 2")

    ipc.core("toggle-floating", target=None)
    clip.capture(1.2, "T", "Toggle [C] onto the independent floating layer")

    ipc.core("toggle-floating", target=None)
    clip.capture(1.0, "T", "Return [C] to the tiled tree")

    ipc.core("set-layout", selection="toggle")
    clip.capture(1.2, "f", "Toggle Monocle layout on Workspace 2")

    ipc.core("focus-workspace", name="1")
    ipc.enter_mode("default")
    clip.capture(1.2, "1, Esc", "Switch back to Workspace 1 in Passthrough")

    clip.save()
