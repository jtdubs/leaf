---
name: audit
description: >-
  Run a structured, read-only codebase audit of leaf using an automated static/coverage baseline
  plus parallel subsystem- or theme-scoped research subagents, synthesizing evidence-backed
  findings (P0-P3) and batchable remediation proposals. Activate when the user invokes /audit
  or asks for a full or focused (performance, standards compliance, security, architecture) audit.
---

# Codebase Audit Workflow (`/audit`)

Use this workflow to perform a thorough, evidence-backed, read-only audit of `leaf` — either a full-codebase health audit or a focused thematic re-audit (e.g., rendering/input performance, Wayland/XWayland standards compliance, or security/lifecycle hardening).

## Core Audit Rules

1. **Strictly Read-Only**: Never edit source files, modify `docs/`, or create commits during the audit itself. Only write the final report (as a conversation artifact, or into `docs/plans/` if the user explicitly asks to commit it).
2. **Evidence-Backed Only**: Every finding must cite exact `file:line`, symbol name, concrete failure or overhead mechanism, and an actionable fix. Reject generic or speculative advice.
3. **Verify Against Ground Truth**: Cross-check protocol, backend, and invariant claims against [AGENTS.md](../../../AGENTS.md), `docs/*.md`, and the pinned Smithay checkout rather than assuming behavior from memory.
4. **Calibrated Severity**:
   - **P0 (Critical)**: Memory-safety UB, unconditional release-mode crash, `ext-session-lock-v1` bypass, or severe security vulnerability.
   - **P1 (High)**: Reproducible bugs/invariant violations, client-breaking Wayland/XWayland spec violations, hot-path performance/latency/power regressions, or IPC/security hardening gaps.
   - **P2 (Medium)**: Edge-case bugs, secondary heap allocations, god-file decomposition, test harness debt, or docs-to-code drift.
   - **P3 (Low)**: Minor Rust idioms, dead-code cleanup, or optional polish.

## Procedure

### 1. Choose Partitioning Strategy

- **Full Codebase Audit** (partition along crate & subsystem boundaries — 6 parallel `research` subagents):
  1. **Pure Core (`crates/leaf-core`)**: Data structures, invariants, tiling/focus/layout algorithms, `State`/`Effect` boundary, `proptest` coverage.
  2. **Config, IPC & CLI (`leaf-config`, `leaf-ipc`, `leafctl`, `leaf/src/ipc`, `config_reload.rs`, `logging.rs`)**: Schema/parser structure, atomic reload safety, IPC backpressure/DoS/socket permissions, snapshot efficiency.
  3. **Shell State & Protocol Handlers (`leaf/src/state/`, `leaf/src/handlers/`)**: `leaf-core` ↔ `leaf` state sync, lifecycle/leak audit, session-lock isolation, XWayland/output-management/screencopy correctness.
  4. **Input & Interaction Hot Paths (`leaf/src/input/`, `backend/udev/input.rs`, `pointer_constraints.rs`)**: 1000 Hz+ pointer motion allocations, grab state-machine safety, keybind lookup, child reaping.
  5. **Rendering & Backends (`leaf/src/render/`, `leaf/src/backend/`)**: Per-frame allocations, damage tracking, direct scanout & HW cursor planes, VBlank frame pacing, explicit sync, HiDPI/fractional borders, DRM hotplug/VT switching.
  6. **Tests & Docs (`crates/*/tests/`, `docs/*.md`, `README.md`, `AGENTS.md`)**: Coverage gaps, harness duplication, fixed-sleep flakiness, docs-to-code drift.

- **Focused Thematic Audit** (partition into 2–3 deep-dive `research` subagents by concern):
  - Example (Performance + Standards Compliance):
    1. **Render, DRM, Damage & Frame-Pacing Performance**
    2. **Input, Interaction & Event-Loop Latency**
    3. **Wayland & XWayland Standards Compliance**

### 2. Phase 0 — Automated Baseline (Run Concurrently with Subagents)

Collect objective static signal on `main`:
- Per-crate `src/` vs `tests/` line counts and largest files (used strictly as a triage signal to inspect for mixed concerns, emerging subdomain/sub-topic seams, or duplicated test setup — never as a quota for mechanical splits).
- Inventories of `unsafe`, `TODO`/`FIXME`/`HACK`, `#[allow(...)]`, `panic!`/`todo!`/`unimplemented!`, and production `unwrap()`/`expect()`.
- Pure-crate dependency check (`cargo tree -p leaf-core --depth 1`, `leaf-ipc`, `leaf-config`, `leafctl` — confirming zero Smithay/Wayland/IO dependencies).
- Stricter diagnostic clippy pass:
  ```bash
  cargo clippy --workspace --lib --bins -- -W clippy::perf -W clippy::unwrap_used -W clippy::expect_used -W clippy::panic -W clippy::todo
  ```
- Empirical coverage baseline when `cargo-llvm-cov` is available and relevant:
  ```bash
  cargo llvm-cov --workspace --summary-only
  ```

### 3. Phase 1 — Parallel Deep-Dive Investigation

- Launch all read-only `research` subagents concurrently via a single `invoke_subagent` call (`TypeName: "research"`, `Model: "inherit"`).
- Give each subagent:
  - Its exact file list and evaluation dimensions.
  - Explicit instruction not to modify files.
  - Required output format: overall assessment (strengths + main themes) followed by numbered findings grouped by severity (`P0`–`P3`) with `file:line`, symbol, evidence/impact, and concrete fix.
- Wait reactively for all subagents to report back (never poll in a loop).

### 4. Phase 2 — Synthesis & Remediation Batching

- Deduplicate cross-slice findings and consolidate into a single report (conversation artifact by default, or `docs/plans/<name>-audit.md` if the user asks to commit it).
- Group findings into a **Recommended Remediation Plan** table of cohesive, topologically ordered batches ready for `/plan-work` or `/orchestrate`:
  1. Core/hot-path correctness, performance, and security fixes first (minimizing rebase noise).
  2. Pure structural refactoring/decomposition second (zero behavior change).
  3. Test harness consolidation, `llvm-cov` gap closures, and docs sync last.
- Tag each batch with its Verification Tier from [AGENTS.md](../../../AGENTS.md) (`Tier 1`, `Tier 2`, or `Tier 3`).

### 5. Handoff

- Point the user to the audit report with the top-line takeaway (P0/P1 counts, biggest leverage areas) and ask whether to save it to `docs/plans/`, convert selected batches via `/plan-work`, or execute them end-to-end via `/orchestrate`.
