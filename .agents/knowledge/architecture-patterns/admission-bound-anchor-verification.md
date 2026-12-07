---
module: frame-anchor-verification
date: 2026-12-07
problem_type: architecture_pattern
category: architecture-patterns
severity: high
applies_when:
  - A frame admits Fact or Memory anchors from tenant-owned sources.
  - Source authorization uses a different clock or read path from frame admission.
  - Soft Memory verification shares a result path with hard-rule overflow.
  - Release revalidates a frame after source state may have changed.
plan_id: rust-stable-r2-anchor-verifiers
tags:
  - admission
  - anchors
  - trusted-clock
  - fail-closed
  - release-revalidation
  - overflow
related_components:
  - mindcore-spi
  - mindcore-spoke
  - mindcore-runtime
---

# Admission-bound anchor verification

## Context

A frame can admit a principal once and then resolve many Fact or Memory anchors from
different Minds, collections and source revisions. Binding a verifier to the shared
principal-wide composition loses the collection and read set that made the original
admission safe. A second failure appears when source authorization calls the system
clock directly: a grant can be live for the host's trusted frame clock and expired for
the storage layer at the same instant.

Anchor verification also shares a result path with hard-rule overflow. A soft Memory
source fault must not replace the hard halt, but deferring the error must not hide a
real normal-budget fault or a fault discovered during release revalidation.

## Guidance

1. **Bind verifiers to the admitted snapshot.** Resolve Fact and Memory verification
   from the same snapshot that carries tenant, collection, read set and trusted clock.
   Do not store one collection's verifier on a composition shared by multiple Minds.
2. **Use the frame clock for every source authorization.** Thread the existing trusted
   clock through source admission and sample a fresh instant for each authorization
   operation. Ordinary callers may default to system time, but production frame paths
   must not silently switch clocks.
3. **Validate shape before I/O.** Apply the complete Fact/Memory anchor shape gate
   before resolving a source. A malformed anchor that names an unreadable source must
   keep the named malformed-anchor refusal, not become a storage error.
4. **Prove the whole claimed range.** A whole-document anchor must cover
   `[0, blob.len())` and match the pinned digest. A correct digest for a proper subrange
   is not a whole-document proof.
5. **Surface every relevant recorded outcome.** Memory assembly must query all
   recorded anchor outcomes, not stop at the first verified anchor. Release
   revalidation must query the new admission's verifier before comparing metadata so a
   newly unreadable source cannot release previously selected Memory.
6. **Keep hard and soft failure ordering explicit.** Hard-rule overflow returns the
   hard part and diagnostics even when soft Memory verification would fail. Normal
   budget still propagates source faults as the fixed bodyless storage error.
7. **Test the trust boundaries, not accessor shape.** Use valid positive controls plus
   cross-tenant, stale revision, wrong span/digest, malformed-plus-unreadable,
   advancing-clock, later-anchor and release-time fault cases. Assert decoded output
   fields and bodyless failures rather than serialized substrings or `is_none()`.

## Why This Matters

Admission is the authority boundary. A verifier that loses the admitted collection can
accept another tenant's bytes; a verifier that switches clocks can reject a grant the
host still considers live; a verifier that reports only the first success can hide a
later fault. These are correctness failures, not cache optimizations.

Deferring a soft Memory fault is necessary for overflow ordering, but it is safe only
when normal-budget and release-time faults still propagate. Otherwise the frame can
publish unverified content or silently drop a Memory record.

## When to Apply

- Adding production Fact/Memory verifiers to a frame path.
- Reusing a storage admission API inside a host with a trusted clock.
- Adding source hydration, caching or release revalidation.
- Changing overflow, soft-failure or diagnostic ordering.
- Reviewing a frame assembler that can read multiple collections or source revisions.

## Examples

### Before

```text
let verifier = SharedCompositionVerifier::for_principal(principal);
let source = admission.at(Utc::now()).read(source_id)?;
let first = memory_anchors.find(|anchor| verifier.verify(anchor).is_ok());
release.compare_metadata_only(first)?;
```

### After

```text
let snapshot = frame.admitted_snapshot();
let verifier = snapshot.anchor_verifier(); // collection + read set + trusted clock
validate_anchor_shape(anchor)?;            // malformed input never reaches storage
let source = snapshot.authorize_source(anchor)?; // fresh trusted instant per authorization
verify_complete_range_and_digest(anchor, &source)?;
let outcomes = snapshot.query_all_memory_outcomes();
release.revalidate_with(snapshot.anchor_verifier(), outcomes)?;
```

Known limits remain explicit: external/shared source anchors are not production-verified,
and a legacy anchor that names no document — a minimal Memory `{start, end}` span, or a
Fact stored under the pre-`document_ref` `quote_span` nesting — passes the shape gate but
resolves to no proof, so the frame refuses it by name rather than trusting it; pre-overflow
soft Memory I/O and duplicate pinned-source hydration are tracked performance residuals,
not correctness claims.
