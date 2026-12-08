"""Resize mode: edge selection + directional push with active-edge highlight."""

from __future__ import annotations

from recorder import DemoSession


def record(session: DemoSession) -> None:
    ipc = session.ipc
    clip = session.clip("03-resize-mode")

    # Build H[A, V[B, C]] and focus A.
    session.spawn_pane("A")
    ipc.core("open-receptacle", direction="east")
    session.spawn_pane("B")
    ipc.core("open-receptacle", direction="south")
    session.spawn_pane("C")
    ipc.core("focus", direction="west")

    ipc.enter_mode("layout")
    clip.capture(1.0, "Layout Mode", "Cursor on [A] in H[A, V[B, C]]")

    ipc.enter_mode("resize")
    ipc.core("resize-auto-edge")
    clip.capture(1.2, "z", "Enter Resize mode — active East edge highlighted in cyan")

    for _ in range(3):
        ipc.core("resize-push-edge", direction="east", delta_px=55)
        clip.capture(0.45, "L", "Push East edge right", settle=0.14)

    for _ in range(2):
        ipc.core("resize-push-edge", direction="west", delta_px=55)
        clip.capture(0.45, "H", "Push East edge left", settle=0.14)

    ipc.core("resize-exit")
    ipc.enter_mode("layout")
    ipc.core("focus", direction="east")
    clip.capture(0.9, "Esc, l", "Focus [B]")

    ipc.enter_mode("resize")
    ipc.core("resize-select-edge", direction="south")
    clip.capture(1.2, "z, j", "Select South edge of [B]")

    for _ in range(3):
        ipc.core("resize-push-edge", direction="south", delta_px=45)
        clip.capture(0.45, "J", "Push South edge down", settle=0.14)

    ipc.core("resize-exit")
    ipc.enter_mode("default")
    clip.capture(1.2, "Esc, Esc", "Return to Passthrough")

    clip.save()
