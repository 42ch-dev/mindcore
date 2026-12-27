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
  - mindcore-runtime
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
   that admission. The verifier answers only what this admission resolved, and a miss
   is decided by where it is asked: a Fact miss at assembly refuses by name
   (`UNANCHORED_HARD_RULE`), a Memory miss at assembly excludes the record and lists it
   in `unanchored`, and a miss at release revalidation — Fact or Memory — refuses as a
   moved frame. A verifier `Err` is a source fault, never a miss: it surfaces as the
   fixed bodyless storage error. Do not fill one collection's cache on a composition
   shared by multiple Minds.
2. **Use the frame clock for every source authorization.** Thread the existing trusted
   clock through source admission and sample a fresh instant for each authorization
   operation. Ordinary callers may default to system time, but production frame paths
   must not silently switch clocks.
3. **Validate Fact shape before I/O; the Memory carrier only checks presence and type.**
   Every Fact anchor passes `valid_fact_anchor`, the complete shape gate and refusal
   authority: a positive schema version, a non-empty source id, a named document
   (`collection`, `entry_id`) or the persisted legacy `quote_span` nesting, a positive
   span version, a string section id (or the legacy `null`), `byte_start < byte_end`
   and a 32-character lowercase hex digest. Apply it before resolving a source: a
   malformed Fact anchor that names an unreadable source keeps the named
   malformed-anchor refusal and never becomes a storage error. Accept the legacy
   `quote_span` nesting at that gate and resolve its document member there when the
   namespace names none, so an upgrade does not call a stored anchor malformed. Memory
   has no equivalent gate: `MemoryAnchorCarrier::from_quote_span` reuses
   `SourceAnchorCarrier::from_value`, which requires only present members with the
   right types — a two-member document reference, a `u64` version, a string section
   id, `u64` byte bounds and a string digest. A Memory anchor the Fact gate would
   reject (for example `byte_start >= byte_end`, `version: 0`, a short digest) still
   reaches storage, so Memory validity is settled at resolution instead: the pinned
   document must be in the admitted read set, admission must authorize it, a section
   anchor must hydrate bytes equal to the record body, and a whole-document anchor
   must cover exactly `[0, blob.len())` under a matching digest. Shape validity is not
   a proof: an anchor verifies only when its document reference, its section and the
   authorized source proof all resolve; a Fact otherwise fails closed by name at
   assembly, a Memory record at assembly is excluded and listed as unanchored, and an
   unreadable source surfaces only as the fixed bodyless storage error.
4. **Prove the whole claimed range.** A whole-document anchor must cover
   `[0, blob.len())` and match the pinned digest. A correct digest for a proper subrange
   is not a whole-document proof.
5. **Surface every relevant recorded outcome.** Memory assembly must query all
   recorded anchor outcomes, not stop at the first verified anchor. Release
   revalidation re-asks the new admission's Fact verifier about every Fact its own
   `read_rules` resolved — the `RuleSet` comparison reads stored anchors, never the
   source's answer — and refuses as a moved frame when one no longer proves. It proves
   the exact `(source_id, quote_span, body, revision)` tuple of each Memory item the
   frame actually emits — read from the packed items after retrieval modifiers and the
   M2 budget — against the new admission's verifier, never a freshly recalled record
   that merely shares the id: a `false` answer, or an answer key this admission never
   resolved, is a lost proof, not a cache miss to ignore, and refuses the release as a
   moved frame. An item a modifier dropped or the budget truncated is not emitted and
   so is not asked; a halted frame carries no soft Memory and asks nothing; only a
   source fault stays the fixed bodyless storage error.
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
validate_fact_anchor_shape(fact)?;                // complete gate, Fact only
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
verification failure by name at assembly, as is one that names no document; the same
lost proof at release revalidation instead refuses as a moved frame. A Memory anchor gets
only the presence/type carrier, never that complete gate, so its validity is
established at resolution and an unreadable malformed Memory source is the bodyless
storage error. A minimal Memory `{start, end}` span likewise resolves to no proof.
Pre-overflow soft Memory I/O and duplicate pinned-source hydration are tracked
performance residuals, not correctness claims.
