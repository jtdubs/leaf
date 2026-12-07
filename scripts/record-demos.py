#!/usr/bin/env python3
"""Hermetic, privacy-safe automated demo recorder for `leaf`.

Launches a nested `winit` instance of `leaf` inside an isolated temporary
environment (sanitized HOME/XDG dirs, synthetic terminal panes, no host
dotfiles/paths/username/hostname), drives interaction-model scenarios over
`$LEAF_SOCKET`, captures crisp frames via `grim` (`zwlr_screencopy_manager_v1`),
overlays keycap step captions, and encodes GitHub-ready H.264 `.mp4` clips.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any


DEMO_CONFIG_KDL = """\
general {
    focus-follows-mouse #false
    floating-modifier "Mod4"
    quasi-modifier "Mod4"
    quasi-mode "layout"
    automatic-scheme "longest-side"
    smart-borders #false
    smart-gaps #false
    inner-gap 6
    outer-gap 10
    background "#161920"
}

theme {
    border-width 3
    focused-border "#3B4252"
    focused-inactive-border "#232832"
    unfocused-border "#232832"
    preselect-color "#4C566A80"
    mark-border "#EBCB8B"
    resize-edge-color "#88C0D0"
    mode-layout-border "#81A1C1"
    mode-visual-border "#B48EAD"
    mode-resize-border "#D08770"
    mode-unfocused-border "#4C566A"
}

binds {}

mode "layout" {
    Escape { step-back-mode }
}

mode "visual" {
    Escape { step-back-mode }
}

mode "resize" {
    Escape { step-back-mode }
}
"""

FOOT_INI = """\
[main]
font=monospace:size=11
pad=16x14
dpi-aware=no

[cursor]
style=beam
blink=no

[scrollback]
lines=0

[colors]
background=1e222a
foreground=d8dee9
regular0=2e3440
regular1=bf616a
regular2=a3be8c
regular3=ebcb8b
regular4=81a1c1
regular5=b48ead
regular6=88c0d0
regular7=e5e9f0
bright0=4c566a
bright1=bf616a
bright2=a3be8c
bright3=ebcb8b
bright4=81a1c1
bright5=b48ead
bright6=88c0d0
bright7=eceff4
"""

WAYBAR_CSS = """\
* {
    font-family: monospace;
    font-size: 12px;
    border: none;
    border-radius: 0;
    min-height: 0;
}

window#waybar {
    background: #11141a;
    color: #d8dee9;
    border-bottom: 1px solid #2e3440;
}

#workspaces button {
    padding: 3px 10px;
    color: #616e88;
    background: transparent;
}

#workspaces button.active {
    color: #eceff4;
    background: #2e3440;
}

#custom-leaf {
    padding: 3px 12px;
    margin: 3px 8px;
    border-radius: 4px;
    font-weight: bold;
    background: #2e3440;
    color: #eceff4;
}

#custom-leaf.mode-layout {
    background: #81a1c1;
    color: #161920;
}

#custom-leaf.mode-visual {
    background: #b48ead;
    color: #161920;
}

#custom-leaf.mode-resize {
    background: #d08770;
    color: #161920;
}
"""

PANE_CONTENT: dict[str, tuple[str, str, list[str]]] = {
    "A": (
        "34",  # Nord frost blue
        "editor  src/tree_ops.rs",
        [
            "pub fn normalize_split(tree: &mut Tree, split: NodeId) {",
            "    // Flatten same-axis nested splits into canonical N-ary strips",
            "    let axis = tree.split_axis(split);",
            "    let mut merged = Vec::with_capacity(children.len());",
            "    for child in children {",
            "        if tree.split_axis_opt(child) == Some(axis) {",
            "            merged.extend(tree.take_children(child));",
            "        } else {",
            "            merged.push(child);",
            "        }",
            "    }",
            "    tree.set_children(split, merged);",
            "}",
        ],
    ),
    "B": (
        "32",  # Nord aurora green
        "tests   cargo test -p leaf-core",
        [
            "running 48 tests",
            "test invariants::no_orphan_nodes ... ok",
            "test invariants::canonical_alternating_axes ... ok",
            "test invariants::non_overlapping_partition ... ok",
            "test interaction::sticky_depth_navigation ... ok",
            "test interaction::visual_slice_receptacle ... ok",
            "test interaction::persistent_mark_cross_ws ... ok",
            "",
            "test result: ok. 48 passed; 0 failed; 0 ignored",
        ],
    ),
    "C": (
        "35",  # Nord aurora purple
        "shell   leafctl query tree",
        [
            "$ leafctl query tree",
            "workspace 1 (tiled)",
            "└─ Split(Horizontal)",
            "   ├─ Window [A]  src/tree_ops.rs",
            "   ├─ Window [B]  cargo test",
            "   └─ Window [C]  leafctl",
            "",
            "$ leafctl validate",
            "Configuration valid: config.kdl",
        ],
    ),
    "D": (
        "33",  # Nord aurora yellow
        "logs    leaf --backend drm",
        [
            "INFO leaf: initialized pure leaf-core state machine",
            "INFO leaf: explicit sync enabled (linux-drm-syncobj-v1)",
            "INFO leaf: output DP-1 3840x2160@60 scale=2.0",
            "INFO leaf: output eDP-1 2256x1504@60 scale=1.5",
            "INFO leaf: listening on wayland-1 (IPC ready)",
        ],
    ),
}


@dataclass
class FrameStep:
    image_path: Path
    duration: float
    keys: str
    caption: str


class LeafIpcClient:
    def __init__(self, socket_path: Path) -> None:
        self.socket_path = socket_path

    def request(self, payload: dict[str, Any]) -> dict[str, Any]:
        raw = (json.dumps(payload) + "\n").encode("utf-8")
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
            sock.settimeout(5.0)
            sock.connect(str(self.socket_path))
            sock.sendall(raw)
            buf = bytearray()
            while not buf.endswith(b"\n"):
                chunk = sock.recv(65536)
                if not chunk:
                    break
                buf.extend(chunk)
        if not buf:
            raise RuntimeError(f"empty IPC response for {payload}")
        resp = json.loads(buf.decode("utf-8"))
        if not resp.get("ok", False):
            raise RuntimeError(f"IPC error for {payload}: {resp.get('error')}")
        return resp

    def shell_action(self, kind: str, payload: dict[str, Any] | None = None) -> None:
        action: dict[str, Any] = {"kind": kind}
        if payload is not None:
            action["payload"] = payload
        self.request({"action": action})

    def core(self, action_name: str, **kwargs: Any) -> None:
        payload: dict[str, Any] = {"action": action_name, **kwargs}
        self.shell_action("core", payload)

    def enter_mode(self, name: str) -> None:
        self.shell_action("enter-mode", {"name": name})

    def step_back(self) -> None:
        self.shell_action("step-back-mode")

    def window_count(self) -> int:
        resp = self.request({"query": {"target": "windows"}})
        data = resp.get("data") or {}
        windows = data.get("value") or []
        return len(windows)


def require_tools() -> None:
    missing = [t for t in ("foot", "grim", "ffmpeg", "fc-match") if shutil.which(t) is None]
    if missing:
        raise SystemExit(f"error: missing required tools: {', '.join(missing)}")


def find_font(pattern: str) -> str:
    out = subprocess.check_output(
        ["fc-match", pattern, "--format=%{file}"],
        text=True,
    ).strip()
    if not out or not Path(out).exists():
        raise RuntimeError(f"could not resolve font for pattern {pattern!r}")
    return out


def locate_binaries(repo_root: Path, leaf_bin: Path | None, leafctl_bin: Path | None) -> tuple[Path, Path]:
    def pick(explicit: Path | None, name: str) -> Path:
        if explicit is not None:
            return explicit.resolve()
        for profile in ("release", "debug"):
            cand = repo_root / "target" / profile / name
            if cand.is_file() and os.access(cand, os.X_OK):
                return cand
        raise SystemExit(
            f"error: could not find `{name}` binary in target/{{release,debug}}/; "
            "run `cargo build --bin leaf --bin leafctl` first"
        )

    return pick(leaf_bin, "leaf"), pick(leafctl_bin, "leafctl")


def write_pane_script(path: Path) -> None:
    script = """#!/usr/bin/env bash
set -euo pipefail
KEY="${1:-A}"
COLOR="${2:-34}"
TITLE="${3:-pane}"
shift 3 || true

# Clear screen, hide cursor, render clean synthetic pane content.
printf '\\033[?25l\\033[2J\\033[H'
printf '\\033[1;%sm[%s]\\033[0m  \\033[1;37m%s\\033[0m\\n' "$COLOR" "$KEY" "$TITLE"
printf '\\033[38;5;238m──────────────────────\\033[0m\\n\\n'
for line in "$@"; do
    printf '  %s\\n' "$line"
done

# Stay alive until closed by the compositor.
exec sleep infinity
"""
    path.write_text(script, encoding="utf-8")
    path.chmod(0o755)


class DemoSession:
    def __init__(
        self,
        repo_root: Path,
        leaf_bin: Path,
        leafctl_bin: Path,
        out_dir: Path,
        use_waybar: bool,
    ) -> None:
        self.repo_root = repo_root
        self.leaf_bin = leaf_bin
        self.leafctl_bin = leafctl_bin
        self.out_dir = out_dir
        self.use_waybar = use_waybar and shutil.which("waybar") is not None and shutil.which("jq") is not None

        self.tmp = Path(tempfile.mkdtemp(prefix="leaf-demo-"))
        self.home_dir = self.tmp / "home"
        self.cfg_dir = self.tmp / "config"
        self.frames_dir = self.tmp / "frames"
        for d in (self.home_dir, self.cfg_dir, self.frames_dir):
            d.mkdir(parents=True, exist_ok=True)

        self.demo_kdl = self.cfg_dir / "demo.kdl"
        self.foot_ini = self.cfg_dir / "foot.ini"
        self.pane_sh = self.cfg_dir / "pane.sh"
        self.demo_kdl.write_text(DEMO_CONFIG_KDL, encoding="utf-8")
        self.foot_ini.write_text(FOOT_INI, encoding="utf-8")
        write_pane_script(self.pane_sh)

        self.mono_font = find_font("monospace:bold")
        self.sans_font = find_font("sans-serif")

        self.runtime_dir = Path(os.environ.get("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}"))
        self.leaf_proc: subprocess.Popen[str] | None = None
        self.waybar_proc: subprocess.Popen[str] | None = None
        self.child_procs: list[subprocess.Popen[Any]] = []
        self.nested_wayland_display: str = ""
        self.leaf_socket: Path | None = None
        self.ipc: LeafIpcClient | None = None
        self.frame_counter = 0

    def _sanitized_env(self, *, nested: bool) -> dict[str, str]:
        env: dict[str, str] = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": str(self.home_dir),
            "XDG_CONFIG_HOME": str(self.cfg_dir),
            "XDG_DATA_HOME": str(self.tmp / "data"),
            "XDG_CACHE_HOME": str(self.tmp / "cache"),
            "XDG_RUNTIME_DIR": str(self.runtime_dir),
            "HISTFILE": "/dev/null",
            "PS1": "$ ",
            "TERM": "xterm-256color",
            "LANG": "C.UTF-8",
        }
        if nested:
            env["WAYLAND_DISPLAY"] = self.nested_wayland_display
            if self.leaf_socket is not None:
                env["LEAF_SOCKET"] = str(self.leaf_socket)
            env["LEAFCTL"] = str(self.leafctl_bin)
        else:
            # Host session variables needed only to open the nested winit window.
            for key in ("WAYLAND_DISPLAY", "DISPLAY", "XAUTHORITY", "DBUS_SESSION_BUS_ADDRESS"):
                if key in os.environ:
                    env[key] = os.environ[key]
        return env

    def start(self) -> None:
        # When running inside a host `leaf` session, float the nested winit window
        # at a crisp 16:9 landscape size instead of tiling it into a narrow host column.
        host_leaf_sock = os.environ.get("LEAF_SOCKET")
        if host_leaf_sock and Path(host_leaf_sock).is_socket():
            subprocess.run(
                [
                    str(self.leafctl_bin),
                    "--socket",
                    host_leaf_sock,
                    "rule",
                    "add",
                    "--one-shot",
                    "--title",
                    r"^leaf \(",
                    "--floating",
                    "--size",
                    "1280x720",
                ],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                check=False,
            )

        before_socks = set(self.runtime_dir.glob("leaf-*.sock"))
        log_path = self.tmp / "leaf.log"
        log_file = log_path.open("w", encoding="utf-8")

        self.leaf_proc = subprocess.Popen(
            [
                str(self.leaf_bin),
                "--backend",
                "winit",
                "--config",
                str(self.demo_kdl),
                "--nested-mod",
                "alt",
            ],
            env=self._sanitized_env(nested=False),
            stdout=log_file,
            stderr=subprocess.STDOUT,
            text=True,
        )

        # Wait for the new `leaf-<wayland-N>.sock` to appear.
        deadline = time.monotonic() + 15.0
        while time.monotonic() < deadline:
            if self.leaf_proc.poll() is not None:
                log_file.close()
                raise RuntimeError(
                    f"leaf exited prematurely ({self.leaf_proc.returncode}):\n"
                    f"{log_path.read_text(encoding='utf-8', errors='replace')}"
                )
            current_socks = set(self.runtime_dir.glob("leaf-*.sock"))
            new_socks = sorted(current_socks - before_socks)
            if new_socks:
                sock = new_socks[0]
                self.leaf_socket = sock
                # Socket filename is `leaf-<WAYLAND_DISPLAY>.sock`.
                stem = sock.name.removeprefix("leaf-").removesuffix(".sock")
                self.nested_wayland_display = stem
                self.ipc = LeafIpcClient(sock)
                break
            time.sleep(0.1)

        if self.ipc is None:
            raise RuntimeError("timed out waiting for nested leaf IPC socket")

        # Verify IPC responds and winit has rendered its first frame.
        self.ipc.window_count()
        time.sleep(0.4)

        if self.use_waybar:
            self._start_waybar()

    def _start_waybar(self) -> None:
        waybar_cfg = self.cfg_dir / "waybar.jsonc"
        waybar_css = self.cfg_dir / "waybar.css"
        waybar_script = self.repo_root / "contrib" / "waybar" / "leaf-waybar.sh"

        cfg_obj = {
            "layer": "top",
            "position": "top",
            "height": 28,
            "modules-left": ["ext/workspaces"],
            "modules-right": ["custom/leaf"],
            "ext/workspaces": {
                "format": "{name}",
                "sort-by-name": True,
            },
            "custom/leaf": {
                "exec": str(waybar_script),
                "return-type": "json",
                "restart-interval": 2,
            },
        }
        waybar_cfg.write_text(json.dumps(cfg_obj, indent=2), encoding="utf-8")
        waybar_css.write_text(WAYBAR_CSS, encoding="utf-8")

        self.waybar_proc = subprocess.Popen(
            ["waybar", "-c", str(waybar_cfg), "-s", str(waybar_css)],
            env=self._sanitized_env(nested=True),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            text=True,
        )
        time.sleep(0.5)

    def spawn_pane(self, label: str) -> None:
        assert self.ipc is not None
        before = self.ipc.window_count()
        color, title, lines = PANE_CONTENT[label]
        cmd = [
            "foot",
            "-c",
            str(self.foot_ini),
            "-T",
            f"pane-{label}",
            str(self.pane_sh),
            label,
            color,
            title,
            *lines,
        ]
        proc = subprocess.Popen(
            cmd,
            env=self._sanitized_env(nested=True),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        self.child_procs.append(proc)

        deadline = time.monotonic() + 8.0
        while time.monotonic() < deadline:
            if self.ipc.window_count() > before:
                time.sleep(0.18)
                return
            time.sleep(0.05)
        raise RuntimeError(f"timed out waiting for pane {label!r} to map")

    def reset_workspace(self) -> None:
        assert self.ipc is not None
        # Return to passthrough, clear mark/receptacles, close all panes.
        self.ipc.enter_mode("default")
        self.ipc.core("clear-mark")
        self.ipc.core("kill-receptacles")
        for proc in self.child_procs:
            if proc.poll() is None:
                proc.terminate()
        for proc in self.child_procs:
            try:
                proc.wait(timeout=2.0)
            except subprocess.TimeoutExpired:
                proc.kill()
        self.child_procs.clear()

        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            if self.ipc.window_count() == 0:
                break
            time.sleep(0.05)
        time.sleep(0.15)

    def capture(self, steps: list[FrameStep], duration: float, keys: str, caption: str, settle: float = 0.22) -> Path:
        time.sleep(settle)
        self.frame_counter += 1
        raw_png = self.frames_dir / f"raw_{self.frame_counter:04d}.png"
        subprocess.run(
            ["grim", str(raw_png)],
            env=self._sanitized_env(nested=True),
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        steps.append(FrameStep(image_path=raw_png, duration=duration, keys=keys, caption=caption))
        return raw_png

    def _overlay_caption(self, step: FrameStep, idx: int) -> Path:
        out_png = self.frames_dir / f"cap_{idx:04d}.png"
        keys_txt = self.frames_dir / f"keys_{idx:04d}.txt"
        cap_txt = self.frames_dir / f"cap_{idx:04d}.txt"
        keys_txt.write_text(step.keys, encoding="utf-8")
        cap_txt.write_text(step.caption, encoding="utf-8")

        # Append a 56px footer bar below the compositor frame so bottom borders stay intact.
        vf = (
            "pad=iw:ih+56:0:0:color=0x11141aff,"
            "drawbox=x=0:y=ih-56:w=iw:h=1:color=0x3b4252ff:t=fill,"
            f"drawtext=fontfile='{self.mono_font}':textfile='{keys_txt}':expansion=none:"
            "fontcolor=0xebcb8b:fontsize=18:x=24:y=h-37,"
            f"drawtext=fontfile='{self.sans_font}':textfile='{cap_txt}':expansion=none:"
            "fontcolor=0xeceff4:fontsize=17:x=220:y=h-37"
        )
        subprocess.run(
            [
                "ffmpeg",
                "-y",
                "-loglevel",
                "error",
                "-i",
                str(step.image_path),
                "-vf",
                vf,
                str(out_png),
            ],
            check=True,
        )
        return out_png

    def encode_clip(self, name: str, steps: list[FrameStep]) -> Path:
        self.out_dir.mkdir(parents=True, exist_ok=True)
        out_mp4 = self.out_dir / f"{name}.mp4"
        concat_file = self.frames_dir / f"{name}_concat.txt"

        lines: list[str] = []
        captioned: list[Path] = []
        for idx, step in enumerate(steps, start=1):
            cap_png = self._overlay_caption(step, idx)
            captioned.append(cap_png)
            lines.append(f"file '{cap_png}'")
            lines.append(f"duration {step.duration:.2f}")
        # ffmpeg concat demuxer requires repeating the final image without duration.
        if captioned:
            lines.append(f"file '{captioned[-1]}'")
        concat_file.write_text("\n".join(lines) + "\n", encoding="utf-8")

        subprocess.run(
            [
                "ffmpeg",
                "-y",
                "-loglevel",
                "error",
                "-f",
                "concat",
                "-safe",
                "0",
                "-i",
                str(concat_file),
                "-vf",
                "fps=30,scale=trunc(iw/2)*2:trunc(ih/2)*2",
                "-c:v",
                "libx264",
                "-preset",
                "medium",
                "-crf",
                "18",
                "-pix_fmt",
                "yuv420p",
                "-movflags",
                "+faststart",
                str(out_mp4),
            ],
            check=True,
        )
        return out_mp4

    def close(self) -> None:
        try:
            if self.ipc is not None and self.leaf_proc is not None and self.leaf_proc.poll() is None:
                try:
                    self.ipc.shell_action("exit")
                except Exception:
                    pass
        finally:
            for proc in self.child_procs:
                if proc.poll() is None:
                    proc.kill()
            if self.waybar_proc is not None and self.waybar_proc.poll() is None:
                self.waybar_proc.terminate()
                try:
                    self.waybar_proc.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    self.waybar_proc.kill()
            if self.leaf_proc is not None and self.leaf_proc.poll() is None:
                try:
                    self.leaf_proc.wait(timeout=3.0)
                except subprocess.TimeoutExpired:
                    self.leaf_proc.send_signal(signal.SIGTERM)
                    try:
                        self.leaf_proc.wait(timeout=2.0)
                    except subprocess.TimeoutExpired:
                        self.leaf_proc.kill()
            shutil.rmtree(self.tmp, ignore_errors=True)


def scenario_receptacles(session: DemoSession) -> list[FrameStep]:
    """Layout mode, receptacles, and canonical alternating N-ary strip normalization."""
    assert session.ipc is not None
    ipc = session.ipc
    steps: list[FrameStep] = []

    session.spawn_pane("A")
    session.capture(steps, 1.0, "Passthrough", "Default mode — single tiled window [A]")

    ipc.enter_mode("layout")
    session.capture(steps, 1.1, "Mod4 + Esc", "Latch Layout mode (always-visible blue mode border)")

    ipc.core("open-receptacle", direction="east")
    session.capture(steps, 1.2, "a", "Open East receptacle (empty structural slot)")

    session.spawn_pane("B")
    session.capture(steps, 1.1, "Return", "Launch terminal [B] directly into focused receptacle")

    ipc.core("open-receptacle", direction="east")
    session.capture(steps, 1.3, "a", "Canonical N-ary strip — automatically normalizes to 33% / 33% / 33%")

    session.spawn_pane("C")
    session.capture(steps, 1.1, "Return", "Launch terminal [C] into 3rd column")

    ipc.core("open-receptacle", direction="south")
    session.capture(steps, 1.2, "o", "Open South receptacle below [C]")

    session.spawn_pane("D")
    session.capture(steps, 1.2, "Return", "Launch terminal [D] into South receptacle")

    ipc.enter_mode("default")
    session.capture(steps, 1.3, "Esc", "Return to Passthrough mode")
    return steps


def scenario_visual_mark_move(session: DemoSession) -> tuple[list[FrameStep], Path | None]:
    """README flagship workflow: Mark A -> Visual select [B, C] -> North receptacle -> Move A."""
    assert session.ipc is not None
    ipc = session.ipc
    steps: list[FrameStep] = []
    preview_raw: Path | None = None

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
    session.capture(steps, 1.1, "Layout Mode", "4-column strip H[A, B, C, D] — cursor on [A]")

    ipc.core("toggle-mark")
    session.capture(steps, 1.2, "Space", "Drop persistent Mark on [A] (gold border)")

    ipc.core("focus", direction="east")
    session.capture(steps, 0.9, "l", "Move cursor east to [B]")

    ipc.enter_mode("visual")
    ipc.core("visual-start")
    session.capture(steps, 1.0, "v", "Enter Visual mode — anchor slice on [B]")

    ipc.core("visual-move", direction="east")
    preview_raw = session.capture(
        steps, 1.4, "l", "Extend Visual slice to contiguous siblings [B, C]"
    )

    ipc.core("visual-exit")
    ipc.enter_mode("layout")
    ipc.core("open-receptacle", direction="north")
    session.capture(steps, 1.3, "O", "Open North receptacle wrapping [B, C]")

    ipc.core("move-mark-to-focused")
    session.capture(steps, 1.5, "m", "Move marked [A] into receptacle -> H[V[A, H[B, C]], D]")

    ipc.enter_mode("default")
    session.capture(steps, 1.2, "Esc", "Return to Passthrough")
    return steps, preview_raw


def scenario_resize_mode(session: DemoSession) -> list[FrameStep]:
    """Resize mode: edge selection + directional push with active-edge highlight."""
    assert session.ipc is not None
    ipc = session.ipc
    steps: list[FrameStep] = []

    # Build H[A, V[B, C]] and focus A.
    session.spawn_pane("A")
    ipc.core("open-receptacle", direction="east")
    session.spawn_pane("B")
    ipc.core("open-receptacle", direction="south")
    session.spawn_pane("C")
    ipc.core("focus", direction="west")

    ipc.enter_mode("layout")
    session.capture(steps, 1.0, "Layout Mode", "Cursor on [A] in H[A, V[B, C]]")

    ipc.enter_mode("resize")
    ipc.core("resize-auto-edge")
    session.capture(steps, 1.2, "z", "Enter Resize mode — active East edge highlighted in cyan")

    for _ in range(3):
        ipc.core("resize-push-edge", direction="east", delta_px=55)
        session.capture(steps, 0.45, "L", "Push East edge right", settle=0.14)

    for _ in range(2):
        ipc.core("resize-push-edge", direction="west", delta_px=55)
        session.capture(steps, 0.45, "H", "Push East edge left", settle=0.14)

    ipc.core("resize-exit")
    ipc.enter_mode("layout")
    ipc.core("focus", direction="east")
    session.capture(steps, 0.9, "Esc, l", "Focus [B]")

    ipc.enter_mode("resize")
    ipc.core("resize-select-edge", direction="south")
    session.capture(steps, 1.2, "z, j", "Select South edge of [B]")

    for _ in range(3):
        ipc.core("resize-push-edge", direction="south", delta_px=45)
        session.capture(steps, 0.45, "J", "Push South edge down", settle=0.14)

    ipc.core("resize-exit")
    ipc.enter_mode("default")
    session.capture(steps, 1.2, "Esc, Esc", "Return to Passthrough")
    return steps


def scenario_subtree_mark_swap(session: DemoSession) -> list[FrameStep]:
    """Sticky-depth parent selection, subtree Mark, Swap, Rotate, and Equalize."""
    assert session.ipc is not None
    ipc = session.ipc
    steps: list[FrameStep] = []

    # Build H[V[A, B], C] and focus A.
    session.spawn_pane("A")
    ipc.core("open-receptacle", direction="east")
    session.spawn_pane("C")
    ipc.core("focus", direction="west")
    ipc.core("open-receptacle", direction="south")
    session.spawn_pane("B")
    ipc.core("focus", direction="north")

    ipc.enter_mode("layout")
    session.capture(steps, 1.0, "Layout Mode", "Cursor on [A] inside V[A, B]")

    ipc.core("focus", direction="parent")
    session.capture(steps, 1.2, "u", "Step up to parent Split V[A, B] (elevated subtree selection)")

    ipc.core("toggle-mark")
    session.capture(steps, 1.2, "Space", "Mark entire V[A, B] subtree")

    ipc.core("focus", direction="east")
    session.capture(steps, 1.0, "l", "Navigate east to [C]")

    ipc.core("swap-with-mark")
    session.capture(steps, 1.3, "s", "Swap [C] <-> marked V[A, B] in place")

    ipc.core("focus", direction="east")
    ipc.core("focus", direction="parent")
    session.capture(steps, 1.0, "l, u", "Select V[A, B] subtree")

    ipc.core("rotate", angle="90", target=None)
    session.capture(steps, 1.3, "/", "Rotate 90 deg -> flattens canonically into H[C, A, B]")

    ipc.core("equalize", target=None)
    session.capture(steps, 1.2, "=", "Equalize weights across strip (33% / 33% / 33%)")

    ipc.enter_mode("default")
    session.capture(steps, 1.2, "Esc", "Return to Passthrough")
    return steps


def main() -> int:
    parser = argparse.ArgumentParser(description="Record hermetic interaction-model demo clips for leaf.")
    parser.add_argument(
        "--out-dir",
        type=Path,
        default=Path("target/demos"),
        help="Directory to write generated .mp4 clips and preview PNG (default: target/demos)",
    )
    parser.add_argument("--leaf-bin", type=Path, default=None, help="Explicit path to leaf binary")
    parser.add_argument("--leafctl-bin", type=Path, default=None, help="Explicit path to leafctl binary")
    parser.add_argument("--no-waybar", action="store_true", help="Do not launch minimal waybar inside demo")
    parser.add_argument(
        "--only",
        choices=["receptacles", "visual", "resize", "subtree"],
        default=None,
        help="Record only a single scenario",
    )
    args = parser.parse_args()

    require_tools()
    repo_root = Path(__file__).resolve().parent.parent
    leaf_bin, leafctl_bin = locate_binaries(repo_root, args.leaf_bin, args.leafctl_bin)
    out_dir = args.out_dir if args.out_dir.is_absolute() else (repo_root / args.out_dir)

    session = DemoSession(
        repo_root=repo_root,
        leaf_bin=leaf_bin,
        leafctl_bin=leafctl_bin,
        out_dir=out_dir,
        use_waybar=not args.no_waybar,
    )

    try:
        print(f"Starting hermetic nested leaf ({leaf_bin})...")
        session.start()
        print(f"Connected: WAYLAND_DISPLAY={session.nested_wayland_display} LEAF_SOCKET={session.leaf_socket}")

        if args.only in (None, "receptacles"):
            print("Recording 01-receptacles...")
            session.reset_workspace()
            steps = scenario_receptacles(session)
            mp4 = session.encode_clip("01-receptacles", steps)
            print(f"  -> {mp4} ({mp4.stat().st_size // 1024} KiB)")

        if args.only in (None, "visual"):
            print("Recording 02-visual-mark-move...")
            session.reset_workspace()
            steps, preview_raw = scenario_visual_mark_move(session)
            mp4 = session.encode_clip("02-visual-mark-move", steps)
            print(f"  -> {mp4} ({mp4.stat().st_size // 1024} KiB)")
            if preview_raw is not None:
                preview_png = out_dir / "preview-visual-mark.png"
                shutil.copyfile(preview_raw, preview_png)
                print(f"  -> {preview_png} ({preview_png.stat().st_size // 1024} KiB)")

        if args.only in (None, "resize"):
            print("Recording 03-resize-mode...")
            session.reset_workspace()
            steps = scenario_resize_mode(session)
            mp4 = session.encode_clip("03-resize-mode", steps)
            print(f"  -> {mp4} ({mp4.stat().st_size // 1024} KiB)")

        if args.only in (None, "subtree"):
            print("Recording 04-subtree-mark-swap...")
            session.reset_workspace()
            steps = scenario_subtree_mark_swap(session)
            mp4 = session.encode_clip("04-subtree-mark-swap", steps)
            print(f"  -> {mp4} ({mp4.stat().st_size // 1024} KiB)")

        print(f"All demo clips written to {out_dir}")
        return 0
    finally:
        session.close()


if __name__ == "__main__":
    sys.exit(main())
