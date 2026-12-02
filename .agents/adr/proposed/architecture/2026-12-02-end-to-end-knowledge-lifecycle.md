# ADR: Knowledge moves one way — production, storage, projection, consumption, feedback, reproduction — with revocation propagating forward and replay bounded per document

Status: proposed — each stage has a record, but none states how a record moves through all six, how a revocation reaches a frame and the derived state behind it, or what replay promises across documents, and the end-to-end path is unexercised before the Stage 1 kernel
Date: 2026-12-02
Scope: The one-way path a Knowledge, Memory or Cognition record takes — production, storage, projection, consumption, feedback, reproduction — the owner record of each stage, the rules that hold at every stage boundary, how a revocation propagates forward to a frame and to derived state, what each kind of replay does and does not promise, and where the Phase 1B pieces sit
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-soft-procedure-slot.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`, `2026-12-02-quarantined-restore-and-external-forgetting.md`, `2026-12-02-stage-2-transfer-validation.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-11-27-dual-store-knowledge-boundary.md`, `2026-11-27-per-document-versioning.md`, `2026-11-21-knowledge-lifecycle.md`, `2026-11-22-knowledge-history-floor.md`, `2026-11-27-derived-knowledge-indexes.md`
Related: `2026-12-02-active-recall-router-capability.md`, `2026-12-02-linked-evidence-hydration.md`, `2026-12-02-routing-trajectory-data-sovereignty.md`

## Problem

Each stage has a record. Nothing says the stages compose. A Fact put — production — lands in `knowledge_entries` — storage — and is read live by the frame — consumption — with no projection in between. A document section lands in Git, is projected to `sections` rows, and is then read. Two routes through the same six stages, and no statement that both are one lifecycle with the same boundary rules; a reader could reasonably conclude the Fact route skips a check.

Revocation is the cross-stage case that fails silently. A revocation is a production write that commits a storage marker. A projection row that indexed the revoked item still exists. A frame in flight may already have read it. A feedback record may cite it. A Mod may have derived a habit from it. Without a stated propagation rule, each stage assumes another one checked.

Replay has three meanings in the delivered substrate — Fact revision replay inside the history floor, document version replay, and a projection rebuild from commit chains — and the new records add two more, reproduction by watermark and reproduction of a produced set by batch digest. A reader cannot tell which "replay" a claim uses, and none of them promises cross-document snapshot isolation.

Feedback closes the loop: a consumer learns an outcome and writes it back. Without the loop stated, feedback becomes a side channel into storage or projection that bypasses production and its admission, anchors and receipts.

## Proposal

**Vocabulary.** This record uses the consumer-neutral vocabulary of `2026-12-02-generic-core-and-consumer-boundary.md`. Stage 5 is "feedback" in the generic sense — an outcome written back — and the consumer that writes it is named only as the consumer.

**Six stages, one direction, one owner record each.**

| Stage | What happens | Owner record | Phase 1A |
|---|---|---|---|
| 1 Production | a write is admitted, validated, anchored, versioned, and answers a receipt — singly or in a batch | `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-batch-production-and-capability-degrade.md` | the four delivered boundaries, the anchor refusals, the revocation operation, the `Supersedes` lineage; the Stage 1 load is the harness fixture producer — the batch identity and receipt are post-gate |
| 2 Storage | the record lands in its authority — Git for documents, SQLite for Facts, Memory and Cognition — with markers for retirement and revocation, a storage-owned validity record for bounded terms (Phase 1B), and history by chain or preimage | `2026-11-27-dual-store-knowledge-boundary.md`, `2026-11-27-per-document-versioning.md`, `2026-11-21-knowledge-lifecycle.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-production-hardening-and-data-control.md` | delivered, plus `revoked_at`; the validity record in Phase 1B |
| 3 Projection | document sections become disposable SQLite rows with a per-document cursor; catch-up on read; rebuild from the chains | `2026-11-27-derived-knowledge-indexes.md` | delivered (S5), read through the narrow reader |
| 4 Consumption | the frame admits, suppresses, loads the hard rules whole, ranks, packs and releases; post-gate an optional routing operation runs over the same substrate, validates a route, hydrates linked evidence and releases through the same re-verification | `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-active-recall-router-capability.md` | `assemble_mind_frame`, in-process; no routing operation |
| 5 Feedback | the consumer writes an outcome back as an ordinary attributed record | `2026-12-02-host-profile-contract.md`, `2026-12-02-knowledge-production-and-admission.md` | ordinary writes only; no automation |
| 6 Reproduction | the same inputs, snapshot, cursor set and `now` yield the same frame; the same produced inputs yield the same digests | `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-batch-production-and-capability-degrade.md` | the watermark; the batch receipt; U5 |

No stage writes backwards. Feedback re-enters at stage 1 and never at storage, projection or consumption. A Mod's output either becomes a host write at stage 1 or stays in `mod_state` (`2026-12-02-mod-lifecycle-and-data-sovereignty.md`).

**Consumption gains an optional routing operation, post-gate.** `route_recall` is a second caller of stage 4's deterministic substrate, not a seventh stage and not a frame stage: admission, one snapshot, suppression, the hard-rule load with its one reserve, ranking, anchor checks, packing and the release re-verification run step for step as `assemble_mind_frame` runs them, and only when that substrate did not halt are the ranked soft candidates — never a rule — presented to a router, validated, hydrated one hop and released through the same re-verification. Its hard part is the frame's `M1`, byte-identical; with overflowing hard rules it makes zero router calls and answers the frame's halt. It is in no Stage 1 arm and is funded by Branch B (`2026-12-02-active-recall-router-capability.md`, `2026-12-02-linked-evidence-hydration.md`). The frame itself gains nothing: `assemble_mind_frame` takes no `MindCapabilities`.

**Trajectory capture is outbound egress, never a backward write.** A routing trajectory — the envelope as sent, the validated decision and the linked evidence's bytes and digests — leaves the kernel for a host-named, per-consumer sink under an egress grant to that sink's destination class and the owner's consent. It is not a stage-1 write, not a Knowledge, Memory or Cognition record, not `mod_state` and not a journal row, and it never re-enters the loop: no read path consults it, no rank changes from it and no frame item is derived from it. It is default off, Phase 1B at the earliest, and `2026-12-02-routing-trajectory-data-sovereignty.md` owns it; this record fixes only its direction — out. An outcome is the opposite case: the consumer's write, and it re-enters at stage 1 like any other.

**Two routes, one lifecycle.** A Fact takes stages 1 → 2 → 4: no projection, because it is read live. A document section takes 1 → 2 → 3 → 4. Memory and Cognition take 1 → 2 → 4. Every route passes the same stage-1 boundary rules and the same stage-4 admission, suppression and anchor checks. The projection is a read-time convenience for documents — disposable and rebuildable — never a second authority.

**Boundary rules — what holds at every arrow.**

- *Into storage:* one boundary per family; a refused write stores nothing; storage grows monotonically — retirement and revocation are markers, never deletes.
- *Into projection:* the projection is disposable; a row exists only if a commit produced it; a cursor never fences a write.
- *Into consumption:* admission before any read; suppression and revocation in the candidate predicate; anchors verified before packing; release re-reads the grants and the snapshot, and in Phase 1B the egress revision (`2026-12-02-egress-policy-and-late-result-revocation.md`). From Phase 1B the predicate also reads a memory record's validity row — `expires_at`, `revoked_at`, `superseded_by` — so a term elapsed, a revoked correction and a superseded one leave the candidate set by the same rule (`2026-12-02-production-hardening-and-data-control.md`); the validity row is the Memory instance of the one suppression rule (`2026-12-02-read-path-supersession-and-revocation.md`). Post-gate a routed pack passes these same checks and its soft selection is a validated sub-list of the authorized candidates; a hop of linked evidence is admitted under the same predicate and consults no index.
- *Into feedback:* attributed to the consumer's principal; never kernel-initiated. A routing trajectory is not a feedback write — it leaves the kernel and never re-enters.
- *Into reproduction:* a pure function of its inputs; no clock read inside the assembly.

**Revocation propagates forward, and the bound is one in-flight frame.**

1. *Stage 1.* A revocation is a write — the revoke operation for a Fact, a tombstone version or a version without the section for a document — attributed and receipted like any write.
2. *Stage 2.* The marker commits: `revoked_at`, a tombstone, an absent section. Nothing is deleted; the history stays readable at its pinned versions.
3. *Stage 3.* Projection rows that indexed the revoked item are not deleted, because the projection is a function of commits; the live predicate excludes them from every candidate set. A cursor behind the head catches up on read, and until it does the predicate still applies at the cursor.
4. *Stage 4.* The frame checks the marker at admission, in the candidate predicate, and again at release, in the release transaction. A revocation that committed before admission yields no item; one that commits between admission and release refuses the frame. No cache or index hit is served after a revocation that committed before the admission check — including the Phase 1B composite cache, whose tuple moves on every tombstone (`2026-12-02-production-hardening-and-data-control.md`). This is the zero-lag definition the assembly record owns; this record says it is the stage-4 instance of a stage-1 event.
5. *Derived state.* Where a Mod derived a habit or relation from the withdrawn item, the same withdrawal marks that derived item in the kernel's derived-item dependency mask, and the frame shields it on the next read, before any recompute — including after a crash that moved a document head before the mask was updated (`2026-12-02-mod-lifecycle-and-data-sovereignty.md`, Phase 1B).
6. *Stage 5.* A feedback record that cites the revoked item is valid history — the feedback happened — and is itself a record with its own lifecycle. A new frame never packs the revoked item through it: a frame item is the feedback record, not the item it quotes.
7. *Stage 6.* A watermark taken before the revocation and re-presented after it is refused, because the snapshot or the knowledge revision moved — a Fact revocation moves `knowledge_rev`, a document revocation moves a cursor, a Memory revocation moves the memory snapshot; it is never answered from the pinned versions. Reproduction is conditional on the state still holding. A produced set re-produced after one of its items was revoked reproduces the same digests and the same revocation marker, because the marker is in the inputs.

**Replay — five meanings, five scopes, one non-promise.**

| Replay | Scope | Promises | Owner |
|---|---|---|---|
| Fact revision replay (`history.revisions.get`) | one Fact, at or above `history_floor_revision` | the payload at revision `n`, or `HISTORY_TRUNCATED` below the floor | `2026-11-21-knowledge-lifecycle.md`, `2026-11-22-knowledge-history-floor.md` |
| Document version replay | one document's chain | every version including the tombstone, immutable | `2026-11-27-per-document-versioning.md` |
| Projection rebuild | one collection | the same rows from the commit chains alone; no per-Mind counter | `2026-11-27-derived-knowledge-indexes.md` |
| Frame reproduction | the documents the frame read, plus the memory snapshot | the same frame for the same watermark, or a refusal | `2026-12-02-mind-frame-deterministic-assembly.md` |
| Set reproduction | one batch per family | the same `item_list_digest` from the same inputs; a replay answers from the record | `2026-12-02-batch-production-and-capability-degrade.md` |

The one non-promise: **no cross-document snapshot isolation.** A watermark is a version vector; a related-document operation is a sequenced publication; a reader may see one document at its new version and another at its old (`2026-11-27-per-document-versioning.md`). A consumer that needs all-or-none reads one document (`2026-12-02-mindframe-consumption-and-delivery-contract.md`).

**Phase 1A and after.** Phase 1A exercises stages 1 to 4 and 6 on the narrow reader, with the consumer's ordinary writes as stage 5 and the Stage 1 asset load as the fixture producer's run through stage 1. Post-gate: S6 widens stage 4 with the layered read, and the soft-procedure slot rides it (`2026-12-02-soft-procedure-slot.md`); after S6 the optional routing operation joins stage 4 over the frame's substrate, with linked-evidence hydration (`2026-12-02-active-recall-router-capability.md`, `2026-12-02-linked-evidence-hydration.md`); S8 adds history, diff and drift review to stage 6; S9 and S10 add peer carriers to stage 4; S11 a read-only provider to stage 3; S12 the restore drill and the lifecycle evaluation (`2026-12-02-gated-knowledge-lifecycle-after-s5.md`). Phase 1B adds the egress check at release (egress record), quarantine restore as a gate before every stage (`2026-12-02-quarantined-restore-and-external-forgetting.md`), the composite cache (hardening record) and the dependency mask on derived state; and routing-trajectory capture, which enters no stage — it leaves (`2026-12-02-routing-trajectory-data-sovereignty.md`). The Stage 2 slices run the same six stages on new surfaces without a kernel change (`2026-12-02-stage-2-transfer-validation.md`).

## Alternatives considered

- **A pipeline object that owns all six stages.** One place to read the order. Rejected: each stage has a delivered owner and its own record; a pipeline object would be a second authority over stage order and a place where a rule silently skips a stage.
- **Let feedback write directly to storage for speed.** Shorter path. Rejected: it bypasses admission, anchoring and the receipt; a consumer's write is admitted like any other, which is the whole of the feedback boundary.
- **Delete projection rows for a revoked item.** Cleaner reads. Rejected: the projection is a function of commits; deleting its rows makes it a second authority with its own state; the predicate is the filter.
- **A revocation event bus that pushes to every stage.** Immediate everywhere. Rejected: undefined in every source and defined out by the hardening record; pulling through the predicate at read time is enough for the one-in-flight bound and adds no second channel.
- **Cross-document snapshot isolation through a Mind-wide lock.** True snapshots. Rejected: the lock the owner forbids and the per-document-versioning record rejects.
- **Serve a re-presented watermark from a cache without checking.** Faster replays. Rejected: a watermark re-presented after a revocation must refuse; serving it would break zero-lag at the cache.
- **Treat the Fact route and the document route as two lifecycles.** Accurate to the code paths. Rejected: they share every boundary rule; calling them two invites divergent admission or anchor rules at the next change.
- **One "replay" operation that covers all five scopes.** One verb. Rejected: five scopes with five owners; a universal replay would promise the isolation no stage delivers.
- **Wait for background recompute of derived state after a retraction.** Cheaper. Rejected: a derived item whose source is withdrawn must be shielded on the next read; the synchronous marker is the rule.
- **Record the loop only as a diagram in the gated lifecycle record.** Less text. Rejected: a diagram cannot carry the propagation bound or the non-promise, and both are the parts a future contributor must confront.
- **A seventh stage for routing, or a routed frame.** One path. Rejected: a route is an optional caller of stage 4's substrate, not a stage; the frame stays zero-provider and a routed pack's hard part is the frame's `M1` (`2026-12-02-active-recall-router-capability.md`).
- **Capture a trajectory as a feedback write.** One loop. Rejected: feedback is an outcome the consumer writes and re-enters at stage 1; a trajectory is the kernel's own outbound bytes, and written back it would make a model's past routing a future frame's input — the self-excitation the router inputs name (`2026-12-02-routing-trajectory-data-sovereignty.md`).

## Acceptance criteria

- A revoked Fact and a revoked document section are absent from every frame, list and search after the revocation commits, and named where the supersession record says.
- A revocation committing before admission yields no item; one committing between admission and release refuses the frame; one committing after release is the consumer's to handle by re-assembling — one in-flight frame is the bound (Track U3).
- A watermark re-presented after a revocation is refused; re-presented before one, it reproduces byte-identically (Track U5).
- A projection rebuild from the commit chains reproduces the same frame from the same watermark.
- A Fact revision replay below the floor answers `HISTORY_TRUNCED`; a document version replay answers the tombstone version.
- No stage writes backwards: a grep finds no path from projection to a storage write, from consumption to any write, or from feedback to projection.
- Two documents in one related operation may be seen at mixed versions by one frame, and the watermark lists each at its own version — stated and tested as a limit, not a defect.
- The Stage 1 asset load is one fixture-producer run per family through stage 1; each arm's load passes against the frozen expected-state manifest — item inventory, bytes, markers and allowed skips — with equality between arms as additional evidence; re-producing the set from the same inputs yields the same digests.
- A retracted source shields its derived items on the next read, before any recompute (Phase 1B).
- A memory record past its term, revoked or superseded is excluded by the candidate predicate through its storage-owned validity row; a payload cannot set or clear that row (Phase 1B).
- Phase 1A contains no egress grant, no quarantine state, no composite cache, no document history face and no peer carrier for the frame (grep-able).
- Post-gate: the routing operation is a caller of stage 4 and not a stage — its hard-part parity row is in the acceptance matrix under the router capability record with this record, and its zero-call row under the router capability record.
- No stage writes backwards, trajectories included: no Knowledge, Memory or Cognition table, `mod_state` or journal row holds a routing trajectory, and no read path, rank or frame item consults one (grep-able).
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner.

## Risks

- **Six stages with six owners can drift.** Mitigation: the boundary rules are stated here, each owner record's acceptance names the arrow it owns, and the evaluation matrix binds the rows.
- **The revocation bound is one in-flight frame, not zero.** Stated (the assembly record's definition); a consumer holding frames longer re-assembles, and the consumption record says so.
- **Catch-up on read means a lagging cursor can serve a frame from an older projection.** Mitigation: the predicate applies at the cursor; the watermark records the cursor; a consumer sees the version it got.
- **Mixed visibility across documents surprises a reader.** Mitigation: the watermark is a version vector and the consumer contract names it as one.
- **Phase 1B adds four pieces to this loop after the gate.** Kept: each has its own record and position; this record fixes where each enters and shapes none of them.
- **A second caller of stage 4's substrate can drift from the frame.** Mitigation: the substrate is the pure part the assembly record already splits from its provider legs, and the hard-part parity row is asserted on every router probe.
