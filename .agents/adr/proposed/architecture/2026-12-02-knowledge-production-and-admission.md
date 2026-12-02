# ADR: Every Knowledge, Memory and Cognition write enters through one admitted boundary, answers a receipt, and feedback is an ordinary write

Status: proposed — the four write boundaries ship, but the rule that they are the whole production surface, the receipt each must answer, the two admission shapes and the feedback boundary have no tracked home, and the revocation operation and Supersedes lineage they rely on do not exist until the Stage 1 kernel is built
Date: 2026-12-02
Scope: Who writes each Knowledge, Memory and Cognition record and through which boundary; what admission means at each boundary; how a write is versioned, superseded or revoked; what every write answers; and where feedback enters — as an attributed write, never as a kernel learning rule; every word is the consumer-neutral vocabulary
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-11-27-machine-owned-knowledge-writes.md`, `2026-11-27-dual-store-knowledge-boundary.md`, `2026-11-27-per-document-versioning.md`, `2026-11-21-knowledge-lifecycle.md`, `2026-11-19-cognition-carrier.md`, `2026-11-21-absorb-decision-log.md`

## Problem

The delivered substrate has four write paths, each correct on its own: the controlled document entry — admit, fence, validate, stage, check dependencies, publish, project, answer (`2026-11-27-machine-owned-knowledge-writes.md`); the Fact put behind `MindKnowledgePort::put`; the Memory candidate-then-review fold (`capture`, `review`); and the Cognition append that `deliberate` settles onto the carrier (`append_cognition`). What has no tracked home is the rule that these four are the entire production surface and nothing else writes, and what each must answer when it is done.

Three gaps follow. A document write answers a receipt (`write_receipt`: `committed`, `in_flight`, `incomplete`, `unknown`); a Fact put answers a revision; `review` answers a settled receipt or `OUTCOME_UNCERTAIN`; `deliberate` answers a `judgment_id`. The material for one uniform rule exists on every path, but no record states it, so the next production path will answer a bare success. The product direction names two admission modes, `ManualGate` and `AutoAdmit`, and nothing maps them onto the delivered shapes — Memory is already gated by candidate and review, Knowledge is already direct through the gate — so each consumer will invent a third. And feedback has no stated entry: a consumer's terminal outcomes must land somewhere, and without a decision it becomes a kernel `learn()` or a fifth writer.

Two smaller questions compound it. Supersession and revocation are writes — the supersession record fixes their markers, but not who writes them. And a `DistillationMod` produces Knowledge-shaped bytes: whether that is a Mod write or a host write decides whether the kernel grows an unattributed author.

The earlier design input adds a three-state gate, `Captured → Adopted → Active`, and a post-import correction flow; neither has a delivered counterpart, and neither may be read as delivered.

## Proposal

**Vocabulary.** This record uses the consumer-neutral vocabulary of `2026-12-02-generic-core-and-consumer-boundary.md`: an outcome is an attributed Memory record; a settlement key is a boundary's idempotency key; admission has two shapes; a state update is the explicit `now` and watermark. No consumer's verb appears below.

**One boundary per family, and no fifth.**

| Family | Boundary | Admission | Answers |
|---|---|---|---|
| Knowledge document | the controlled entry: admit, resolve the target collection, fence, validate, stage, check dependencies, publish, project (`crates/mindcore-spoke/src/entry/{gate,split,intent,receipt,sweep}.rs`) | a write grant on the exact target collection, named by `document_ref` or the primary collection | `write_receipt` — `committed`, `in_flight`, `incomplete` or `unknown` — with version and commit per document |
| Knowledge Fact | `MindKnowledgePort::put` → `write_entry` (`crates/mindcore-sqlite/src/knowledge.rs`) | one live grant covering both `knowledge_write` and `knowledge_read`; compare-and-swap on `expected_base_revision` | the stored entry with its revision, or the store's own refusal code |
| Memory record | `capture` stages a candidate; `review` consumes it — `promote`, `fragment`, `drop` or `dismiss` | the `capture` grant, then `review` and `records_write` over the candidate | `{status, candidate_id}` per candidate; the settled receipt on review |
| Cognition record | `deliberate` → `append_cognition` on the carrier's `cognition_records` | a live `recall` grant and the unsettled-intent withhold | `{status, verdict, judgment}` with `judgment_id` and `mind_state_version` |

**A write answers a receipt, never a bare success.** Every successful write names the identity it committed — version and commit for a document, revision for a Fact, record ids and a settled receipt for Memory, `judgment_id` for Cognition — and an uncertain outcome answers `OUTCOME_UNCERTAIN` or the document receipt's `unknown`, never a guessed success. Every path behaves this way today (`2026-11-27-machine-owned-knowledge-writes.md`, `2026-11-21-absorb-decision-log.md`); this record makes it the contract every new production path owes.

**Admission has exactly two shapes.** *Direct through the gate*: the caller is admitted, the write is validated, and on success it is live at once — documents and Facts. *Candidate then review*: the caller is admitted, the write stages a candidate, and a second admitted decision makes it live — Memory. `AdmissionPolicy`'s two values map onto these: `ManualGate` is candidate then review; `AutoAdmit` is direct through the gate. Both shapes are admitted; `AutoAdmit` is never an unauthenticated write, because the boundary reads the caller's live grant before any claim, revision or head is touched. Which asset class uses which shape is a Host Profile decision (`2026-12-02-host-profile-contract.md`); this record owns the two shapes and that no third exists. In Phase 1A Memory stays candidate then review and Knowledge stays direct: no asset class changes shape before the gate.

**A stream against the release check.** `ContinuousStream` is an update mode, not an admission shape. A stream's writes are each an admitted write with its own receipt; a frame's release transaction re-reads the grants and the snapshot once per frame whatever the stream's mode; a stream never holds a frame open (`2026-12-02-mindframe-consumption-and-delivery-contract.md`).

**The three-state gate is recovered prior design input, not a Phase 1A shape.** The earlier design gates every asset through `Captured → Adopted → Active`, where only `Active` items enter a frame and `Adopted` items are preview-only. The delivered substrate has two states — a candidate and a live record — and no preview-only admitted state. Phase 1A keeps the two shapes above. A consumer that needs a preview-only state — its isolated trial before activation — is Phase 1B and is `2026-12-02-production-hardening-and-data-control.md`'s. What the two models share holds in both: only a live record enters a frame, because the frame's candidate predicate is the live predicate (`2026-12-02-read-path-supersession-and-revocation.md`).

**Anchors are refused at the boundary.** The anchor shape and the carrier per family are `2026-12-02-provenance-anchors-across-kmc.md`. The production side is one sentence: each of the four boundaries refuses an anchor-less write by name, and a refused write stores nothing.

**Supersession and revocation are writes through the same boundary.** The markers are `2026-12-02-read-path-supersession-and-revocation.md`'s; this record fixes the writer:

- a Fact supersedes its target only through `supersede_entry`, reached by a put that names the target; a submitted payload never sets or clears `superseded_by`;
- a Fact is revoked by a new store operation reached through `MindKnowledgePort`, requiring `knowledge_write`, that writes `revoked_at` and nothing else;
- a document section supersedes another when the successor's version declares a `Supersedes` lineage binding in its lineage record, validated at the gate like every other binding (`crates/mindcore-knowledge/src/store/lineage.rs`);
- a document section is revoked by a new version that omits it; a document is revoked by a tombstone version.

No second writer exists for any marker. A maintenance job that repairs a projection writes no marker; a Mod writes none; a host shell writes none except through the boundary.

**Feedback is an ordinary write, never a kernel learning rule.** A consumer that learns an outcome writes it through the boundaries above under its own principal: as a Memory record (an episode), as a successor or revoking Fact, or as a successor document version. In the generic vocabulary this is the outcome row of `2026-12-02-generic-core-and-consumer-boundary.md`. The kernel exposes no `learn`, no `reinforce` and no feedback port, and no read path consults an outcome to change a rank. How a consumer settles an outcome — its finality, its reversal rule, its settlement key — is the Profile's (`2026-12-02-host-profile-contract.md`) and the hardening record's; to the core a settlement is an attributed write whose idempotency key is the consumer's settlement key, stored as an ordinary Memory record, and no dedicated ledger table is added. What the consumer writes, when, and how often is the Profile's rule; where it enters is here.

**A DistillationMod proposes; the host disposes.** `mod-manual-ingest` and any later `DistillationMod` is not a writer. It produces candidate Knowledge bytes and hands them to the host, which submits them through the ordinary boundary under its own principal (`2026-12-02-mod-lifecycle-and-data-sovereignty.md`). There is no import path to bypass: the absence is structural, not procedural (`.agents/specs/architecture/knowledge-tenant-authority.md` §5.3). The dual-store rule holds unchanged: no internal conversion promotes a Memory record into a document (`2026-11-27-dual-store-knowledge-boundary.md`). Post-import correction — splitting or merging an entity, fixing a speaker, reclassifying — is in Phase 1A an ordinary supersede-or-revoke write per item; the preview-then-recompute flow the earlier design describes needs derived state and is Phase 2 (`2026-12-02-batch-production-and-capability-degrade.md`).

**Many writes are one batch per family.** When a host produces many items at once — a large asset load, a session's memory flush — they go through the same boundary under one batch identity, with per-item anchors, derived request ids and one receipt (`2026-12-02-batch-production-and-capability-degrade.md`). A batch adds no boundary and skips no check. A tenant's pool is one connection (`.agents/specs/architecture/knowledge-tenant-authority.md` §1.5), so a batch's writes serialise with every other write of that tenant: a document batch holds the write window per document, and a Fact, Memory or Cognition batch is sequential on that connection by construction.

**Versioning is the family's own, and production never chooses it.** Documents: one linear chain per document, version `n` is the commit at `n` (`2026-11-27-per-document-versioning.md`). Facts: an integer revision with the preimage captured by trigger and replay inside the history floor (`2026-11-21-knowledge-lifecycle.md`). Memory: a review projects records with their own revisions, and a replay answers the recorded outcome (`2026-11-21-absorb-decision-log.md`). Cognition: append-only rows under `cognition_head_seq` (`2026-11-19-cognition-carrier.md`). The boundary assigns the version; a caller names only the fence it read.

**Phase 1A and after.** Phase 1A builds nothing new on the write side beyond what the mechanism and batch records name — the anchor refusals, the revocation operation, the `Supersedes` lineage kind, the batch identity and receipt. `AdmissionPolicy`, `StateUpdateMode` and the `Capabilities` degrade stay names; the `Batch` degrade is the batch record's. Phase 1B adds the first consumer's feedback automation, a preview-only admitted state and the long-context engine's evaluation (`2026-12-02-production-hardening-and-data-control.md`); none of it changes a boundary.

## Alternatives considered

- **A kernel `learn(outcome)` operation.** One entry for feedback. Rejected: a kernel that changes a rank from an outcome is a learning rule in Layer A, which `2026-12-02-zero-mod-core-kernel-boundary.md` excludes; it would also hand the treatment arm the state-machine advantage Stage 1 must deny it.
- **A `LearningRuleMod` in Layer B.** The earlier design's fourth slot. Rejected: 2.1.1 moves the learning rules to the consumer's Profile, and the kernel boundary record already refuses the placement; the production side of that refusal is that feedback enters as a write.
- **A fifth write path for Mods.** Lets a Mod persist what it distilled. Rejected: a Mod writing Knowledge directly is an unattributed author; the dual-store record forbids pipeline-authored documents; the host submits under its principal and owns the content.
- **An import path for bulk loads.** Faster ingestion. Rejected: the store has no import path by structure (`knowledge-tenant-authority.md` §5.3); a bulk load is many writes through the one gate, which is what the batch record makes cheap.
- **One uniform write operation for all four families.** One surface to learn. Rejected: the lifecycles differ — chain, revision, candidate, append — and a uniform operation would be a lowest common denominator that hides the receipt each family owes.
- **Adopt the three-state gate in Phase 1A.** `Captured`, `Adopted`, `Active` for every asset. Rejected: no delivered preview-only state exists; Memory's candidate already is the review point, documents already pass a total gate; a preview-only state is Phase 1B with the consumer's isolated trial.
- **Make every family candidate then review.** Uniformly cautious. Rejected: documents already pass a deterministic gate that rejects totally and names every rule with its byte range; a human review on top doubles the human cost for no new guarantee. Memory's review exists because a capture is a model's proposal.
- **Make Memory direct through the gate now.** `AutoAdmit` everywhere. Rejected for Phase 1A: the candidate is the only place a human sees a memory before it is recallable; the Game Profile's `AutoAdmit` is a Stage 2A decision with its own test, not a Phase 1A change.
- **Payload-settable markers.** `superseded_by` and `revoked_at` in the submitted JSON. Rejected: a submitted payload must not be able to retire or revoke; the lifecycle record makes the marker storage-owned (`2026-11-21-knowledge-lifecycle.md`).
- **A feedback table the kernel reads at rank time.** Keeps feedback out of the ledgers. Rejected: a table the ranker consults is a learning rule by another name, and it would be a second home for what is already a Memory record or a Fact.
- **A dedicated settlement table in the core.** Rejected: an outcome is an episode the Memory boundary already admits; a consumer's settlement key is that write's idempotency key; a table the kernel reads would be the learning rule this record refuses, and the consumer's settlement verbs would enter a core data model.
- **Receipts only for documents.** The other paths are "simple". Rejected: the uncertain-outcome problem is the same on every path; Memory and Cognition already carry the material (`OUTCOME_UNCERTAIN`, `judgment_id`); the contract is to answer it, uniformly.
- **A Mind-wide version the write entry assigns.** One number per Mind. Rejected: `2026-11-27-per-document-versioning.md` rejects the shared counter; restated here only to say that production never chooses a version at all.

## Acceptance criteria

- A grep-level check finds exactly four production boundaries and no fifth: the document entry, `write_entry`, `capture` with `review`, and `append_cognition` behind `deliberate`.
- Every successful write answers its family's committed identity; an uncertain outcome answers `OUTCOME_UNCERTAIN` or the document receipt's `unknown`, never a success.
- An anchor-less write at each of the four boundaries is refused by name and stores nothing; a tampered anchor fails hydration and the item is never packed.
- Only a live record enters a frame: a pending candidate and an unreviewed capture never do.
- A Fact put cannot set or clear `superseded_by` or `revoked_at`; the revoke operation requires `knowledge_write` and writes only `revoked_at`; a `Supersedes` binding with a missing or multiply-targeted successor is refused at the gate and publishes nothing.
- No kernel operation named `learn`, `reinforce` or equivalent exists, and a grep finds no rank-time read of an outcome or a feedback table.
- An outcome fed back reaches storage as an ordinary Memory record whose idempotency key is the consumer's settlement key; no dedicated settlement table exists in the core, and no consumer's settlement verb appears in a core signature or data model.
- A DistillationMod's output reaches storage only as a host-attributed write through one of the four boundaries; no import path exists.
- A direct-through-the-gate write without a covering live grant is refused with `NOT_AUTHORIZED` before any claim, revision or head is read; `AutoAdmit` is never an unauthenticated write.
- Memory stays candidate then review and Knowledge stays direct in Phase 1A; no asset class changes admission shape, and no preview-only state exists, before the gate.
- A stream's write that lands after a frame's release appears on the next frame, never on the released one.
- A maintenance job that repairs a projection writes no retirement or revocation marker.
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner.

## Risks

- **The two admission shapes may not fit a future asset class.** Mitigation: a third shape is a new record; the Host Profile record names the mapping per class and cannot add a shape.
- **A Fact supersession requires the successor's put to name its target.** A writer that forgets creates a sibling, not a successor, and nothing detects it until a pointer exists. Mitigation: the successor names its target explicitly; a sibling with no pointer is both packed, as the supersession record states.
- **Feedback as ordinary writes means the kernel cannot tell an outcome record from any other record.** Kept: the distinction is the consumer's; a kernel that classified feedback would be reading intent, which is the learning rule this record refuses.
- **The uniform receipt contract states behaviour that is delivered, not newly built.** A path that answers less today owes more. Mitigation: acceptance names each family's identity, and a new production path is refused review until it answers one.
- **`AutoAdmit` as "direct through the gate" narrows the product term to what the kernel can honour.** Kept and stated: `ContinuousStream` is an update mode, not an admission shape, and both are admitted.
- **The three-state gate may be what a consumer actually needs.** Stated: the preview-only state is Phase 1B in the hardening record; nothing here precludes it, and nothing here pretends it exists.
