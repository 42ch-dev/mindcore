---
module: cross-form-parity
date: 2026-12-07
last_updated: 2026-12-27
problem_type: architecture_pattern
category: architecture-patterns
severity: high
applies_when:
  - One behavior is reachable through in-process facade, SPOKE serving, and `mindcore-nshm` forms.
  - A fixture contains minted identities, destructive steps, or form-specific setup.
  - Generated types are shared across languages or one package is types-only.
plan_id: m25-s10-scoped-parity
tags:
  - parity
  - oracle
  - fixtures
  - seeding
  - nshm
  - generated-types
  - canonical-json
related_components:
  - mindcore-runtime
  - mindcore-nshm
---

# Three-form parity oracles

## Context

A parity suite can pass while comparing different states, checking only selected fields, or letting
each form construct its own fixture. Those gaps are invisible when the forms share a wrapper or a
fixture helper. A parity oracle is the complete canonical answer or refusal produced by one form
and used as the expected result for every other form.

## Guidance

1. **Let one form own the complete oracle.** Generate the reference through the production facade
   path and compare every success value or refusal `code` and `details`. Local fixture expectations
   are additional checks, not the oracle.
2. **Seed every form through production construction.** A test-only entrypoint may expose the
   production seeder to another language, but it must preserve the real admission, activation, write,
   and projection order. Direct SQL or host-language seeding creates a second state machine.
3. **Normalize only minted identities.** Substitute an exact allowlist of per-fixture strings such
   as commits, reflection record ids, and grant snapshots. Never normalize by key shape or silently
   drop unmatched values; the negative comparison must reject an unknown identity.
4. **Isolate state per vector.** Start each vector from a fresh fixture, run its transitive
   prerequisites first, and apply its prelude once before the forms. Destructive vectors need an
   independent fixture per form when each form must perform the fresh mutation.
5. **Check refusals before projection.** Assert the raw refusal payload carries `code` and
   optional `details` with no success value member. A wrapper that drops an unexpected field cannot
   prove the producer omitted it.
6. **Separate type evidence from runtime evidence.** `crates/mindcore-nshm/nsh-api/` and
   `tests/declarations.rs` prove the TypeScript surface. Runtime parity lives in
   `crates/mindcore-runtime/tests/scoped_parity.rs` (facade and SPOKE P1–P20) and
   `crates/mindcore-nshm/tests/parity.rs` (nshm against the facade).
7. **Prove setting-sensitive behavior on equivalent state.** When two settings are expected to
   produce the same bytes, seed the same reflection-bearing state and compare canonical answers.
8. **Keep fails-first controls.** Mutate the oracle, remove a required prelude, or attach a
   forbidden refusal member and require the relevant check to fail.

## Why This Matters

Partial expectations miss fields that later drift. Independent seeders can produce different grant
snapshots, revisions, or activation order while both forms still answer successfully. Broad
normalization hides the divergence it is meant to absorb.

## References

- `crates/mindcore-runtime/tests/scoped_parity.rs`
- `crates/mindcore-nshm/tests/parity.rs`
- `.agents/specs/architecture/scoped-knowledge-parity.md`
