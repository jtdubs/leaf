# `leaf` Documentation

Documentation in `leaf` is split cleanly by audience:

- **User-Facing Guide & Tutorial ([`book/`](../book/src/SUMMARY.md)):** An `mdBook` site deployed to GitHub Pages (`https://jtdubs.github.io/leaf/`) containing the overview, installation, step-by-step interaction model tutorial with demo videos, hardware/desktop guides, and keymap/config/`leafctl` references.
- **Internal Engineering Canon (`docs/`):** Permanent architecture, domain-model, and governance specs read by contributors and coding agents alongside the code.

---

## 1. Architecture & Design Canon (`docs/*.md` — Permanent)
Living reference documents describing the system architecture, invariants, and interfaces. Update these directly whenever core designs evolve.

| Document | Scope |
| :--- | :--- |
| [architecture.md](architecture.md) | Crate layout, `leaf-core` ↔ Smithay async boundary, rendering, NVIDIA/HiDPI, XWayland, Wayland protocol surface |
| [tiling-model.md](tiling-model.md) | Global workspace pool, monitors-as-viewports, canonical alternating N-ary tiling tree, receptacles, monocle, floating, invariants |
| [interaction-model.md](interaction-model.md) | Quasi-mode + latched Layout mode, selection/mark lexicon, sticky-depth tree nav, Visual/Resize modes, unified mouse |
| [config-and-ipc.md](config-and-ipc.md) | Declarative KDL config schema, `include` & fallback config, atomic reload, mode-capable keybindings, `leafctl` CLI & NDJSON IPC |
| [releasing.md](releasing.md) | Local Debian/Ubuntu `.deb` packaging (`cargo-deb`) and tag-driven GitHub Releases |
| [maintenance.md](maintenance.md) | Public-repo governance, non-goals, trust classes, label state machine, and agent escalation policy |
| [roadmap.md](roadmap.md) | Phased implementation milestones from pure `leaf-core` to daily-driver `sway` parity, XWayland, and public release |

## 2. Operational Work Plans (`docs/plans/` — Ephemeral)
Actionable, batch-level execution plans generated via `/plan-work` from a roadmap phase or feature design. Each batch tracks status with `- [ ]` / `- [x]` checkboxes and is deleted once 100% landed on `main`. See [docs/plans/README.md](plans/README.md).

## 3. Architectural Decision Records (`docs/adr/` — On-Demand, Permanent)
Created only when we hit a non-obvious architectural fork worth preserving rationale for (e.g., explicit sync strategy, keybinding ergonomics, or deliberate non-unifications).

## 4. Hardware & Manual Test Plans (`docs/testing/` — Permanent)
Structured hardware-scoped validation plans pairing a shared hardware-agnostic core suite with machine/hardware profiles (e.g., single-GPU NVIDIA desktop, HiDPI laptop + multi-monitor). See [docs/testing/README.md](testing/README.md).

