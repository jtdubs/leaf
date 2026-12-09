---
name: plan-work
description: >-
  Break a leaf roadmap phase or feature design into an actionable, batch-sized operational work plan
  in docs/plans/<name>-plan.md. Activate when the user invokes /plan-work, /create-plan, or asks to
  plan the batches for a phase or feature.
---

# Plan Work Workflow (`/plan-work`)

Use this workflow to decompose a roadmap phase (from [docs/roadmap.md](../../../docs/roadmap.md)) or a feature design into a concrete, reviewable sequence of implementation batches stored in `docs/plans/<name>-plan.md`.

## Planning Rules

1. **Cohesive Subsystem Batches**: Partition along **natural crate or subsystem boundaries** rather than artificial LOC quotas. Prefer fewer, well-integrated batches (e.g., an entire pure crate + its `proptest` suite, or tightly coupled protocol + config crates together) over slicing a single state machine across multiple worktrees and losing context between commits. Keep unit/property/integration tests in the same batch as the code they verify.
2. **Incremental Integrability**: Every batch must leave the workspace compiling and all tests green when landed on `main`.
3. **Topological Ordering**: Foundational types, `leaf-core` state/invariants, and wire/config schemas come before Smithay shell consumers.
4. **Explicit Verification Tier**: Tag every batch with its Verification Tier from [AGENTS.md](../../../AGENTS.md) (`Tier 1: Host`, `Tier 2: Headless/Nested Wayland`, or `Tier 3: Bare-Metal TTY Hardware Gate`).
5. **Pragmatic Scope**: Filter every item through Target Realism and Remediation Proportionality — do not invent speculative abstractions.
6. **Domain-Cohesive Modules & Topical Tests**: When defining *Scope & Primary Files*, place new domains or test topics in dedicated submodules or topical `tests/<topic>.rs` files rather than appending unrelated concerns to an existing catch-all file. Never propose mechanical `_1`/`_2` splits solely for line count.

## Procedure

1. **Read Context**: Read the relevant architecture docs (`docs/architecture.md`, `docs/tiling-model.md`, `docs/config-and-ipc.md`, `docs/roadmap.md`) and inspect existing code (if any) in the target crates.
2. **Decompose into Batches**:
   - Group work into numbered batches (`Batch 1`, `Batch 2`, ...).
   - For each batch, specify:
     - Checkbox `- [ ] **Batch N: <Title>**`
     - **Scope & Primary Files**: Concrete crates/modules to create or modify.
     - **Key Invariants / Acceptance Criteria**: Specific behaviors and unit/property/integration tests required.
     - **Verification Tier**: Tier 1, Tier 2, or Tier 3.
     - **Suggested Worktree Name**: e.g. `.worktrees/core-tiling-tree`.
3. **Write Plan**:
   - Write `docs/plans/<name>-plan.md`.
   - Add an entry to `docs/plans/README.md`.
4. **Review Handoff**: Present a concise summary of the batch sequence to the user for review before any `/implement` work begins.
