"""Lesson 2: Receptacles and canonical alternating N-ary strip normalization."""

from __future__ import annotations

from recorder import DemoSession


def record(session: DemoSession) -> None:
    ipc = session.ipc
    clip = session.clip("02-receptacles")

    session.spawn_pane("A")
    clip.capture(1.0, "Passthrough", "Single tiled window [A]")

    ipc.enter_mode("layout")
    clip.capture(1.0, "Mod4 + Esc", "Latch Layout mode (blue mode border)")

    ipc.core("open-receptacle", direction="east")
    clip.capture(1.1, "a", "Open East receptacle (empty structural slot)")

    session.spawn_pane("B")
    clip.capture(1.0, "Return", "Launch [B] directly into focused receptacle")

    ipc.core("open-receptacle", direction="east")
    clip.capture(1.3, "a", "Canonical N-ary strip — automatically normalizes to 33% / 33% / 33%")

    session.spawn_pane("C")
    clip.capture(1.0, "Return", "Launch [C] into 3rd column")

    ipc.core("open-receptacle", direction="south")
    clip.capture(1.1, "o", "Open South receptacle below [C]")

    session.spawn_pane("D")
    clip.capture(1.1, "Return", "Launch [D] into South receptacle -> H[A, B, V[C, D]]")

    ipc.enter_mode("default")
    clip.capture(1.2, "Esc", "Return to Passthrough")

    clip.save()
