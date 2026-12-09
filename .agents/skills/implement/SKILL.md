---
name: implement
description: >-
  Implement a single task batch from docs/plans/ inside an isolated Jujutsu worktree under .worktrees/,
  verify it against its Verification Tier, mark the batch complete, and hand off for review and /land.
  Activate when the user invokes /implement, /work-batch, or asks to implement a specific batch or the next batch in a plan.
---

# Implement Batch Workflow (`/implement`)

Use this workflow to execute a single batch from `docs/plans/<name>-plan.md` cleanly inside a dedicated Jujutsu worktree.

## Core Rules

1. **Strict Worktree Isolation**: Never edit code or run builds in `<repo-root>`. Create and work strictly inside `.worktrees/<feature-name>`.
2. **Always `--no-pager`**: Append `--no-pager` to every `jj` command. Never run raw `git` commands.
3. **Zero Backwards Compatibility**: Update all call sites in lockstep; never add deprecated shims or compatibility wrappers.
4. **Checklist Ownership**: Mark the completed batch `- [x]` in `docs/plans/<name>-plan.md` within the batch commit.
5. **Respect Verification Tiers**:
   - **Tier 1**: Run `just presubmit` (or `cargo test`, `cargo clippy`, `cargo fmt --check`) inside the worktree.
   - **Tier 2**: Run Tier 1 + headless `wayland-client` integration tests (and nested `winit` check if applicable; never wait passively on an interactive compositor).
   - **Tier 3**: Run Tier 1 & 2, then include a concrete bare-metal hardware verification checklist (desktop NVIDIA or laptop TTY) in your handoff report.

## Procedure

1. **Resolve Target Batch**:
   - If the user named a batch (e.g. `/implement Batch 2`), locate it in `docs/plans/`.
   - Otherwise, pick the first unchecked `- [ ]` batch in the active plan in `docs/plans/`.
2. **Create Worktree**:
   ```bash
   jj workspace add .worktrees/<feature-name> -r main --no-pager
   ```
   Describe the working revision with a Conventional Commit message:
   ```bash
   jj describe -m "<type>: <concise summary>" --no-pager -R .worktrees/<feature-name>
   ```
3. **Implement & Test**:
   - Implement the batch strictly inside `.worktrees/<feature-name>`, honoring `leaf-core` purity, Rust import conventions, and module/test organization from [AGENTS.md](../../../AGENTS.md).
   - Keep modules focused on a single cohesive domain: split along natural subdomain seams if a file starts mixing distinct concerns, rather than turning it into a grab-bag (and never split mechanically as `_1`/`_2`).
   - Add unit tests and `proptest` invariants (for `leaf-core`) or topical integration tests as required by the batch; reuse or extract shared harness helpers in `tests/common/` instead of copy-pasting setup across tests.
   - Mark the batch `- [x]` in `docs/plans/<name>-plan.md`.
4. **Verify**:
   - Run all checks required by the batch's Verification Tier inside `.worktrees/<feature-name>`.
   - Inspect `jj status --no-pager` and `jj diff --stat --no-pager` to ensure a clean, focused diff.
5. **Handoff for Review & `/land`**:
   - Report the worktree path, change ID (`jj log --no-pager -r @`), summary of changes, and verification results to the user.
   - Do **not** move `main` or prune the worktree autonomously — wait for the user to review and invoke `/land`.
