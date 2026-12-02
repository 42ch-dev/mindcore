# ADR: Superseded and revoked Knowledge is hidden on the read path: Facts keep the forward marker, documents gain a Supersedes lineage, revocation is a separate marker

Status: proposed — the delivered retirement marker is kept unchanged, but the document lineage kind, the revocation marker and the structural conflict rule do not exist until the Stage 1 kernel is built
Date: 2026-12-02
Scope: One read-path suppression rule for both Knowledge shapes and its Memory instance, the revocation-without-replacement marker, the structural and declared-key meaning of `CONFLICT_PENDING` in Phase 1A, and what the assembly reports about what it removed
Related: `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-11-27-hybrid-knowledge-index-strategy.md`, `2026-11-21-knowledge-lifecycle.md`, `2026-11-27-per-document-versioning.md`, `2026-11-28-registered-carrier-cannot-be-superseded.md`

## Problem

A frame must not carry a rule or a fact that a newer one has overturned, and it must not blend two items when it cannot tell which one stands. The delivered substrate solves half of this for one Knowledge shape. A Fact is retired by a forward marker, `knowledge_entries.superseded_by`, which names its same-collection successor; default reads and lists add the live predicate `superseded_by IS NULL`, and an adoption anchor walks the chain to the first live entry (`crates/mindcore-sqlite/src/knowledge.rs`, `supersede_entry`, `resolve_adoption_anchor`). The marker is storage-owned and the row is never deleted (`.agents/specs/data/knowledge-lifecycle.md`).

Four gaps remain. Nothing reports what was suppressed: the live predicate is per row, so no assembly step can name the set it removed. A section in document B that overturns a section in document A is invisible on the read path; lineage exists but feeds drift findings, not filtering. A Fact cannot be withdrawn without a replacement — `supersede_entry` requires a live successor — so "revoked but still stored" is expressible for documents only as a whole-document tombstone. And "same-level authority conflict" presumes an authority model that does not exist.

The product direction stores a backward pointer, `supersedes_ref`, on the active revision and collects the suppressed set from it. That pointer is the transpose of the delivered marker. Storing both would add a second pointer column and a migration to every Fact for no new information.

## Proposal

**Facts keep the forward marker.** No data moves and no marker changes meaning. The suppressed set `S_sup` is every entry id inside the admitted candidate set whose `superseded_by` is set. The assembly materialises that set in one query and reports its members in `completeness_flags.suppressed[]`, which is the only thing the per-row predicate never provided.

**Documents gain one lineage kind.** `LineageKind` has `Rename`, `Move`, `Split` and `Delete` (`crates/mindcore-spi/src/knowledge/mod.rs`). A fifth variant, `Supersedes`, reuses the `LineageBinding` shape unchanged: `from_section` is the overturned section, `to_section` its successor, and `target` is `None` when both live in the source document and `Some` when the successor lives in another document. The successor's write declares the binding in its lineage record, exactly as it declares a rename or a move today, and the existing validator (`crates/mindcore-knowledge/src/store/lineage.rs`) gains one rule: a `Supersedes` binding names exactly one successor section that exists at the declared version. A `Supersedes` binding is retained with the lineage record and produces no drift finding of its own — it is a read-path filter input, not an identity change of the successor document. The retained rows are indexed so that a source section's `Supersedes` bindings are reachable by source on the read path; `lineage_inbound` (`crates/mindcore-sqlite/migrations/0006_derived_views.sql`) is keyed by target today.

**One suppression rule, three instances.** On the read path an item is suppressed when

- it is a Fact whose `superseded_by` is set, or
- it is a document section that a `Supersedes` binding names as source, and the binding's target section is live in the same admitted read set.
- it is a memory record whose storage-owned validity row (Phase 1B, `2026-12-02-production-hardening-and-data-control.md`) carries `revoked_at` or `superseded_by`, or whose `expires_at` is at or before `now` — the Memory instance of the same predicate; `CONFLICT_PENDING` is never set by it, because the row is single and storage-owned.

A target outside the admitted read set suppresses nothing: an invisible successor cannot disclose its existence by removing something else. A suppressed item answers exactly as an absent one on every surface — frame, list and search — and is never replaced by a blank or a stub.

**Revocation is a separate marker, never an overload.** For Facts, `knowledge_entries` gains a nullable storage-owned `revoked_at` in a new migration. A submitted payload cannot set or clear it, exactly as for `superseded_by`; a new store operation revokes an entry without naming a successor; a retired or revoked entry cannot be superseded, adopted from or revoked again; a registered cognition carrier cannot be revoked, by the rule of `2026-11-28-registered-carrier-cannot-be-superseded.md`. The live predicate becomes `superseded_by IS NULL AND revoked_at IS NULL` at every site, the partial live index is rebuilt on the wider predicate, and the owner queries in the write entry are updated in the same change. For documents no new marker is needed: a section is revoked by a new version without it, which the existing `SectionDeleted` drift already names, and a whole document by the delivered tombstone. The row, its payload and its history stay in both shapes. Every Fact write, supersession and revocation also advances the store's monotonic `knowledge_rev`, the watermark member that moves for a Fact so a re-presented watermark never returns a revoked one (`2026-12-02-mind-frame-deterministic-assembly.md`).

**`CONFLICT_PENDING` is structural.** It is set when, and only when, suppression cannot be decided from the stored pointers alone:

- a `Supersedes` binding chain that forms a cycle;
- a source section with two or more live `Supersedes` targets inside the admitted read set;
- a Fact chain whose successor is itself retired or revoked and which does not terminate at a live entry.
- two live items in the admitted read set that share a declared authority key and differ in content digest (below).

Then `completeness_flags.conflict_pending` is `true`, neither side is packed, and `completeness_flags.conflict_ids[]` names them. The pointer cases are decided from stored pointers alone and the declared-key case from stored identity and one digest; the assembly reads no meaning to decide either. Two live items that contradict each other in meaning but share neither a pointer nor a key are both packed: semantic contradiction detection is not claimed and is a Mod or Phase 2 concern.

**The declared authority key.** A same-authority conflict is the case 2.1.1's invariant 2 names and pointers alone cannot see: two live items that both claim the same authority position. The kernel computes a **declared authority key** for every live item from stored identity, never from meaning: for a document rule section `(collection, canonical_path, kind, section_id)`; for a Fact `(collection, entry_type, entry_id)`. Two live items in the admitted read set whose keys are equal and whose content digests differ set `CONFLICT_PENDING` — marked, never blended, with no semantic inference claimed. In Phase 1A the admitted read set is the primary collection and a Fact's `entry_id` is unique among live entries, so the reachable case is the **declared-key read-set fixture**: the Stage 1 fixture producer seeds two live rows into an arm's admitted read set with one key and different digests, beside the document gate and for the benchmark's store only (`2026-12-02-batch-production-and-capability-degrade.md`). It exercises the read predicate and is not a claim that the production write gate permits a duplicate authority — the delivered gate refuses a colliding second head — and that gate's own duplicate-authority refusal is a Phase 1B decision owned by `2026-12-02-knowledge-production-and-admission.md`, at its Phase 1B revision. Cross-collection same-path items and a declared Fact slot are not covered here — their owner is this record's S6 and Phase 1B revisions — and U2 claims exactly the pointer cases plus this key, not all of invariant 2.

**Conflicts are computed at assembly and never stored.** No conflict state is written, no row is deleted and no row is rewritten. `finding_evidence` may record a structural conflict as a finding kind when S8 starts; nothing is stored before then.

**Phase 1A realisation.** The admitted candidate set is the Mind's primary collection before S6, so a `Supersedes` target in a shared collection suppresses nothing before the gate. This is a stated limit, not a rule change; the rule is the same when the admitted read set widens.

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

## Acceptance criteria

- A suppressed Fact and a suppressed document section never appear in any frame, list or search result; each is named in `suppressed[]`.
- An undecidable suppression sets `conflict_pending`, packs neither the source nor its live successors, and names them in `conflict_ids[]`.
- A Fact can be revoked without a successor; afterwards it is absent by id and from every list, its history stays readable, and a put cannot clear the marker.
- A document section removed in a new version is absent from the frame; the previous version's bytes are still reachable at their pinned version.
- A grep-level check shows every `superseded_by IS NULL` predicate site also carries `revoked_at IS NULL`, and `idx_knowledge_entries_live` is defined on the wider predicate.
- A registered cognition carrier cannot be revoked, matching the delivered supersede refusal.
- A `Supersedes` target outside the admitted read set does not suppress a Mind-owned source.
- A write that declares a `Supersedes` binding with a missing or multiply-targeted successor section is refused at the gate.
- Track U's non-contradiction and revocation checks pass 100% on the Stage 1 fixture set, which contains at least one case of each structural conflict and one declared-key conflict — two live rows with one key and different digests set `conflict_pending` and neither is packed — the pair seeded as an admitted read-set fixture beside the write gate, never written through it.
- `.agents/specs/data/knowledge-lifecycle.md` needs no change to its retirement rule; revocation is added beside it.

## Risks

- **Lineage-based suppression across shared collections can leak existence.** Mitigation: the same-read-set rule — a target the caller cannot see suppresses nothing.
- **The revocation marker is missed by one live-predicate site.** The predicate appears in the SQLite knowledge and cognition readers, the write entry's evidence queries and the partial index. Mitigation: the grep-level check is an acceptance criterion and a hidden-row test covers a revoked entry.
- **A new `LineageKind` touches every match on the kind.** `as_str`, `parse`, the validator's shape rules and the drift classification in `crates/mindcore-spoke/src/entry/evidence.rs` all match exhaustively; the compiler finds each site, and the store, batch and recovery writers must accept the retained spelling.
- **A source-first index for `Supersedes` bindings is new work** on the read path. Kept: without it the suppression check scans by target and cannot be bounded.
- **Structural conflicts may be rare on clean data.** Mitigation: the dirty asset set must include each structural case; a clean set makes the criterion vacuous.
- **Contradictory live items with no pointer between them are both packed.** Stated plainly: this record promises pointer-decided suppression, not semantic consistency.
