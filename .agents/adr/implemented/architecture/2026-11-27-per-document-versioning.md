# ADR: Versions are per document, never per Mind

Status: implemented — `crates/mindcore-runtime/src/knowledge/store/` publishes each document as its own chain behind one head ref and derives version `n` from that chain alone; `store/batch.rs` and `store/recovery.rs` take one batch decision ref per related operation, roll forward per document and settle a retained `settled/<op_id>` record before the ref is removed, over the `DocumentVersion`/`BatchOutcome` seam in `crates/mindcore-spi/src/knowledge/`
Date: 2026-11-27
Scope: Revision semantics for Knowledge documents, their root, deletion and recreation, conflict detection, and what a related-document operation does and does not guarantee
Related: `2026-11-27-bare-git-knowledge-store.md`, `2026-11-27-derived-knowledge-indexes.md`, `2026-11-27-spoke-knowledge-protocol-gaps.md`, `2026-11-27-machine-owned-knowledge-writes.md`

## Problem

A Mind holds many documents with independent lifetimes. Any shared counter or lock makes unrelated work interfere: a write to document B advances the shared counter, so a caller holding document A's version is told its base is stale although A never changed. The caller re-reads and resends for work it did not do, and every writer in the Mind serialises on one counter.

A Mind-wide counter also puts an internal ordering into a wire field whose contract is per entry: `KnowledgeEntry.revision` is an integer fence and `expected_base_revision` names the base of that one entry (`schemas/data/knowledge-entry.schema.json`). If every document's revision changed when any document changed, the field would stop describing the entry it belongs to.

Two lifecycle questions decide whether the fence is even well defined, and the first draft left both open. A new document has no parent, so "the parent is version n − 1" says nothing about its first version. A `null` fence was described both as "the document is absent" and as "the head, born or not, becomes the parent", which lets a create silently continue an existing chain. Deletion and recreation of the same id were not defined at all.

The first draft also promised that a related-document operation would be all-or-none visible through one multi-ref Git transaction. A ref transaction guarantees rollback during preparation; its publish phase is not a guaranteed all-or-nothing switch, so a crash can leave some heads moved and others not. That promise cannot be kept by an acceptance test, and a false promise is worse than a narrower one.

## Decision

Each Knowledge document has its own linear version chain. Version `n` names the commit at `n` in that document's chain.

- **Root.** A document's first version is a root commit with no parent, at version 1. A create is a compare-and-swap against an **absent** head ref. `expected_base_revision = null` means exactly "no document with this id exists"; if a head exists, including a tombstoned head, the create is refused as an existing entry. A `null` fence never continues an existing chain.
- **Fence.** `expected_base_revision = n` names that document's commit at `n`. A stale fence is answered for that document only, with that document's current version. No other document's version enters the answer.
- **No Mind-wide sequence, lock or fence.** A write to document B does not change, invalidate or serialise a write to document A.
- **Deletion.** Deleting a document appends a **tombstone version**: a commit whose parent is the previous version and whose document state trailer says `deleted`. The head remains at the tombstone. A current read answers not found; history replays every version including the tombstone; the id remains occupied.
- **Recreation is forbidden.** Because the tombstone keeps the head ref, a create under a deleted id is refused exactly as a create under a live id. Reusing an id would make a permanent citation ambiguous; a future reuse policy would need its own record, and this record does not provide one.
- **A related-document operation is a sequenced publication, not an atomic one.** It names its documents and one expected version for each. It publishes each named document as its own version with its own parent, and it does not claim that a reader sees all or none.

The related-document operation has one **decision point**: an immutable batch record listing, for every named document, the target version, the target commit and the expected parent, referenced by one per-operation batch ref created with a must-not-exist compare-and-swap. That single ref creation is the only atomic step. After it exists, the operation moves each named head by its own compare-and-swap, in any order.

The guarantees are exactly these:

1. No document outside the named set moves.
2. Every named document ends at its old version, its new version, or a later version that superseded the new one, never at a partial state.
3. A stale fence refuses at fence resolution, before validation. At the post-staging dependency check, immediately before the decision point, a named dependency that has **already** moved refuses the whole operation with nothing published.
4. After the decision point, the store decides each named document's outcome by **reachability**: a target commit that is the document's current head **or an ancestor of it** is published, even when a later write has superseded it. A target that is not reachable is rolled forward when its expected parent is still current; otherwise it is reported as not published. A decided batch is not abandoned by credential expiry: its credentials are retained until settlement, so a target whose parent is still current is always published by recovery. The caller receives the batch id and a per-document outcome.
5. The settled outcome of every named document is persisted in the retained settled record before the batch record and its ref are removed, so a later head advance cannot turn a published target into a failure or an unpublished one into a success. The batch has exactly two terminal states: `committed` only when every named target is published, `incomplete` otherwise, with the per-document outcomes.
6. A document that was not published is retryable on its own; the caller is not told to retry the whole operation.

A read during or after a failed operation may therefore see one named document at its new version and another at its old one. That is stated, not hidden. A caller that needs all-or-none visibility requires the provider capability of `2026-11-27-storage-agnostic-knowledge-seams.md`; such a publication is refused before any write when the provider cannot supply it.

- **A named dependency is a declaration checked once after staging, not a lock.** The store re-reads each declared dependency's head after staging and immediately before the decision point — before a single write's compare-and-swap, or before a related operation's batch record — and refuses the write when a dependency has already moved. A dependency that moves after that check is **not** prevented: no lock exists, and preventing it would need the Mind-wide fence this record rejects. It is detected after publication as a finding naming the document, the dependency versions the writer declared, and the dependency's current version; the declared versions live in the write intent at S4 — a commit cannot carry them because candidates are composed at `stage` time, before the dependency declaration is resolved, and the frozen seam's `StageRequest` holds no dependency set (iteration 018 compass D19/G3). Rules that cannot be expressed as named versions are findings only. This is the whole promise, and the write path states the same one (`2026-11-27-machine-owned-knowledge-writes.md`).
- **Reads report a version vector.** A multi-document read returns each document's version and does not claim cross-document snapshot isolation. A collection's change surface is that vector, document by document; there is no collection-level counter or "maximum version" hint, because a low-version document changing would not move it.

`GitDocumentStore` implements the chain: `store/publish.rs` performs the single-document compare-and-swap (an absent head for a root, the previous head for a continuation), `store/history.rs` answers the version chain and derives `n` from it, `store/batch.rs` creates the one batch decision ref and its record, and `store/recovery.rs` rolls forward, writes the retained settled record before any cleanup and deletes the batch ref last. No per-Mind counter exists anywhere in the provider.

### Verification

The criteria this record accepted; the chain, fence, decision and settlement checks are what `crates/mindcore-runtime/src/knowledge/` ships today, and the projection-rebuild and write-intent clauses below take effect where the derived index and the S4 write intent land.

- A create on an absent id produces version 1 with no parent; a create on an existing id, live or tombstoned, is refused and leaves the head unchanged.
- Two concurrent creates of one id produce exactly one root; the other is refused as an existing entry.
- Deleting a document appends a tombstone version; a current read answers not found; history replays every version including the tombstone; a create under that id is refused.
- A write to document B does not change document A's version.
- A write to A with a stale version is answered with A's current version; no other document's version appears.
- A related-document operation that fails after the decision point and before its last head move leaves, after restart, every named document at its old or new version; roll-forward completes the documents whose parent is still current, and the response lists each document's outcome, naming the unpublished ones for retry.
- A related-document operation with a stale fence or a named dependency that had already moved at the post-staging check publishes nothing.
- A write is refused only for its own fence or a dependency already moved at that check; a dependency that moves after it does not refuse the write, produces a finding, and leaves the published version standing.
- A decided batch's credentials never expire: a target whose parent is unchanged is published and the batch settles once; a target whose parent moved settles the batch `incomplete` without asking for the whole operation to be retried. *(Revised 2026-11-29 per iteration 018 D27: no TTL exists on the frozen seam — the no-expiry invariant is the commitment.)*
- A target commit published and then superseded by a later version is still reported as `published` by the settlement and the receipt; the batch is `committed` only if every named target is published, and otherwise `incomplete` with that target still listed published and not retryable.
- A batch that settles after a later head advance answers the same per-document outcome after a restart, because the outcome is persisted before the batch record is removed.
- A strict related-document operation on a provider without atomic multi-version publication is refused before any write.
- A projection rebuild reproduces the same versions from the commit chains alone, with no per-Mind counter.
- No batch ref survives settlement: settlement is the batch ref's only retirement. *(Revised 2026-11-29: the TTL clause removed — no TTL exists on the frozen seam.)*

## Alternatives considered

- **One sequence per Mind (the research report's option a).** Viable, and it was the researched recommendation: one counter advances on every commit, every document reports it as its revision, and the counter names the parent. Rejected because an unrelated document write makes every other document's fence stale; because it serialises all writers of a Mind on one counter; because it puts an internal ordering into a per-entry wire field; and because it gives every document in a batch the same version, erasing per-document history.
- **One multi-ref Git transaction as the atomic publication (the previous draft).** Attractive because it needs no second mechanism. Rejected: the publish phase of a ref transaction is not guaranteed atomic across refs, so a crash can leave some heads moved and others not; the promise could only be kept by a provider that offers a stronger primitive, which Git does not.
- **A single shared publication log or ref per collection, so one compare-and-swap publishes the batch.** This would give real atomic visibility. Rejected: every writer of the collection would contend on that one ref, which is the shared write lock the owner forbids, and per-document versions would become positions in that log.
- **Publication objects as the sole authority, with SQLite naming each document's current version.** This would make one publication ref per operation the visibility point and derive heads from it. Rejected: the projection would become the authority for which version is current, and a rebuild would have to enumerate every publication ever made.
- **A per-document version whose parent the server chooses from the head it happens to read (the report's option b as written).** Rejected in that form: the wire value would be a fence that does not name the base, so two writers could succeed from different unseen bases. Adopted only in the corrected form above, where the version names the parent and the server never re-bases.
- **A content-digest fence.** Viable: the parent is named by immutable bytes and any provider can verify it. Rejected because the wire field is a bounded unsigned integer; a digest fence would need a new member and a cohort, and it would lose the ordering history needs, so a counter would be kept beside it anyway.
- **A snapshot token plus a per-document fence.** Rejected: two fences, two failure answers, and the token reintroduces a Mind-wide value readers must obtain.
- **An optimistic multi-version merge of documents.** Rejected: prose sections have no merge semantics the gate can verify, and a merge would invent text no one authored.
- **Allowing recreation of a deleted id.** Convenient for a renamed or replaced document. Rejected: a permanent citation of "document X at version n" would become ambiguous, and an old anchor could resolve into a new document. A rename is a new identity with declared lineage (`2026-11-27-stable-section-identity-and-drift.md`), not a reused one.

## Consequences

- Every document now advances on its own head ref, so unrelated writes no longer touch, invalidate or serialise each other, and a stale fence is answered with that document's version alone. `NULL` is unambiguous: it means the id is absent, and a create against any existing head — live or tombstoned — is refused.
- A related operation is a sequenced publication with one decision point and per-document outcomes: one batch ref is the only atomic step, and every named document ends at its old version, its new version or a later supersession. A reader can observe a mix, and the response says so per document.
- Settlement is ordered for durability: the retained `settled/<op_id>` record is written before any credential is removed and before the batch ref is deleted, so a later head advance cannot rewrite a settled outcome and a rerun after any point completes the remaining steps without writing anything else.
- Deferred to their owning stages: the renamed `expected_base_revision` wire field, the S4 write intent that carries the settled outcome and the declared dependency versions, and the projection rebuild that derives versions from chains (S5). The store supplies the chains, the batch decision and the settled record those stages read.
- **Mixed visibility across documents.** A caller may observe a partially published related operation. Mitigation: the outcome is per document, the batch id names the operation, roll-forward completes what it can, and a strict capability exists for callers that must not observe a mix.
- **A publish failure leaves an unpublished target commit reachable only from the batch record.** Mitigation: the batch ref is retained until every named target is published (its commit is the head or an ancestor) or explicitly failed, its settled outcome is persisted, and only then is the ref removed; the retained settled record keeps the audit after the ref's deletion, because a commit cannot carry a batch trailer on the frozen seam (see the lifetime paragraph of `2026-11-27-bare-git-knowledge-store.md`).
- **A dependency can move between the decision-point check and the compare-and-swap.** No lock is allowed, so that window cannot be closed. Mitigation: the check is the last read before the write, the declared versions are recorded in the write intent (not on the commit — the frozen seam cannot carry them, iteration 018 compass D19/G3), and a move in the window is detected afterwards as a finding rather than being silently accepted or silently refused.
- **Callers may read a related operation as a transaction.** Mitigation: the operation's name and response describe per-document outcomes, and the record states the limit in the decision rather than only in a risk.
- **Tombstones accumulate refs and claims.** Mitigation: a tombstone is one commit and one head ref per deleted document; there is no compaction, and the cost is bounded by deletions, not by writes.
- **The version vector is a larger change surface than a scalar.** Mitigation: it is truthful; each entry is small, and a caller that cares about one document reads that one.

## References

- `crates/mindcore-runtime/src/knowledge/store/publish.rs`, `history.rs`, `batch.rs`, `recovery.rs` — the per-document compare-and-swap, chain reads, batch decision, settlement and roll-forward
- `crates/mindcore-spi/src/knowledge/mod.rs` — `DocumentVersion`, `BatchOutcome`, `DocumentHead`, `PublishOutcome`
- `.agents/specs/architecture/git-store-layout.md` — the write-path state machine, crash windows and recovery order (control checkout)
- `2026-11-27-bare-git-knowledge-store.md` — the ref layout, batch ref lifetime and the audit records
- `2026-11-27-stable-section-identity-and-drift.md` — the rename that is a new identity rather than a reused one
- `2026-11-27-storage-agnostic-knowledge-seams.md` — the frozen seam whose `require_atomic` capability bounds what is promised

## Revisions

- **2026-11-29 — no credential TTL (iteration 018 D27, compass D19/G4).** The frozen seam carries no clock or TTL parameter, so the decided-batch-expiry clauses are replaced by the stronger no-expiry invariant: credentials are retained until settlement, and the two acceptance clauses about TTL are rewritten accordingly.
- **2026-11-29 — declared dependency versions live in the write intent (iteration 018 D27, compass D19/G3).** A candidate commit is composed at `stage` time, before the dependency declaration is resolved, and `StageRequest` holds no dependency set, so the declaration is recorded at S4 and a post-publication move is a finding.
- **2026-11-29 — risk mitigation reconciled with D27.** The `A publish failure leaves an unpublished target commit` mitigation no longer claims a commit batch trailer; the retained settled record carries the audit after the batch ref's deletion.
- **2026-11-29 — promoted from proposed to implemented (iteration 018 D27).** `## Proposal` becomes `## Decision` in present tense, the acceptance criteria are kept as `### Verification`, and `## Risks` folds into `## Consequences`; the six guarantees, the ordering and the terminal states above are unchanged.
