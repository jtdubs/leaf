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
- **Verify Before Advancing**: Never move `main` if there are conflicts or failing checks.
- **Tier 3 Hardware Gate**: Never land Tier 3 (DRM/NVIDIA/TTY/hardware) changes unless functional verification on real hardware was confirmed or explicitly waived by the user.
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
   - Verify the Tier 3 Hardware Gate if DRM/NVIDIA/TTY/libinput hardware files were touched.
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
