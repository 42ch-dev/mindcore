---
module: frame-anchor-verification
date: 2026-12-07
last_updated: 2026-12-07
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
different Minds, collections and source revisions. Filling one verifier cache on the
shared principal-wide composition loses the collection and read set that made the
original admission safe. A second failure appears when source authorization calls the
system clock directly: a grant can be live for the host's trusted frame clock and
expired for the storage layer at the same instant.

Anchor verification also shares a result path with hard-rule overflow. A soft Memory
source fault must not replace the hard halt, but deferring the error must not hide a
real normal-budget fault or a fault discovered during release revalidation.

## Guidance

1. **Bind resolution to the admitted snapshot; let the verifier be its answer cache.**
   Resolve Fact and Memory anchors from the snapshot that carries the admitted tenant,
   collection, read set and trusted clock, and record each answer on a cache owned by
   that admission. The verifier answers only what this admission resolved: an unknown
   anchor is a cache miss that refuses. Do not fill one collection's cache on a
   composition shared by multiple Minds.
2. **Use the frame clock for every source authorization.** Thread the existing trusted
   clock through source admission and sample a fresh instant for each authorization
   operation. Ordinary callers may default to system time, but production frame paths
   must not silently switch clocks.
3. **Validate shape before I/O.** Apply the complete Fact/Memory anchor shape gate
   before resolving a source. A malformed anchor that names an unreadable source must
   keep the named malformed-anchor refusal, not become a storage error. Accept the
   persisted pre-`document_ref` Fact `quote_span` nesting at that gate — including its
   `section_id: null` — and resolve its document member there when the namespace names
   none, so an upgrade does not call a stored anchor malformed. Shape validity is not a
   proof: such an anchor verifies only when the nested document reference, its section
   and the authorized source proof all resolve, and otherwise fails closed by name.
4. **Prove the whole claimed range.** A whole-document anchor must cover
   `[0, blob.len())` and match the pinned digest. A correct digest for a proper subrange
   is not a whole-document proof.
5. **Surface every relevant recorded outcome.** Memory assembly must query all
   recorded anchor outcomes, not stop at the first verified anchor. Release
   revalidation must re-ask the new admission's verifier about every record the frame
   selected, before comparing metadata: a record that answered `false` or a key this
   admission never resolved is a lost proof, not a cache miss to ignore, and refuses the
   release. Only a source fault stays the fixed bodyless storage error.
6. **Keep hard and soft failure ordering explicit.** Hard-rule overflow returns the
   hard part and diagnostics even when soft Memory verification would fail. Normal
   budget still propagates source faults as the fixed bodyless storage error.
7. **Test the trust boundaries, not accessor shape.** Use valid positive controls plus
   cross-tenant, stale revision, wrong span/digest, malformed-plus-unreadable,
   advancing-clock, later-anchor and release-time fault cases. Assert decoded output
   fields and bodyless failures rather than serialized substrings or `is_none()`.

## Why This Matters

Admission is the authority boundary. A verifier cache shared across Minds can accept
another tenant's bytes; authorization that switches clocks can reject a grant the host
still considers live; resolution that reports only the first success can hide a later
fault. These are correctness failures, not cache optimizations.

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
validate_anchor_shape(anchor)?;                   // malformed input never reaches storage
snapshot.resolve_anchors(&anchors).await?;        // answers on this admission's cache
let verifier = snapshot.anchor_verifier();        // answer surface, not authority
let source = snapshot.authorize_source(anchor)?;  // fresh trusted instant per authorization
verify_complete_range_and_digest(anchor, &source)?;
let outcomes = snapshot.query_all_memory_outcomes();
release.revalidate_with(verifier, outcomes)?;
```

Known limits remain explicit: external/shared source anchors are not
production-verified. A persisted pre-`document_ref` Fact anchor under the legacy
`quote_span` nesting is accepted by the shape gate, but it proves only when the nested
document reference, a resolvable section and an authorized source proof are all
present; among anchors that pass that gate, a `section_id: null` or another member
the typed carrier cannot parse stays shape-valid and is refused through the
verification failure by name, as is one that names no document. A minimal Memory
`{start, end}` span likewise resolves to no proof. Pre-overflow soft Memory I/O and
duplicate pinned-source hydration are tracked performance residuals, not correctness
claims.
