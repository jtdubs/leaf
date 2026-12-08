"""Lesson 1: Quasi-mode everyday tiling (chords, focus, swap, monocle)."""

from __future__ import annotations

from recorder import DemoSession


def record(session: DemoSession) -> None:
    ipc = session.ipc
    clip = session.clip("01-quasi-mode")

    session.spawn_pane("A")
    clip.capture(1.0, "Passthrough", "Default mode — keys go straight to your app")

    ipc.enter_mode("layout")
    session.spawn_pane("B")
    clip.capture(1.1, "Mod4 + Return", "Hold Mod4 (Quasi-Layout) and tap Return to open [B]")

    ipc.core("focus", direction="west")
    clip.capture(0.9, "Mod4 + h", "Focus west -> [A]")

    ipc.core("swap", target={"direction": "east"}, source=None)
    clip.capture(1.1, "Mod4 + L", "Swap [A] with its eastern neighbor [B]")

    ipc.core("set-layout", selection="toggle")
    clip.capture(1.2, "Mod4 + f", "Toggle Monocle layout (focused window fills workspace)")

    ipc.core("set-layout", selection="toggle")
    clip.capture(1.0, "Mod4 + f", "Return to tiled layout")

    ipc.enter_mode("default")
    clip.capture(1.1, "Release Mod4", "Back to Passthrough immediately on modifier release")

    clip.save()
