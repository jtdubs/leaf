"""Lesson 5b: Subtree selection (u), Mark, Swap (s), Rotate (/), and Equalize (=)."""

from __future__ import annotations

from recorder import DemoSession


def record(session: DemoSession) -> None:
    ipc = session.ipc
    clip = session.clip("06-subtree-swap")

    # Build H[V[A, B], C] and focus A.
    session.spawn_pane("A")
    ipc.core("open-receptacle", direction="east")
    session.spawn_pane("C")
    ipc.core("focus", direction="west")
    ipc.core("open-receptacle", direction="south")
    session.spawn_pane("B")
    ipc.core("focus", direction="north")

    ipc.enter_mode("layout")
    clip.capture(1.0, "Layout Mode", "Cursor on [A] inside V[A, B]")

    ipc.core("focus", direction="parent")
    clip.capture(1.2, "u", "Step up to parent Split V[A, B] (elevated subtree selection)")

    ipc.core("toggle-mark")
    clip.capture(1.2, "Space", "Mark entire V[A, B] subtree")

    ipc.core("focus", direction="east")
    clip.capture(1.0, "l", "Navigate east to [C]")

    ipc.core("swap-with-mark")
    clip.capture(1.3, "s", "Swap [C] <-> marked V[A, B] in place")

    ipc.core("focus", direction="east")
    ipc.core("focus", direction="parent")
    clip.capture(1.0, "l, u", "Select V[A, B] subtree")

    ipc.core("rotate", angle="90", target=None)
    clip.capture(1.3, "/", "Rotate 90 deg -> flattens canonically into H[C, A, B]")

    ipc.core("equalize", target=None)
    clip.capture(1.2, "=", "Equalize weights across strip (33% / 33% / 33%)")

    ipc.enter_mode("default")
    clip.capture(1.2, "Esc", "Return to Passthrough")

    clip.save()
