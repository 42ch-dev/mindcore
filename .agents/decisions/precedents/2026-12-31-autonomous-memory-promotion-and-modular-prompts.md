---
status: active
principles:
  - P1
  - P2
  - P4
  - P5
subsystems:
  - "SPI / Workflows"
  - "Runtime / Facade"
  - "CLI / MCP"
  - "Native Shell (NSHM)"
reconsider_trigger: "3-arm promotion eval shows < 50% pollution reduction vs blind auto-promote, < 30% paraphrase-duplicate detection improvement vs lexical absorb, or > 5% false drop/destructive false update on novel facts without escalate"
source_type: owner-decision
sync_commit: "eecfbc9f7a5d57e50fdaa4d3d09e0cddf5b68c40"
covered_paths:
  - "CONCEPTS.md"
---

# Autonomous Memory Promotion & Modular Reasoner Prompts

## Context

When MindCore integrates with an external `Reasoner` (and optional `Embedder`), hosts need bounded autonomous memory settlement without forcing every integrator to author custom `PolicyHook` boilerplate or losing MindCore's safety invariants. These Owner-confirmed rulings (`OD-001` through `OD-005`) define the standing boundary for Stage 1 memory promotion, Stage 2 cross-layer consolidation, and modular built-in prompt architecture.

## Owner-Confirmed Rulings

- **`OD-001` (`scope-approach`: `delusional-staged`)**: Deliver in staged sequence — Autonomy Boundary ADR plus Stage 1 autonomous Memory promotion, followed by Stage 2 cross-layer `consolidate` (`Memory -> Knowledge/Cognition`).
- **`OD-002` (`default-policy-when-reasoner-present`: `bounded-auto`)**: `BoundedAutoPolicy` is the default when an external `Reasoner` is installed and `policy_hook` is `None`. `HumanReviewPolicy` remains an explicit opt-in. Only an `escalate` verdict or an explicit `HumanReviewPolicy` holds an entry in `Pending`.
- **`OD-003` (`intake-api-ergonomics`: `absorb-primary-capture-primitive`)**: `absorb` (plus `absorb_pending` for batch staged candidates) is the primary autonomous intake surface. `capture` stays a pure, deterministic stage-only primitive with `review` as the explicit manual escape hatch.
- **`OD-004` (`destructive-and-scope-guard`: `in-scope-full-no-cross-scope`)**: In-scope `promote | update | fragment | drop | escalate` actions are permitted under bounded policy. Automatic cross-scope `promote_record` is forbidden.
- **`OD-005` (`approve` note — modular Reasoner prompts, `mindcore-memory-promote-v1`)**: MindCore ships tailored, modular built-in prompts for external `Reasoner` callers structured in three layers:
  1. **Layer 1 — Immutable base contract skeleton**: non-overridable output schema, action vocabulary, safety invariants, and escalation rules.
  2. **Layer 2 — Built-in MindCore product methodology modules**: opinionated default heuristics aligned with MindCore's memory model.
  3. **Layer 3 — Composable third-party `PromptModule` / `PromptExtension` modules**: integrator-supplied domain rules layered on top while staying backward compatible with `DomainLens`.

## Boundary & Counter-Examples

- **Must hold**: All autonomous actions still pass through live ACL admission (`P1`), `WriteLint`, typed provenance, CAS citation revalidation, and idempotent write receipts (`P2`). Core crates stay consumer-neutral and zero-network (`P4`).
- **Counter-example — bypassing safety for throughput**: Do not skip live ACL checks, `WriteLint`, CAS validation, or idempotency keys when running `BoundedAutoPolicy` or `absorb_pending`.
- **Counter-example — mutating on reads**: Do not invoke a `Reasoner` or mutate promotion state from `recall`, `recall_context`, `search`, `assemble_mind_frame`, or `cognition_read`.
- **Counter-example — cross-scope elevation**: Do not allow autonomous policies to perform cross-scope `promote_record`; escalate or require explicit host-authorized action instead.
