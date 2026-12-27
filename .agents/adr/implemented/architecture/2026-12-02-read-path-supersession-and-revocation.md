# ADR: Superseded and revoked Knowledge is hidden on the read path: Facts keep the forward marker, documents gain a Supersedes lineage, revocation is a separate marker
Status: implemented — sole standing record after proposed twin removal under 2026-12-26 scope pruning
Date: 2026-12-02
Related: `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md` (rejected), `2026-11-27-hybrid-knowledge-index-strategy.md`, `2026-11-21-knowledge-lifecycle.md`, `2026-11-27-per-document-versioning.md`, `2026-11-28-registered-carrier-cannot-be-superseded.md`

## Problem

A frame must not carry a rule or a fact that a newer one has overturned, and it must not blend two items when it cannot tell which one stands. The delivered substrate solves half of this for one Knowledge shape. A Fact is retired by a forward marker, `knowledge_entries.superseded_by`, which names its same-collection successor; default reads and lists add the live predicate `superseded_by IS NULL`, and an adoption anchor walks the chain to the first live entry (`crates/mindcore-sqlite/src/knowledge.rs`, `supersede_entry`, `resolve_adoption_anchor`). The marker is storage-owned and the row is never deleted (`.agents/specs/data/knowledge-lifecycle.md`).

Four gaps remain. Nothing reports what was suppressed: the live predicate is per row, so no assembly step can name the set it removed. A section in document B that overturns a section in document A is invisible on the read path; lineage exists but feeds drift findings, not filtering. A Fact cannot be withdrawn without a replacement — `supersede_entry` requires a live successor — so "revoked but still stored" is expressible for documents only as a whole-document tombstone. And "same-level authority conflict" presumes an authority model that does not exist.

The product direction stores a backward pointer, `supersedes_ref`, on the active revision and collects the suppressed set from it. That pointer is the transpose of the delivered marker. Storing both would add a second pointer column and a migration to every Fact for no new information.

## Decision

Supersession and revocation are separate markers. Suppressed items are omitted and named via `SuppressionReason::{Superseded, Revoked, SupersededAndRevoked}` in `suppressed_reasons` (`I-000241`), undecidable suppression sets `conflict_pending` and packs neither side, and a Fact may be revoked without a successor. `Mind::knowledge_supersede` and `Mind::knowledge_revoke` return `KnowledgeRetireOutcome`, guard registered carriers (`carrier_cannot_be_revoked`), and refuse reserved document entries (`spec.` id prefix or `spec` type). Document versions retain pinned historical bytes. Live predicates and their index include `revoked_at`, out-of-scope successors do not suppress owned sources, and malformed `Supersedes` bindings are refused.

The Stage 1 Track U fixture result remains unshipped and is not marked complete here.

### Implementation evidence

- `crates/mindcore-sqlite/src/knowledge.rs::{supersede_entry,revoke_entry}`
- `crates/mindcore-sqlite/src/minds.rs::carrier_cannot_be_revoked`
- `crates/mindcore-runtime/src/mind.rs::{knowledge_supersede,knowledge_revoke,KnowledgeRetireOutcome}`
- `crates/mindcore-spi/src/frame.rs::{SuppressionReason,suppressed_reasons}`
- `crates/mindcore-runtime/src/knowledge/store/lineage.rs`
- `crates/mindcore-runtime/tests/frame_reader.rs`

## Alternatives considered

- **Store the product's backward `supersedes_ref` on the active revision.** Matches the written algorithm. Rejected: it is the transpose of the delivered forward marker; it adds a second pointer column, a migration of every Fact and a second chain to keep consistent for no new information.
- **A `supersedes:` metadata key on documents.** No lineage change. Rejected: metadata keys are a closed list, so this is a grammar change with a compiler version bump and a projection rebuild of every stored document.
- **Suppress through the drift findings.** Reuses `FindingKind`. Rejected: findings are a review input computed per document version, not a read filter, and nothing on the read path consults them.
- **A reserved `status` value, `revoked`.** No schema change. Rejected: `status` is payload-owned, and the lifecycle record's rule is that the marker is storage-owned — a submitted payload must not be able to revoke or un-revoke.
- **Overload `superseded_by` with a sentinel to mean revocation.** One column. Rejected: it rewrites the meaning of a delivered marker that the lifecycle record defines as naming a replacement.
- **Store conflicts as a state on the rows.** Faster reads. Rejected: storage grows monotonically and nothing is rewritten; a conflict is a property of one assembly's candidate set, not of a row.
- **A positive authority taxonomy beyond the declared key — inferred slots, weights, or a semantic comparison.** Detects more conflicts. Rejected for Phase 1A: the declared key needs no vocabulary beyond stored identity, and anything that reads meaning to find a conflict is the semantic detection no record claims; a richer taxonomy is Phase 1B work with its own record.
- **Semantic contradiction detection now.** Rejects real contradictions. Rejected: unsolved, and claiming it on a dirty set built to contain contradictions would be an overclaim.
- **Delete retired or revoked rows.** Simplest read path. Rejected: the lifecycle record forbids it, and the history is the evidence.
- **Documents-only revocation in Phase 1A.** No new column. Rejected: a withdrawn Fact with no replacement could not be expressed, and the benchmark's revoked-but-present cases would cover one Knowledge shape only.

## Consequences

- **Lineage-based suppression across shared collections can leak existence.** Mitigation: the same-read-set rule — a target the caller cannot see suppresses nothing.
- **The revocation marker is missed by one live-predicate site.** The predicate appears in the SQLite knowledge and cognition readers, the write entry's evidence queries and the partial index. Mitigation: the grep-level check is an acceptance criterion and a hidden-row test covers a revoked entry.
- **A new `LineageKind` touches every match on the kind.** `as_str`, `parse`, the validator's shape rules and the drift classification in `crates/mindcore-runtime/src/spoke/entry/evidence.rs` all match exhaustively; the compiler finds each site, and the store, batch and recovery writers must accept the retained spelling.
- **A source-first index for `Supersedes` bindings is new work** on the read path. Kept: without it the suppression check scans by target and cannot be bounded.
- **Structural conflicts may be rare on clean data.** Mitigation: the dirty asset set must include each structural case; a clean set makes the criterion vacuous.
- **Contradictory live items with no pointer between them are both packed.** Stated plainly: this record promises pointer-decided suppression, not semantic consistency.

The former proposed twin was deleted under `.agents/adr/implemented/process/2026-12-26-v03-scope-pruning-and-adr-cleanup.md`; unshipped criteria remain incomplete and are not marked done here.
