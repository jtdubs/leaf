#!/usr/bin/env python3
"""Generate THIRD_PARTY_LICENSES.txt for leaf and leafctl binary distributions.

Reads resolved normal dependencies from `cargo metadata` for the target
platform, collects all verbatim LICENSE/COPYING/NOTICE files from the unpacked
Cargo crate sources, deduplicates identical license texts, and emits a single
plain-text attribution bundle suitable for shipping in GitHub Release tarballs
and Debian (.deb) packages.
"""

from __future__ import annotations

import argparse
import collections
import json
import pathlib
import re
import subprocess
import sys

LICENSE_PREFIXES = ("LICENSE", "LICENCE", "COPYING", "UNLICENSE", "COPYRIGHT")
WORKSPACE_BIN_CRATES = ("leaf", "leafctl")

# Keep in sync with deny.toml [licenses].allow.
ALLOWED_SPDX_TOKENS = {
    "MIT-0",
    "MIT",
    "Apache-2.0",
    "LLVM-exception",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "Zlib",
    "0BSD",
    "Unlicense",
    "Unicode-3.0",
    "OR",
    "AND",
    "WITH",
}


def run_cargo_metadata(target: str | None, offline: bool) -> dict:
    cmd = ["cargo", "metadata", "--locked", "--format-version", "1"]
    if offline:
        cmd.append("--offline")
    if target:
        cmd.extend(["--filter-platform", target])
    out = subprocess.check_output(cmd, text=True)
    return json.loads(out)


def collect_linked_crates(meta: dict) -> list[dict]:
    ws_ids = set(meta["workspace_members"])
    pkgs = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}

    start = [pid for pid in ws_ids if pkgs[pid]["name"] in WORKSPACE_BIN_CRATES]
    if not start:
        raise RuntimeError(f"Workspace binaries {WORKSPACE_BIN_CRATES} not found in metadata")

    seen: set[str] = set()
    queue = list(start)
    while queue:
        cid = queue.pop()
        if cid in seen:
            continue
        seen.add(cid)
        node = nodes.get(cid)
        if not node:
            continue
        for dep in node.get("deps", []):
            kinds = [dk.get("kind") for dk in dep.get("dep_kinds", [])]
            # Include normal (None) dependencies linked into leaf / leafctl.
            if any(k is None for k in kinds) or not kinds:
                if dep["pkg"] not in seen:
                    queue.append(dep["pkg"])

    linked = [pkgs[pid] for pid in seen if pid not in ws_ids]
    linked.sort(key=lambda p: (p["name"].lower(), p["version"]))
    return linked


def validate_spdx_tokens(crates: list[dict]) -> list[str]:
    violations: list[str] = []
    for p in crates:
        expr = p.get("license")
        if not expr:
            violations.append(f"{p['name']} {p['version']}: missing SPDX license field")
            continue
        # Normalize legacy '/' separator to 'OR' and strip parentheses.
        normalized = expr.replace("/", " OR ")
        tokens = [t for t in re.split(r"[\s()]+", normalized) if t]
        unknown = [t for t in tokens if t not in ALLOWED_SPDX_TOKENS]
        if unknown:
            violations.append(
                f"{p['name']} {p['version']} ({expr}): disallowed SPDX token(s): {', '.join(unknown)}"
            )
    return violations


def read_text_lossy(path: pathlib.Path) -> str:
    return path.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n").strip()


def find_crate_files(manifest_path: str) -> tuple[list[tuple[str, str]], list[tuple[str, str]]]:
    crate_dir = pathlib.Path(manifest_path).parent
    if not crate_dir.is_dir():
        return [], []

    licenses: list[tuple[str, str]] = []
    notices: list[tuple[str, str]] = []
    for entry in sorted(crate_dir.iterdir(), key=lambda e: e.name.lower()):
        if not entry.is_file():
            continue
        upper = entry.name.upper()
        if "NOTICE" in upper:
            notices.append((entry.name, read_text_lossy(entry)))
        elif any(upper.startswith(pfx) for pfx in LICENSE_PREFIXES):
            licenses.append((entry.name, read_text_lossy(entry)))
    return licenses, notices


def render_document(crates: list[dict], target: str | None) -> str:
    lines: list[str] = []
    lines.append("THIRD-PARTY SOFTWARE LICENSES AND NOTICES")
    lines.append("=========================================")
    lines.append("")
    lines.append(
        "leaf and leafctl themselves are licensed under MIT-0 (see LICENSE)."
    )
    lines.append(
        "Precompiled binaries statically link the third-party Rust crates listed below."
    )
    if target:
        lines.append(f"Target platform: {target}")
    lines.append(f"Total statically linked third-party crates: {len(crates)}")
    lines.append("")

    # 1. Summary table of all linked crates.
    lines.append("--------------------------------------------------------------------------------")
    lines.append("1. CRATE INVENTORY")
    lines.append("--------------------------------------------------------------------------------")
    lines.append("")
    for p in crates:
        name_ver = f"{p['name']} {p['version']}"
        lic = p.get("license") or "UNKNOWN"
        repo = p.get("repository") or p.get("homepage") or ""
        authors = ", ".join(p.get("authors") or [])
        meta_parts = [lic]
        if repo:
            meta_parts.append(repo)
        if authors:
            meta_parts.append(f"({authors})")
        lines.append(f"- {name_ver}: {' | '.join(meta_parts)}")
    lines.append("")

    # Collect verbatim NOTICE files and deduplicated LICENSE texts.
    notice_entries: list[tuple[str, str, str]] = []
    # Map normalized text -> list of (crate_label, filename)
    license_texts: dict[str, list[tuple[str, str]]] = collections.defaultdict(list)

    for p in crates:
        label = f"{p['name']} {p['version']}"
        lic_files, notice_files = find_crate_files(p["manifest_path"])
        for fname, text in notice_files:
            if text:
                notice_entries.append((label, fname, text))
        for fname, text in lic_files:
            if text:
                license_texts[text].append((label, fname))

    # 2. NOTICE files (Apache-2.0 Section 4(d), etc.).
    lines.append("--------------------------------------------------------------------------------")
    lines.append("2. THIRD-PARTY NOTICE FILES")
    lines.append("--------------------------------------------------------------------------------")
    lines.append("")
    if notice_entries:
        for label, fname, text in notice_entries:
            lines.append(f"=== {label} ({fname}) ===")
            lines.append("")
            lines.append(text)
            lines.append("")
    else:
        lines.append("(No standalone NOTICE files found in linked dependencies.)")
        lines.append("")

    # 3. Deduplicated full license texts.
    lines.append("--------------------------------------------------------------------------------")
    lines.append("3. FULL THIRD-PARTY LICENSE TEXTS")
    lines.append("--------------------------------------------------------------------------------")
    lines.append("")

    # Deterministic ordering: sort by first crate name using each license text.
    grouped = sorted(license_texts.items(), key=lambda item: (item[1][0][0].lower(), item[1][0][1].lower()))
    for idx, (text, users) in enumerate(grouped, start=1):
        lines.append(f"=== License Text #{idx} ===")
        lines.append("Used by:")
        for label, fname in users:
            lines.append(f"  - {label} ({fname})")
        lines.append("")
        lines.append(text)
        lines.append("")

    return "\n".join(lines).rstrip() + "\n"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--output",
        "-o",
        type=pathlib.Path,
        default=None,
        help="Path to write THIRD_PARTY_LICENSES.txt (required unless --check is set)",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="Validate SPDX license tokens only without writing an output file",
    )
    parser.add_argument(
        "--target",
        default=None,
        help="Target triple to pass to `cargo metadata --filter-platform` (e.g. x86_64-unknown-linux-gnu)",
    )
    parser.add_argument(
        "--offline",
        action="store_true",
        help="Pass --offline to cargo metadata",
    )
    parser.add_argument(
        "--skip-spdx-check",
        action="store_true",
        help="Skip validating SPDX tokens against ALLOWED_SPDX_TOKENS",
    )
    args = parser.parse_args()

    if not args.check and args.output is None:
        parser.error("--output is required unless --check is specified")

    meta = run_cargo_metadata(args.target, args.offline)
    crates = collect_linked_crates(meta)

    if not args.skip_spdx_check:
        violations = validate_spdx_tokens(crates)
        if violations:
            print("error: disallowed or missing crate licenses detected:", file=sys.stderr)
            for v in violations:
                print(f"  - {v}", file=sys.stderr)
            return 1

    if args.check:
        print(f"OK: {len(crates)} linked crates passed SPDX license check", file=sys.stderr)
        return 0

    doc = render_document(crates, args.target)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(doc, encoding="utf-8")
    print(
        f"Wrote {args.output} ({len(crates)} linked crates, {len(doc.splitlines())} lines)",
        file=sys.stderr,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
