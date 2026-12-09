---
name: orchestrate
description: >-
  Orchestrate end-to-end execution of roadmap phases, backlog items, standalone features, or work plans
  in docs/plans/: author the plan (/plan-work), adversarially pressure-test it against codebase & Smithay
  ground truth, and execute each batch sequentially through isolated Jujutsu worktrees (self implementer
  -> independent research /review -> /land onto main) with resumable checkpoints and unattended circuit
  breakers. Activate when the user invokes /orchestrate or asks to plan and execute a phase, backlog
  item, or feature end-to-end.
---

# End-to-End Orchestration Workflow (`/orchestrate`)

Use this workflow to hand off a roadmap phase, a single backlog item / standalone feature, or an existing work plan in `docs/plans/` for end-to-end execution (whether 1 batch or many). It keeps the orchestrator context lean, uses `main` + `docs/plans/` as durable resumable state across sessions, pressure-tests plans *before* coding begins, and enforces independent code review on every batch.

## Core Orchestration Rules

1. **Autonomous Local Landing, Never Push Remotes**: Per [AGENTS.md](../../../AGENTS.md), never push or publish to remotes autonomously. By default, `/orchestrate` lands each batch onto local `main` automatically once `just presubmit` and an independent `/review` (`APPROVE`) pass (including Tier 3 batches, which are flagged in the final bare-metal smoke-test checklist). Only pause for per-batch human approval if the user explicitly requests checkpointing.
2. **Plan-First & Pressure-Tested**: Never start coding a new phase or backlog item straight from prose. First produce `docs/plans/<name>-plan.md` via `/plan-work` (even for a single-batch `Size: S` item), then run an independent read-only **Plan Pressure-Test** subagent to catch wrong Smithay/codebase assumptions, missing invariants, or bad batch boundaries before landing the plan.
3. **Resumable State-on-Disk**: `docs/plans/<name>-plan.md` on `main` is the durable checkpoint. Every landed batch checks off `- [x]` in the plan on `main`. If a session compacts, restarts, or hits limits mid-run, the next session inspects `docs/plans/` and `jj workspace list` and resumes from the first unchecked `- [ ]` batch without duplicating work.
4. **Sequential Linear Integration**: Execute batches one at a time on top of the latest `main` rather than running overlapping worktrees that touch shared shell modules (`state/`, `render/`, `input/`). Sequential execution keeps every diff small, eliminates merge conflicts, and guarantees every intermediate `main` commit passes `just presubmit`.
5. **Strict Worktree Isolation**: Never edit code or run builds in `<repo-root>`. Every batch runs inside its own `.worktrees/<slug>` workspace created from `main`. Always pass `--no-pager` to every `jj` command and never run raw `git` commands.
6. **Fresh Implementer + Independent Reviewer**:
   - Delegate each batch's implementation to a fresh `self` subagent confined strictly to `.worktrees/<slug>` (keeps orchestrator context tiny across multi-batch runs).
   - Delegate each batch's code review to a fresh, read-only `research` subagent following `.agents/skills/review/SKILL.md`.
7. **Two-Pass Convergence & Unattended Circuit Breaker**:
   - If `/review` returns `REQUEST CHANGES`, send all P0/P1 blockers (and any trivial P2 cleanups) back to the *same* implementer subagent via `send_message`, re-verify with `just presubmit`, and request Round 2 verification from the *same* reviewer subagent via `send_message`.
   - **Circuit Breaker**: Never force-land broken or unapproved code. If a batch fails to converge after 2 review rounds, hits a missing hardware/system dependency, or uncovers a genuine product/design ambiguity not answered by `docs/*.md`, **stop cleanly**, leave `.worktrees/<slug>` intact for inspection, and write a crisp blocker handoff report.

## Procedure

### Stage 0 — Pre-Flight & Resume Check

1. Inspect repository and workspace state:
   ```bash
   jj status --no-pager -R <repo-root>
   jj workspace list --no-pager -R <repo-root>
   ```
   - If an interrupted `.worktrees/<slug>` exists from a prior session, inspect its `jj log --no-pager` and `jj diff --stat --no-pager` and either resume/review/land it or abandon it cleanly before proceeding.
2. Confirm the target scope (an existing `docs/plans/<name>-plan.md`, one or more phases from `docs/roadmap.md`, or a specific backlog item / standalone feature).

### Stage 1 — Plan Authoring (`/plan-work`) *(skip if plan already exists)*

1. Create a tiny plan worktree:
   ```bash
   jj workspace add .worktrees/<name>-plan -r main --no-pager
   jj describe -m "docs: add <name> implementation work plan" --no-pager -R .worktrees/<name>-plan
   ```
2. Follow `.agents/skills/plan-work/SKILL.md` (either directly or via a `self` subagent) to read `docs/roadmap.md`, relevant `docs/*.md`, and current crate code, then write `docs/plans/<name>-plan.md` and register it in `docs/plans/README.md`.

### Stage 2 — Independent Plan Pressure-Test *(Red-Team Review before coding)*

1. Launch a fresh, read-only `research` subagent ("Plan Pressure-Tester") to adversarially audit `docs/plans/<name>-plan.md` against the real codebase and pinned Smithay checkout:
   - **API & Codebase Ground Truth**: Verify every referenced Smithay trait/type/feature flag, Wayland protocol, and `leaf-core`/`leaf` symbol actually exists and works as assumed.
   - **Architectural Invariants**: Check that no batch violates `leaf-core` purity, `leafctl` zero-Smithay, Zero Backwards Compatibility, or atomic config reload (`AGENTS.md`).
   - **Dependency & Batch Sizing**: Check topological ordering, circular dependencies, missing cross-cutting updates (IPC/config/CLI/docs), and whether any batch is too large for a single implementer context (split) or over-fragmented across one state machine (merge).
   - **Testability & Failure Modes**: Verify every batch specifies concrete unit/`proptest`/headless-Wayland/offscreen-render acceptance criteria for its Verification Tier, including edge cases (teardown, session lock, hotplug, fractional scaling).
2. Resolve all P0/P1 plan flaws in `.worktrees/<name>-plan` (if major restructuring occurred, run one quick verification pass).
3. Land the hardened plan onto local `main` and prune `.worktrees/<name>-plan` so every batch worktree inherits the finalized plan.

### Stage 3 — Sequential Batch Execution Loop

For each unchecked `- [ ] **Batch N**` in `docs/plans/<name>-plan.md`:

1. **Create Isolated Worktree**:
   ```bash
   jj workspace add .worktrees/<slug> -r main --no-pager
   jj describe -m "<type>(<scope>): <concise summary>" --no-pager -R .worktrees/<slug>
   ```
2. **Implement (`self` subagent)**:
   - Launch a fresh `self` subagent (`Model: "inherit"`) strictly confined to `.worktrees/<slug>` with the exact scope, invariants, and acceptance criteria for Batch N.
   - Require it to mark Batch N `- [x]` in `docs/plans/<name>-plan.md`, run `cargo fmt --all && just presubmit` inside the worktree, and return a concise summary + `jj diff --stat --no-pager`.
3. **Independent Review (`research` subagent)**:
   - Launch a fresh read-only `research` subagent following `.agents/skills/review/SKILL.md` on `jj diff --no-pager -r 'main..@'` inside `.worktrees/<slug>`.
4. **Two-Pass Convergence**:
   - If `REQUEST CHANGES`, send all P0/P1 blockers (plus trivial P2 wins) to the implementer via `send_message`, re-run `cargo fmt --all && just presubmit`, and request Round 2 verification from the reviewer.
   - If still not `APPROVE` after Round 2, trigger the **Circuit Breaker** (leave worktree intact and report blocker).
5. **Land onto local `main` (per `/land`)**:
   - If the user explicitly requested per-batch checkpointing, pause and hand off `.worktrees/<slug>`.
   - Otherwise, if all batches in `docs/plans/<name>-plan.md` are now `- [x]`:
     - Delete `docs/plans/<name>-plan.md` and remove its row from `docs/plans/README.md` inside `.worktrees/<slug>`.
     - Close out tracking docs inside `.worktrees/<slug>` where applicable: update `docs/roadmap.md` (check off completed phase items or remove the completed item from `## Backlog`) and sync any affected protocol/testing references (`book/src/reference/protocols.md`, `docs/testing/README.md`).
   - Advance local `main`, forget and remove `.worktrees/<slug>`, and run `jj new main --no-pager` in `<repo-root>`.
6. **Multi-Item Progression**: If the user requested multiple consecutive phases or backlog items, loop back to Stage 1 for the next item once the current one lands cleanly.

### Stage 4 — Post-Run Wrap-Up & Handoff

1. Confirm clean root state (`jj status --no-pager`, `jj workspace list --no-pager`, `jj log --no-pager`).
2. Optionally run a focused `/audit` or `cargo llvm-cov --workspace --summary-only` if requested for the milestone.
3. Deliver a concise handoff summary:
   - Landed commit stack table (change ID, batch, highlights, key review catches resolved).
   - Any Tier 3 bare-metal smoke checks to verify on real desktop/laptop hardware.
   - Any circuit-broken worktree or open design question (if stopped early).
