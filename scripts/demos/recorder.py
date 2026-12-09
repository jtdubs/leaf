"""Reusable hermetic demo recording harness for `leaf`.

Launches a nested `winit` instance of `leaf` inside an isolated temporary
environment (sanitized HOME/XDG dirs, synthetic terminal panes, optional
minimal `waybar`, zero host dotfiles/paths/username/hostname), exposes a
synchronous NDJSON IPC client (`LeafIpcClient`), and provides a `ClipRecorder`
that captures `grim` frames, appends a keycap/caption footer, and encodes
GitHub-compatible H.264 `.mp4` clips.
"""

from __future__ import annotations

import json
import os
import shutil
import signal
import socket
import subprocess
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any


DEFAULT_DEMO_CONFIG_KDL = """\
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
    default-floating-size width=700 height=420
}

theme {
    border-width 3
    focused-border "#3B4252"
    focused-inactive-border "#232832"
    unfocused-border "#232832"
    drop-preview-color "#4C566A80"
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

PANE_PRESETS: dict[str, tuple[str, str, list[str]]] = {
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
    """Minimal synchronous NDJSON Unix-socket client for `$LEAF_SOCKET`."""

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


def locate_binaries(
    repo_root: Path,
    leaf_bin: Path | None = None,
    leafctl_bin: Path | None = None,
) -> tuple[Path, Path]:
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


def _write_pane_script(path: Path) -> None:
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


class ClipRecorder:
    """Collects captioned frames for a single scenario and encodes the output clip."""

    def __init__(self, session: DemoSession, name: str) -> None:
        self.session = session
        self.name = name
        self.steps: list[FrameStep] = []

    def capture(self, duration: float, keys: str, caption: str, *, settle: float = 0.22) -> Path:
        raw_png = self.session.capture_raw(settle=settle)
        self.steps.append(FrameStep(image_path=raw_png, duration=duration, keys=keys, caption=caption))
        return raw_png

    def save_snapshot(self, filename: str, *, frame: Path | None = None) -> Path:
        """Copy the most recently captured raw frame (or `frame`) into `out_dir/filename`."""
        src = frame if frame is not None else self.steps[-1].image_path
        self.session.out_dir.mkdir(parents=True, exist_ok=True)
        dst = self.session.out_dir / filename
        shutil.copyfile(src, dst)
        print(f"  -> {dst} ({dst.stat().st_size // 1024} KiB)")
        return dst

    def save(self) -> Path:
        slides_dir = self.session.encode_slides(self.name, self.steps)
        total_kib = sum(p.stat().st_size for p in slides_dir.iterdir() if p.is_file()) // 1024
        print(f"  -> {slides_dir}/ ({len(self.steps)} steps, {total_kib} KiB)")
        if self.session.emit_mp4:
            out_mp4 = self.session.encode_clip(self.name, self.steps)
            print(f"  -> {out_mp4} ({out_mp4.stat().st_size // 1024} KiB)")
        return slides_dir


class DemoSession:
    """Hermetic nested `leaf` session shared across one or more demo scenarios."""

    def __init__(
        self,
        repo_root: Path,
        leaf_bin: Path,
        leafctl_bin: Path,
        out_dir: Path,
        *,
        use_waybar: bool = True,
        size: str = "1280x720",
        config_kdl: str = DEFAULT_DEMO_CONFIG_KDL,
        emit_mp4: bool = False,
    ) -> None:
        self.repo_root = repo_root
        self.leaf_bin = leaf_bin
        self.leafctl_bin = leafctl_bin
        self.out_dir = out_dir
        self.size = size
        self.emit_mp4 = emit_mp4
        self.use_waybar = (
            use_waybar
            and shutil.which("waybar") is not None
            and shutil.which("jq") is not None
        )

        self.tmp = Path(tempfile.mkdtemp(prefix="leaf-demo-"))
        self.home_dir = self.tmp / "home"
        self.cfg_dir = self.tmp / "config"
        self.frames_dir = self.tmp / "frames"
        for d in (self.home_dir, self.cfg_dir, self.frames_dir):
            d.mkdir(parents=True, exist_ok=True)

        self.demo_kdl = self.cfg_dir / "demo.kdl"
        self.foot_ini = self.cfg_dir / "foot.ini"
        self.pane_sh = self.cfg_dir / "pane.sh"
        self.demo_kdl.write_text(config_kdl, encoding="utf-8")
        self.foot_ini.write_text(FOOT_INI, encoding="utf-8")
        _write_pane_script(self.pane_sh)

        self.mono_font = find_font("monospace:bold")
        self.sans_font = find_font("sans-serif")

        self.runtime_dir = Path(os.environ.get("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}"))
        self.leaf_proc: subprocess.Popen[str] | None = None
        self.waybar_proc: subprocess.Popen[str] | None = None
        self.child_procs: list[subprocess.Popen[Any]] = []
        self.nested_wayland_display: str = ""
        self.leaf_socket: Path | None = None
        self._ipc: LeafIpcClient | None = None
        self.frame_counter = 0

    @property
    def ipc(self) -> LeafIpcClient:
        if self._ipc is None:
            raise RuntimeError("DemoSession has not been started")
        return self._ipc

    def clip(self, name: str) -> ClipRecorder:
        return ClipRecorder(self, name)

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
            for key in ("WAYLAND_DISPLAY", "DISPLAY", "XAUTHORITY", "DBUS_SESSION_BUS_ADDRESS"):
                if key in os.environ:
                    env[key] = os.environ[key]
        return env

    def start(self) -> None:
        # When running inside a host `leaf` session, float the nested winit window
        # at a crisp widescreen size instead of tiling it into a narrow host column.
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
                    self.size,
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
                stem = sock.name.removeprefix("leaf-").removesuffix(".sock")
                self.nested_wayland_display = stem
                self._ipc = LeafIpcClient(sock)
                break
            time.sleep(0.1)

        if self._ipc is None:
            raise RuntimeError("timed out waiting for nested leaf IPC socket")

        self._ipc.window_count()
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

    def spawn_pane(
        self,
        label: str,
        *,
        color: str | None = None,
        title: str | None = None,
        lines: list[str] | None = None,
    ) -> None:
        before = self.ipc.window_count()
        preset_color, preset_title, preset_lines = PANE_PRESETS.get(
            label, ("36", f"pane {label}", [f"Synthetic demo pane [{label}]"])
        )
        cmd = [
            "foot",
            "-c",
            str(self.foot_ini),
            "-T",
            f"pane-{label}",
            str(self.pane_sh),
            label,
            color if color is not None else preset_color,
            title if title is not None else preset_title,
            *(lines if lines is not None else preset_lines),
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

    def capture_raw(self, *, settle: float = 0.22) -> Path:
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
        return raw_png

    def _overlay_caption(self, step: FrameStep, clip_name: str, idx: int) -> Path:
        out_png = self.frames_dir / f"{clip_name}_cap_{idx:04d}.png"
        keys_txt = self.frames_dir / f"{clip_name}_keys_{idx:04d}.txt"
        cap_txt = self.frames_dir / f"{clip_name}_cap_{idx:04d}.txt"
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

    def encode_slides(self, name: str, steps: list[FrameStep]) -> Path:
        """Export crisp lossless WebP frames and a `steps.json` manifest for the mdBook stepper."""
        slides_dir = self.out_dir / name
        if slides_dir.exists():
            shutil.rmtree(slides_dir)
        slides_dir.mkdir(parents=True, exist_ok=True)

        manifest_steps: list[dict[str, str]] = []
        for idx, step in enumerate(steps, start=1):
            filename = f"step-{idx:02d}.webp"
            out_path = slides_dir / filename
            res = subprocess.run(
                [
                    "ffmpeg",
                    "-y",
                    "-loglevel",
                    "error",
                    "-i",
                    str(step.image_path),
                    "-c:v",
                    "libwebp",
                    "-lossless",
                    "1",
                    "-compression_level",
                    "6",
                    str(out_path),
                ],
                check=False,
            )
            if res.returncode != 0 or not out_path.is_file():
                filename = f"step-{idx:02d}.png"
                out_path = slides_dir / filename
                shutil.copyfile(step.image_path, out_path)

            manifest_steps.append(
                {
                    "image": filename,
                    "keys": step.keys,
                    "caption": step.caption,
                }
            )

        manifest = {"name": name, "steps": manifest_steps}
        (slides_dir / "steps.json").write_text(
            json.dumps(manifest, indent=2) + "\n",
            encoding="utf-8",
        )
        return slides_dir

    def encode_clip(self, name: str, steps: list[FrameStep]) -> Path:
        self.out_dir.mkdir(parents=True, exist_ok=True)
        out_mp4 = self.out_dir / f"{name}.mp4"
        concat_file = self.frames_dir / f"{name}_concat.txt"

        lines: list[str] = []
        captioned: list[Path] = []
        for idx, step in enumerate(steps, start=1):
            cap_png = self._overlay_caption(step, name, idx)
            captioned.append(cap_png)
            lines.append(f"file '{cap_png}'")
            lines.append(f"duration {step.duration:.2f}")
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
            if self._ipc is not None and self.leaf_proc is not None and self.leaf_proc.poll() is None:
                try:
                    self._ipc.shell_action("exit")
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
