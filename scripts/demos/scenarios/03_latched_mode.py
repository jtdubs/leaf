"""Lesson 3: Latching Layout mode for hands-free navigation and slot editing."""

from __future__ import annotations

from recorder import DemoSession


def record(session: DemoSession) -> None:
    ipc = session.ipc
    clip = session.clip("03-latched-mode")

    session.spawn_pane("A")
    ipc.core("open-receptacle", direction="east")
    session.spawn_pane("B")
    ipc.core("focus", direction="west")
    clip.capture(1.0, "Passthrough", "Two tiled windows [A | B] in Passthrough")

    ipc.enter_mode("layout")
    clip.capture(1.2, "Mod4 + Esc", "Latch Layout mode — modifier-free with always-visible borders")

    ipc.core("focus", direction="east")
    clip.capture(0.9, "l", "Navigate east to [B] (no modifier held)")

    ipc.core("open-receptacle", direction="south")
    clip.capture(1.1, "o", "Open South receptacle below [B]")

    ipc.core("close", target=None)
    clip.capture(1.0, "x", "Close empty receptacle cleanly")

    ipc.core("focus", direction="west")
    clip.capture(0.9, "h", "Navigate west back to [A]")

    ipc.enter_mode("default")
    clip.capture(1.2, "Esc", "Step back to Passthrough")

    clip.save()
