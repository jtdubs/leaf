---
name: land
description: >-
  Land a reviewed feature worktree onto main: verify cleanliness and Tier 3 gate, rebase onto main,
  run presubmit, advance the main bookmark, prune the worktree, and delete completed work plans.
  Activate when the user invokes /land, /finalize, or /rebase for a leaf feature workspace.
---

# Land Feature Workflow (`/land`)

Use this workflow after the user has reviewed a completed worktree under `.worktrees/` and asks to land it onto `main`.

## Core Rules

- **Linear History**: Rebase cleanly onto `main`; never create merge commits.
- **Always `--no-pager`**: Append `--no-pager` to every `jj` command. Never run raw `git` commands.
- **Verify Before Advancing**: Never move `main` if there are conflicts, failing checks, or unresolved `/review` P0/P1 blockers. Never push or publish to remotes autonomously.
- **Tier 3 Hardware Checklist**: Tier 3 (DRM/NVIDIA/TTY/hardware) changes may land onto local `main` once Tier 1/2 checks and independent `/review` (`APPROVE`) pass, but MUST include a concrete bare-metal smoke-test checklist in the final report.
- **Clean Root Workspace**: Leave `/home/jtdubs/dev/leaf` cleanly positioned on `main`.

## Procedure

1. **Identify Worktree**:
   - Use the user-specified worktree name, or inspect `jj workspace list --no-pager -R /home/jtdubs/dev/leaf`. If ambiguous, ask the user.
2. **Check Status & Commits**:
   ```bash
   jj status --no-pager -R /home/jtdubs/dev/leaf/.worktrees/<name>
   jj log --no-pager -R /home/jtdubs/dev/leaf/.worktrees/<name> -r 'main..@'
   ```
   - If `@` is an empty untitled commit sitting on top of the actual feature commit, abandon `@` first.
   - Note any Tier 3 hardware files touched (DRM/NVIDIA/TTY/libinput) so they are included in the final hardware smoke-test checklist.
3. **Rebase onto `main`**:
   ```bash
   jj rebase -b <tip-change-id> -d main --no-pager -R /home/jtdubs/dev/leaf
   ```
   - If conflicts occur, resolve them cleanly inside the worktree.
4. **Verify Presubmit**:
   - Run `just presubmit` (or `cargo test && cargo clippy --all-targets && cargo fmt --check` if no `Justfile` exists yet) inside `/home/jtdubs/dev/leaf/.worktrees/<name>`.
5. **Completed Plan Cleanup (if applicable)**:
   - Check if any plan file in `docs/plans/` touched by this worktree now has **100%** of its checkboxes marked `- [x]`.
   - If so, delete that completed plan file and remove its row from `docs/plans/README.md` (amended into the tip commit or as a tiny `docs: remove completed <name> plan` commit on top).
6. **Advance `main` & Prune Worktree**:
   ```bash
   jj bookmark set main -r <tip-change-id> --no-pager -R /home/jtdubs/dev/leaf
   jj workspace forget <name> --no-pager -R /home/jtdubs/dev/leaf
   rm -rf /home/jtdubs/dev/leaf/.worktrees/<name>
   jj new main --no-pager -R /home/jtdubs/dev/leaf
   ```
7. **Confirm Clean State**:
   - Run `jj status --no-pager -R /home/jtdubs/dev/leaf` and report the landed commit ID and summary to the user.
