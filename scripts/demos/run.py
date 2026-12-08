#!/usr/bin/env python3
"""CLI runner that discovers and records demo scenarios under `scripts/demos/scenarios/`."""

from __future__ import annotations

import argparse
import importlib.util
import sys
from pathlib import Path
from types import ModuleType

DEMOS_DIR = Path(__file__).resolve().parent
SCENARIOS_DIR = DEMOS_DIR / "scenarios"
REPO_ROOT = DEMOS_DIR.parent.parent

if str(DEMOS_DIR) not in sys.path:
    sys.path.insert(0, str(DEMOS_DIR))

from recorder import DemoSession, locate_binaries, require_tools  # noqa: E402


def discover_scenarios() -> list[Path]:
    return sorted(
        p for p in SCENARIOS_DIR.glob("*.py") if not p.name.startswith("_")
    )


def load_scenario_module(path: Path) -> ModuleType:
    spec = importlib.util.spec_from_file_location(f"leaf_demo_{path.stem}", path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"failed to load scenario module: {path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    if not hasattr(module, "record") or not callable(module.record):
        raise RuntimeError(f"scenario {path.name} must define a callable `record(session)`")
    return module


def select_scenarios(all_paths: list[Path], filters: list[str]) -> list[Path]:
    if not filters:
        return all_paths

    selected: list[Path] = []
    for filt in filters:
        matches = [
            p
            for p in all_paths
            if filt == p.stem
            or filt == p.name
            or filt in p.stem
        ]
        if not matches:
            available = ", ".join(p.stem for p in all_paths)
            raise SystemExit(
                f"error: no scenario matching {filt!r} (available: {available})"
            )
        for m in matches:
            if m not in selected:
                selected.append(m)
    return selected


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Record hermetic interaction-model demo clips for leaf."
    )
    parser.add_argument(
        "scenarios",
        nargs="*",
        help="Optional scenario names or substrings to record (default: all in scenarios/)",
    )
    parser.add_argument(
        "--list",
        action="store_true",
        help="List available scenarios and exit",
    )
    parser.add_argument(
        "--out-dir",
        type=Path,
        default=Path("target/demos"),
        help="Output directory for generated .mp4 clips and snapshots (default: target/demos)",
    )
    parser.add_argument("--leaf-bin", type=Path, default=None, help="Explicit path to leaf binary")
    parser.add_argument("--leafctl-bin", type=Path, default=None, help="Explicit path to leafctl binary")
    parser.add_argument("--size", default="1280x720", help="Nested window size when floating (default: 1280x720)")
    parser.add_argument("--no-waybar", action="store_true", help="Do not launch minimal waybar inside demo")
    parser.add_argument("--mp4", action="store_true", help="Also encode .mp4 video clips alongside WebP slide decks")
    args = parser.parse_args()

    all_paths = discover_scenarios()
    if args.list:
        for path in all_paths:
            mod = load_scenario_module(path)
            doc = (mod.__doc__ or "").strip().splitlines()[0] if mod.__doc__ else ""
            print(f"{path.stem:26s} {doc}")
        return 0

    selected = select_scenarios(all_paths, args.scenarios)
    if not selected:
        raise SystemExit(f"error: no scenario files found in {SCENARIOS_DIR}")

    require_tools()
    leaf_bin, leafctl_bin = locate_binaries(REPO_ROOT, args.leaf_bin, args.leafctl_bin)
    out_dir = args.out_dir if args.out_dir.is_absolute() else (REPO_ROOT / args.out_dir)

    session = DemoSession(
        repo_root=REPO_ROOT,
        leaf_bin=leaf_bin,
        leafctl_bin=leafctl_bin,
        out_dir=out_dir,
        use_waybar=not args.no_waybar,
        size=args.size,
        emit_mp4=args.mp4,
    )

    try:
        print(f"Starting hermetic nested leaf ({leaf_bin})...")
        session.start()
        print(
            f"Connected: WAYLAND_DISPLAY={session.nested_wayland_display} "
            f"LEAF_SOCKET={session.leaf_socket}"
        )

        for path in selected:
            mod = load_scenario_module(path)
            print(f"Recording {path.stem}...")
            session.reset_workspace()
            mod.record(session)

        print(f"Done. Outputs written to {out_dir}")
        return 0
    finally:
        session.close()


if __name__ == "__main__":
    sys.exit(main())
