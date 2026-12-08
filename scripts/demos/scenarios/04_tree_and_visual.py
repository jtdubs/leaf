"""Lesson 4: Sticky-depth tree navigation (u/d) and Visual slice selection (v)."""

from __future__ import annotations

from recorder import DemoSession


def record(session: DemoSession) -> None:
    ipc = session.ipc
    clip = session.clip("04-tree-and-visual")

    # Build 4-column strip H[A, B, C, D] and focus B.
    session.spawn_pane("A")
    ipc.core("open-receptacle", direction="east")
    session.spawn_pane("B")
    ipc.core("open-receptacle", direction="east")
    session.spawn_pane("C")
    ipc.core("open-receptacle", direction="east")
    session.spawn_pane("D")
    ipc.core("focus", direction="west")
    ipc.core("focus", direction="west")

    ipc.enter_mode("layout")
    clip.capture(1.1, "Layout Mode", "4-column strip H[A, B, C, D] — cursor on [B]")

    ipc.enter_mode("visual")
    ipc.core("visual-start")
    clip.capture(1.0, "v", "Enter Visual mode (purple border) — anchor on [B]")

    ipc.core("visual-move", direction="east")
    clip.capture(1.3, "l", "Extend Visual slice to contiguous siblings [B, C]")

    ipc.core("rotate", angle="90", target=None)
    ipc.core("visual-exit")
    ipc.enter_mode("layout")
    clip.capture(1.3, "/", "Rotate slice 90 deg -> H[A, V[B, C], D]")

    ipc.core("focus", direction="west")
    clip.capture(1.0, "h", "Sticky-depth nav: step west to [A] at depth 1")

    ipc.core("focus", direction="east")
    clip.capture(1.2, "l", "Step east -> symmetrically selects V[B, C] (not just [B])")

    ipc.core("focus", direction="child")
    clip.capture(1.0, "d", "Step down into MRU child leaf")

    ipc.enter_mode("default")
    clip.capture(1.1, "Esc", "Return to Passthrough")

    clip.save()
