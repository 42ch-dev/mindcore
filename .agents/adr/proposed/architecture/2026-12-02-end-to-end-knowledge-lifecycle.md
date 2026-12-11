# ADR: Knowledge moves one way — production, storage, projection, consumption, feedback, reproduction — with revocation propagating forward and replay bounded per document
Status: proposed — the delivered subset is recorded in the same-name implemented record; unfinished acceptance remains here
Date: 2026-12-02
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-soft-procedure-slot.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`, `2026-12-02-quarantined-restore-and-external-forgetting.md`, `2026-12-02-stage-2-transfer-validation.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-11-27-dual-store-knowledge-boundary.md`, `2026-11-27-per-document-versioning.md`, `2026-11-21-knowledge-lifecycle.md`, `2026-11-22-knowledge-history-floor.md`, `2026-11-27-derived-knowledge-indexes.md`, `2026-12-02-active-recall-router-capability.md`, `2026-12-02-routing-trajectory-data-sovereignty.md`

## Problem

Each stage has a record. Nothing says the stages compose. A Fact put — production — lands in `knowledge_entries` — storage — and is read live by the frame — consumption — with no projection in between. A document section lands in Git, is projected to `sections` rows, and is then read. Two routes through the same six stages, and no statement that both are one lifecycle with the same boundary rules; a reader could reasonably conclude the Fact route skips a check.

Revocation is the cross-stage case that fails silently. A revocation is a production write that commits a storage marker. A projection row that indexed the revoked item still exists. A frame in flight may already have read it. A feedback record may cite it. A Mod may have derived a habit from it. Without a stated propagation rule, each stage assumes another one checked.

Replay has three meanings in the delivered substrate — Fact revision replay inside the history floor, document version replay, and a projection rebuild from commit chains — and the new records add two more, reproduction by watermark and reproduction of a produced set by batch digest. A reader cannot tell which "replay" a claim uses, and none of them promises cross-document snapshot isolation.

Feedback closes the loop: a consumer learns an outcome and writes it back. Without the loop stated, feedback becomes a side channel into storage or projection that bypasses production and its admission, anchors and receipts.

## Proposal

The standing decision and implementation evidence for the delivered subset are in
`../../implemented/architecture/2026-12-02-end-to-end-knowledge-lifecycle.md`. That record is authoritative for what runs now. This record retains only the unfinished proposal and acceptance below.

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

- The Stage 1 asset load is one fixture-producer run per family through stage 1; each arm's load passes against the frozen expected-state manifest — item inventory, bytes, markers and allowed skips — with equality between arms as additional evidence; re-producing the set from the same inputs yields the same digests.
- A retracted source shields its derived items on the next read, before any recompute (Phase 1B).
- A memory record past its term, revoked or superseded is excluded by the candidate predicate through its storage-owned validity row; a payload cannot set or clear that row (Phase 1B).
- Phase 1A contains no egress grant, no quarantine state, no composite cache, no document history face and no peer carrier for the frame (grep-able).
- No stage writes backwards, trajectories included: no production boundary writes a trajectory, no trajectory is read back for ranking or assembly, and no storage or projection stage writes backwards.
- The unfinished lifecycle criteria above appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner; delivered criteria belong to the same-name implemented record.

## Risks

- **Six stages with six owners can drift.** Mitigation: the boundary rules are stated here, each owner record's acceptance names the arrow it owns, and the evaluation matrix binds the rows.
- **The revocation bound is one in-flight frame, not zero.** Stated (the assembly record's definition); a consumer holding frames longer re-assembles, and the consumption record says so.
- **Catch-up on read means a lagging cursor can serve a frame from an older projection.** Mitigation: the predicate applies at the cursor; the watermark records the cursor; a consumer sees the version it got.
- **Mixed visibility across documents surprises a reader.** Mitigation: the watermark is a version vector and the consumer contract names it as one.
- **Phase 1B adds four pieces to this loop after the gate.** Kept: each has its own record and position; this record fixes where each enters and shapes none of them.
- **A second caller of stage 4's substrate can drift from the frame.** Mitigation: the substrate is the pure part the assembly record already splits from its provider legs, and the hard-part parity row is asserted on every router probe.
