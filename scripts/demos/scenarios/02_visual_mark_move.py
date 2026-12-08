"""README flagship workflow: Mark A -> Visual select [B, C] -> North receptacle -> Move A."""

from __future__ import annotations

from recorder import DemoSession


def record(session: DemoSession) -> None:
    ipc = session.ipc
    clip = session.clip("02-visual-mark-move")

    # Build a clean 4-column N-ary strip H[A, B, C, D] and focus A.
    session.spawn_pane("A")
    ipc.core("open-receptacle", direction="east")
    session.spawn_pane("B")
    ipc.core("open-receptacle", direction="east")
    session.spawn_pane("C")
    ipc.core("open-receptacle", direction="east")
    session.spawn_pane("D")
    ipc.core("focus", direction="west")
    ipc.core("focus", direction="west")
    ipc.core("focus", direction="west")

    ipc.enter_mode("layout")
    clip.capture(1.1, "Layout Mode", "4-column strip H[A, B, C, D] — cursor on [A]")

    ipc.core("toggle-mark")
    clip.capture(1.2, "Space", "Drop persistent Mark on [A] (gold border)")

    ipc.core("focus", direction="east")
    clip.capture(0.9, "l", "Move cursor east to [B]")

    ipc.enter_mode("visual")
    ipc.core("visual-start")
    clip.capture(1.0, "v", "Enter Visual mode — anchor slice on [B]")

    ipc.core("visual-move", direction="east")
    clip.capture(1.4, "l", "Extend Visual slice to contiguous siblings [B, C]")
    clip.save_snapshot("preview-visual-mark.png")

    ipc.core("visual-exit")
    ipc.enter_mode("layout")
    ipc.core("open-receptacle", direction="north")
    clip.capture(1.3, "O", "Open North receptacle wrapping [B, C]")

    ipc.core("move-mark-to-focused")
    clip.capture(1.5, "m", "Move marked [A] into receptacle -> H[V[A, H[B, C]], D]")

    ipc.enter_mode("default")
    clip.capture(1.2, "Esc", "Return to Passthrough")

    clip.save()
