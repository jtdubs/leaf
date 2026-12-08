# `leaf` Documentation

Documentation in `leaf` is organized into a lightweight 3-tier layout:

## 1. Architecture & Design Canon (`docs/*.md` — Permanent)
Living reference documents describing the system architecture, invariants, and interfaces. Update these directly whenever core designs evolve.

| Document | Scope |
| :--- | :--- |
| [getting-started.md](getting-started.md) | Installation (`.deb` / source), quick-start, NVIDIA explicit sync, portals, polkit, night-light, VMs, troubleshooting |
| [architecture.md](architecture.md) | Crate layout, `leaf-core` ↔ Smithay async boundary, rendering, NVIDIA/HiDPI, XWayland, Wayland protocol surface |
| [bsp-model.md](bsp-model.md) | Global workspace pool, monitors-as-viewports, BSP tree, preselection, receptacles, monocle, floating, invariants |
| [config-and-ipc.md](config-and-ipc.md) | Declarative KDL config schema, `include` & fallback config, atomic reload, mode-capable keybindings, `leafctl` CLI & NDJSON IPC |
| [interaction-model.md](interaction-model.md) | Quasi-mode + latched Layout mode, selection/mark lexicon, sticky-depth tree nav, Visual/Resize modes, unified mouse |
| [releasing.md](releasing.md) | Local Debian/Ubuntu `.deb` packaging (`cargo-deb`) and tag-driven GitHub Releases |
| [maintenance.md](maintenance.md) | Public-repo governance, non-goals, trust classes, label state machine, and agent escalation policy |
| [roadmap.md](roadmap.md) | Phased implementation milestones from pure `leaf-core` to daily-driver `sway` parity, XWayland, and public release |

## 2. Operational Work Plans (`docs/plans/` — Ephemeral)
Actionable, batch-level execution plans generated via `/plan-work` from a roadmap phase or feature design. Each batch tracks status with `- [ ]` / `- [x]` checkboxes and is deleted once 100% landed on `main`. See [docs/plans/README.md](plans/README.md).

## 3. Architectural Decision Records (`docs/adr/` — On-Demand, Permanent)
Created only when we hit a non-obvious architectural fork worth preserving rationale for (e.g., explicit sync strategy, keybinding ergonomics, or deliberate non-unifications).
