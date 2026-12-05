# `leaf` Documentation

Documentation in `leaf` is organized into a lightweight 3-tier layout:

## 1. Architecture & Design Canon (`docs/*.md` — Permanent)
Living reference documents describing the system architecture, invariants, and interfaces. Update these directly whenever core designs evolve.

| Document | Scope |
| :--- | :--- |
| [architecture.md](architecture.md) | Crate layout, `leaf-core` ↔ Smithay async boundary, rendering, NVIDIA/HiDPI, XWayland extension point |
| [bsp-model.md](bsp-model.md) | Global workspace pool, monitors-as-viewports, BSP tree, preselection, receptacles, monocle, floating, invariants |
| [config-and-ipc.md](config-and-ipc.md) | Declarative KDL config schema, atomic reload, mode-capable keybindings, `leafctl` CLI & NDJSON IPC |
| [interaction-model.md](interaction-model.md) | Quasi-mode + latched Normal mode, selection/mark lexicon, sticky-depth tree nav, Visual/Resize modes, unified mouse |
| [roadmap.md](roadmap.md) | Phased implementation milestones from pure `leaf-core` to daily-driver `sway` parity and XWayland |

## 2. Operational Work Plans (`docs/plans/` — Ephemeral)
Actionable, batch-level execution plans generated via `/plan-work` from a roadmap phase or feature design. Each batch tracks status with `- [ ]` / `- [x]` checkboxes and is deleted once 100% landed on `main`. See [docs/plans/README.md](plans/README.md).

## 3. Architectural Decision Records (`docs/adr/` — On-Demand, Permanent)
Created only when we hit a non-obvious architectural fork worth preserving rationale for (e.g., explicit sync strategy, keybinding ergonomics, or deliberate non-unifications).
