# ADR: Every Knowledge, Memory and Cognition write enters through one admitted boundary, answers a receipt, and feedback is an ordinary write
Status: implemented — sole standing record after proposed twin removal under 2026-12-26 scope pruning
Date: 2026-12-02
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-consumption-acceptance-and-evaluation.md` (rejected), `2026-12-02-gated-knowledge-lifecycle-after-s5.md` (rejected), `2026-11-27-machine-owned-knowledge-writes.md`, `2026-11-27-dual-store-knowledge-boundary.md`, `2026-11-27-per-document-versioning.md`, `2026-11-21-knowledge-lifecycle.md`, `2026-11-19-cognition-carrier.md`, `2026-11-21-absorb-decision-log.md`, `2026-12-02-active-recall-router-capability.md`, `2026-12-02-write-path-delta-sensor.md` (rejected), `2026-12-02-routing-trajectory-data-sovereignty.md` (rejected)

## Problem

The delivered substrate has four write paths, each correct on its own: the controlled document entry — admit, fence, validate, stage, check dependencies, publish, project, answer (`2026-11-27-machine-owned-knowledge-writes.md`); the Fact put behind `MindKnowledgePort::put`; the Memory candidate-then-review fold (`capture`, `review`); and the Cognition append that `deliberate` settles onto the carrier (`append_cognition`). What has no tracked home is the rule that these four are the entire production surface and nothing else writes, and what each must answer when it is done.

Three gaps follow. A document write answers a receipt (`write_receipt`: `committed`, `in_flight`, `incomplete`, `unknown`); a Fact put answers a revision; `review` answers a settled receipt or `OUTCOME_UNCERTAIN`; `deliberate` answers a `judgment_id`. The material for one uniform rule exists on every path, but no record states it, so the next production path will answer a bare success. The product direction names two admission modes, `ManualGate` and `AutoAdmit`, and nothing maps them onto the delivered shapes — Memory is already gated by candidate and review, Knowledge is already direct through the gate — so each consumer will invent a third. And feedback has no stated entry: a consumer's terminal outcomes must land somewhere, and without a decision it becomes a kernel `learn()` or a fifth writer.

Two smaller questions compound it. Supersession and revocation are writes — the supersession record fixes their markers, but not who writes them. And a `DistillationMod` produces Knowledge-shaped bytes: whether that is a Mod write or a host write decides whether the kernel grows an unattributed author.

The earlier design input adds a three-state gate, `Captured → Adopted → Active`, and a post-import correction flow; neither has a delivered counterpart, and neither may be read as delivered.

## Decision

Knowledge, Memory and Cognition production enters through the document gate, write_entry, capture/review and append_cognition behind deliberate. Successful writes answer committed identities, uncertain outcomes remain uncertain, and anchor-less writes are refused. Live admission precedes reads; pending candidates never enter a frame; payloads cannot set retirement markers; feedback and DistillationMod output use ordinary attributed writes. No write accepts routing intent or trajectory data.

The stream-release timing proof and complete acceptance-matrix ownership remain unshipped and are not marked complete here.

### Implementation evidence

- `crates/mindcore-sqlite/src/knowledge.rs`
- `crates/mindcore-runtime/src/mind.rs`
- `crates/mindcore-runtime/src/spoke/content.rs::capture_anchor`
- `crates/mindcore-runtime/tests/boundary.rs`

## Alternatives considered

- **A kernel `learn(outcome)` operation.** One entry for feedback. Rejected: a kernel that changes a rank from an outcome is a learning rule in Layer A, which `2026-12-02-zero-mod-core-kernel-boundary.md` excludes; it would also hand the treatment arm the state-machine advantage Stage 1 must deny it.
- **A `LearningRuleMod` in Layer B.** The earlier design's fourth slot. Rejected: the revised draft moves the learning rules to the consumer's Profile, and the kernel boundary record already refuses the placement; the production side of that refusal is that feedback enters as a write.
- **A fifth write path for Mods.** Lets a Mod persist what it distilled. Rejected: a Mod writing Knowledge directly is an unattributed author; the dual-store record forbids pipeline-authored documents; the host submits under its principal and owns the content.
- **A fifth write path for a write-path delta sensor, or a synchronous delta channel (the router inputs).** Immediate corrections. Rejected: the sensor classifies the same authorized page `absorb` already reasons over, and the chain it needs — the verbatim-span check, the lens, the policy hook, `capture` and `review` — exists once; a fifth writer is an unattributed author beside the review, and a term on a correction is the Phase 1B validity row's (`2026-12-02-write-path-delta-sensor.md`).
- **A kernel flag that refuses reasoning-text writes, or a trajectory stored as a Memory record.** A guard; one store fewer. Rejected: no path stores reasoning text today, so a flag would guard a door that does not exist and invite someone to add it; and a trajectory kept as a record would be recallable, so a model's past routing would re-enter a future frame — it is an outbound egress and no boundary is its writer (`2026-12-02-routing-trajectory-data-sovereignty.md`).
- **An import path for bulk loads.** Faster ingestion. Rejected: the store has no import path by structure (`.agents/specs/architecture/knowledge-tenant-authority.md` §5.3); a bulk load is many writes through the one gate, which is what the batch record makes cheap.
- **One uniform write operation for all four families.** One surface to learn. Rejected: the lifecycles differ — chain, revision, candidate, append — and a uniform operation would be a lowest common denominator that hides the receipt each family owes.
- **Adopt the three-state gate in Phase 1A.** `Captured`, `Adopted`, `Active` for every asset. Rejected: no delivered preview-only state exists; Memory's candidate already is the review point, documents already pass a total gate; a preview-only state is Phase 1B with the consumer's isolated trial.
- **Make every family candidate then review.** Uniformly cautious. Rejected: documents already pass a deterministic gate that rejects totally and names every rule with its byte range; a human review on top doubles the human cost for no new guarantee. Memory's review exists because a capture is a model's proposal.
- **Make Memory direct through the gate now.** `AutoAdmit` everywhere. Rejected for Phase 1A: the candidate is the only place a human sees a memory before it is recallable; the Game Profile's `AutoAdmit` is a Stage 2A decision with its own test, not a Phase 1A change.
- **Payload-settable markers.** `superseded_by` and `revoked_at` in the submitted JSON. Rejected: a submitted payload must not be able to retire or revoke; the lifecycle record makes the marker storage-owned (`2026-11-21-knowledge-lifecycle.md`).
- **A feedback table the kernel reads at rank time.** Keeps feedback out of the ledgers. Rejected: a table the ranker consults is a learning rule by another name, and it would be a second home for what is already a Memory record or a Fact.
- **A dedicated settlement table in the core.** Rejected: an outcome is an episode the Memory boundary already admits; a consumer's settlement key is that write's idempotency key; a table the kernel reads would be the learning rule this record refuses, and the consumer's settlement verbs would enter a core data model.
- **Receipts only for documents.** The other paths are "simple". Rejected: the uncertain-outcome problem is the same on every path; Memory and Cognition already carry the material (`OUTCOME_UNCERTAIN`, `judgment_id`); the contract is to answer it, uniformly.
- **A Mind-wide version the write entry assigns.** One number per Mind. Rejected: `2026-11-27-per-document-versioning.md` rejects the shared counter; restated here only to say that production never chooses a version at all.

## Consequences

- **The two admission shapes may not fit a future asset class.** Mitigation: a third shape is a new record; the Host Profile record names the mapping per class and cannot add a shape.
- **A Fact supersession requires the successor's put to name its target.** A writer that forgets creates a sibling, not a successor, and nothing detects it until a pointer exists. Mitigation: the successor names its target explicitly; a sibling with no pointer is both packed, as the supersession record states.
- **Feedback as ordinary writes means the kernel cannot tell an outcome record from any other record.** Kept: the distinction is the consumer's; a kernel that classified feedback would be reading intent, which is the learning rule this record refuses.
- **The uniform receipt contract states behaviour that is delivered, not newly built.** A path that answers less today owes more. Mitigation: acceptance names each family's identity, and a new production path is refused review until it answers one.
- **`AutoAdmit` as "direct through the gate" narrows the product term to what the kernel can honour.** Kept and stated: `ContinuousStream` is an update mode, not an admission shape, and both are admitted.
- **The three-state gate may be what a consumer actually needs.** Stated: the preview-only state is Phase 1B in the hardening record; nothing here precludes it, and nothing here pretends it exists.
- **Two more proposal sources point at the four boundaries.** Kept: a sensor rides `absorb`'s chain and a trajectory rides no boundary at all; neither widens the production surface, and each owes its own record's acceptance rows.

The former proposed twin was deleted under `.agents/adr/implemented/process/2026-12-26-v03-scope-pruning-and-adr-cleanup.md`; unshipped criteria remain incomplete and are not marked done here.
