# ADR: After S5 the Knowledge lifecycle thickens only past the Stage 1 gate: shared mechanisms first, S6 and S8–S12 after Branch B

Status: proposed — S1–S5 are delivered, the twelve-stage record that bound S6–S12 without a stop rule is rejected, and this record restages the remainder behind the Stage 1 Stop-or-Go gate without shrinking it
Date: 2026-12-02
Scope: Delivery staging for the Knowledge feature after the delivered S1–S5 substrate — what Phase 1A builds before the gate, what waits behind it, the dependency order of the waiting stages, which evaluation owns each metric, and where the router programme waits
Related: `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`, `2026-12-02-quarantined-restore-and-external-forgetting.md`, `2026-12-02-stage-2-transfer-validation.md`, `2026-12-02-soft-procedure-slot.md`, `2026-11-27-layered-knowledge-retrieval.md`, `2026-11-27-hybrid-knowledge-index-strategy.md`, `2026-11-27-spoke-knowledge-protocol-gaps.md`, `2026-11-27-derived-knowledge-indexes.md`, `2026-11-27-dual-store-knowledge-boundary.md`, `2026-11-27-storage-agnostic-knowledge-seams.md`, `2026-11-27-machine-owned-knowledge-writes.md`, `2026-12-02-active-recall-router-capability.md`, `2026-12-02-router-model-selection-and-benchmark-program.md`, `2026-12-02-routing-trajectory-data-sovereignty.md`, `2026-12-02-write-path-delta-sensor.md`, `2026-12-02-dual-speed-recall-orchestration.md`

## Problem

The record `2026-11-27-full-lifecycle-delivery-and-evaluation.md` obliged twelve dependency-ordered stages, all retained, with one evaluation and no stop rule: a missed gate would be "a recorded mechanism decision, not a reduced scope". S1–S5 were delivered under it. The product direction then added a hard Stop-or-Go gate **before** any further thickening: Stage 1 is a four-arm paired benchmark on the first consumer's surface, and its Branch A stops the shaping layer outright. Both obligations cannot stand in one tree — a record that promises S6–S12 unconditionally and a gate that may cancel them contradict each other for every stage after S5.

Three further conflicts follow from the same change:

- **One evaluation is the wrong number.** S12 owned "every numeric gate" — cost per accepted task, recall/MRR, drift precision, latency. Stage 1 measures something else: decision quality on the first consumer's surface. One owner cannot serve two regimes.
- **S7 is needed before S6 exists.** Stage 1's arms share one retrieval channel; that channel is S7's mechanism, and it must be identical in every arm as a controlled constant. The old record made S7 a whole stage after S6.
- **The old S1–S5 rows describe implemented fact in proposal tense.** They are not proposals any more.

Nothing in the old record was wrong about the substrate: the seams, the grammar, the bare store, the write entry and the projections ship and stay. What changed is the decision for everything after them.

## Proposal

**S1–S5 are the delivered substrate and are kept under both branches.** They are recorded as implemented facts, not restated here: the seam traits and provider suite (`2026-11-27-storage-agnostic-knowledge-seams.md`), the grammar and compiler (`2026-11-27-canonical-knowledge-format.md`), the bare store (`2026-11-27-bare-git-knowledge-store.md`), the controlled write entry (`2026-11-27-machine-owned-knowledge-writes.md`), and the projections with their cursors, container cache and derived views (`2026-11-27-derived-knowledge-indexes.md`). Nothing in this record edits them.

**Before the gate, Phase 1A builds only what makes Stage 1 runnable, once, shared by every arm.** The kernel boundary's complete-contents list is the authoritative Phase 1A list; the bullets below are this record's delivery view of it:

- A **narrow reader** over the delivered S5 projection rows and the Git store: it reads hard-rule sections by their reserved kind and hydrates their bytes, and it reads live Facts. It does not build L0 cards, L1 outlines, handles, container views or layer escalation — those are S6 and stay behind the gate (`2026-11-27-layered-knowledge-retrieval.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`).
- The **retrieval channel mechanism** — lexical and vector search over the existing `document_index`, `section_index` and `vectors` rows, one visible candidate set, reciprocal-rank fusion, vector optional per call. No accelerator, no corpus-bucket evaluation (`2026-11-27-hybrid-knowledge-index-strategy.md`).
- The **frame assembly** `assemble_mind_frame` and its Track U suite (`2026-12-02-mind-frame-deterministic-assembly.md`).
- The **Stage 1 fixture producer** — a benchmark-harness function that loads the frozen fixture manifests through the delivered write boundaries; the product batch path waits behind the gate (`2026-12-02-batch-production-and-capability-degrade.md`).

**The gate is the Stage 1 Stop-or-Go fork, owned by its own record.** Its pre-registration, arms, red lines and branch rules are `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`. This record consumes only its outcome:

- **Branch B** (utility on the first consumer's surface established): S6 and S8–S12 proceed in the dependency order below.
- **Branch A** (no net increment): S6 and S8–S12 are neither cancelled silently nor kept as universal promises. A dated re-scope decision recorded on this record assigns each waiting stage to the first consumer's vertical or retires it, with a named owner. No waiting stage starts before that decision exists.
- **Branch C** is independent of both and disposes of Mods only; it changes no stage here.

**Production, consumption, the Mod lifecycle, the end-to-end loop, the generic core and the acceptance matrix each have a record, and each is placed on one side of the gate.** Before the gate: the four delivered write boundaries with the anchor refusals, the revocation operation and the `Supersedes` lineage (`2026-12-02-knowledge-production-and-admission.md`); the Stage 1 fixture producer that loads the frozen fixture manifests (`2026-12-02-batch-production-and-capability-degrade.md`); the consumer's in-process contract — the facade and `MindWorkflows`, watermark use, the capability degrade and the degrade flags (`2026-12-02-mindframe-consumption-and-delivery-contract.md`); the one pure `RetrievalMod` seam (`2026-12-02-mod-lifecycle-and-data-sovereignty.md`); the six-stage loop on the narrow reader (`2026-12-02-end-to-end-knowledge-lifecycle.md`); the consumer-neutral vocabulary, the anti-corruption grep and the synthetic second consumer (`2026-12-02-generic-core-and-consumer-boundary.md`); and the matrix's pre-gate and gate rows (`2026-12-02-consumption-acceptance-and-evaluation.md`). Behind the gate: the product batch path — batch identity, `BatchReceipt`, sequential fallback (`2026-12-02-batch-production-and-capability-degrade.md`); binding and SPOKE carrier parity (S9 and S10); the Mod loader and `mod_state` store; the `CognitiveMod` and `DistillationMod` slots; the soft-procedure slot, an S6 consumer (`2026-12-02-soft-procedure-slot.md`); every consumer's Phase 1B mechanism — the composite cache, the first consumer's guard, pinning and waivers, freshness, take-over and pause (`2026-12-02-production-hardening-and-data-control.md`), the egress policy (`2026-12-02-egress-policy-and-late-result-revocation.md`) and quarantine restore (`2026-12-02-quarantined-restore-and-external-forgetting.md`); the router programme — the recall router and its model-selection and benchmark programme, the write-path sensor, consumer-side rendering, and routing-trajectory capture in Phase 1B (`2026-12-02-active-recall-router-capability.md`, `2026-12-02-router-model-selection-and-benchmark-program.md`, `2026-12-02-routing-trajectory-data-sovereignty.md`); the Stage 2 slices (`2026-12-02-stage-2-transfer-validation.md`); and the matrix's post-gate, Phase 1B and Stage 2 rows, which include this record's lifecycle evaluation. No record's post-gate content starts before Branch B, or before a dated re-scope under Branch A.

**Every waiting stage keeps its scope and its gate; only its start condition changes.** "Never a reduced scope" applies inside a stage once it starts and inside each evaluation's own scope — not across the gate. In the table, gate condition **the gate** means: Branch B, or under Branch A a dated re-scope decision assigning that stage to the first consumer's vertical.

| Stage | Scope | Depends on | Gate condition | Owner of |
|---|---|---|---|---|
| S1–S5 | Delivered substrate — see the implemented records above | — | Delivered | contract shape, format, store mechanics, write gate, projection |
| S6 | Layered read: L0 cards, L1 outlines, L2 pinned hydration, per-item visibility, current-view staleness, container views as a served layer | the gate | the gate | read shapes, layer closure |
| S7 | Retrieval funnel **evaluation**: document/section index separation measured at corpus scale, fusion quality gates, accelerator gate. Its **mechanism** is delivered before the gate and is what S6 reads through | S6 | the gate | isolation, ordering, recall |
| S8 | Cold path: history, log, diff, drift findings and the review flow (dismiss, accept, acknowledge, re-anchor) | S6 | the gate | drift mechanism and precision |
| S9 | SPOKE extension carriers: view, span, anchor, feature, receipt lookup, history, the negotiated delete tool; direct list/get round trip; conformance; old-client bytes | S8 | the gate | peer round trip, receipt reachability |
| S10 | SPOKE standardisation delivery: promoted members and operations, assemble packet carrier, scoped FFI face, version cohort, SDK parity | S9 | the gate | standardisation completeness |
| S11 | Diskless and read-only provider: in-memory store, prefetched object provider, prebuilt read-only index, no compiler and no vector channel | S10 | the gate | provider parity |
| S12 | Backup and restore drill, then the lifecycle evaluation on the complete feature | S11 | Branch B retains S12; under Branch A only a dated re-scope that explicitly retains and authorizes it — plain-restore parity holds whenever it runs | restoration, every lifecycle metric below |

The post-gate order is the old record's order with one correction: S7's **mechanism** moved before the gate because every arm needs it, while its **evaluation** stays after S6 so that the layered read is measured by it. Each stage merges on its own, behind the capability it advertises, and changes no caller-visible behaviour before the stage that serves that behaviour.

**Phase 1B is not a stage here.** Production hardening — the composite watermark cache, the egress policy, quarantine restore, and the first consumer's guard, pinning and waivers — is funded by Branch B and recorded by `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-egress-policy-and-late-result-revocation.md` and `2026-12-02-quarantined-restore-and-external-forgetting.md`; the consumer's policy for each is `2026-12-02-host-profile-contract.md`'s. S12's restore drill is a plain backup restore and is not `QUARANTINED_RESTORE`: its identical-reads parity is asserted on a plain restore whenever S12 runs — under Branch B, and under Branch A only if the dated re-scope decision explicitly retains and authorizes S12. The Phase 1B quarantine drill is a separate exercise in the quarantine record — refusal before unseal, an authorized internal replay inspection, then permitted reads after unseal with the forgotten items absent — and never a served-read parity check inside quarantine.

**The router programme is not a stage here either, and it waits behind Branch B.** None of it is in the table above and none of it starts before Branch B — or, under Branch A, before a dated re-scope: the model-backed router and the general-model probe that falsifies it first, the dual-speed trigger, the envelope and validator, the write-path delta sensor (its correction term in Phase 1B), consumer-side rendering, and the router model-selection and benchmark programme — the dialogue-memory instrument, which runs on an in-house SMR-style probe set and takes `MemReal-Bench` only after its release and licence, and is neither a Stage 1 gate nor any waiting stage's gate (`2026-12-02-active-recall-router-capability.md`, `2026-12-02-router-model-selection-and-benchmark-program.md`); and routing-trajectory capture, which is Phase 1B at the earliest because it cannot precede the egress grant, the sink destination class or the forgetting list (`2026-12-02-routing-trajectory-data-sovereignty.md`). The router benchmark is a separate instrument with its own owner: it is neither evaluation below, and none of its rows — SMR included — is an S12 metric. **Nothing narrative-specific is decided before Stage 2B records its result** — neither a router distribution to the Narrative surface nor the narrative-dominant training distribution the router inputs assume: both rest on a cross-surface premise the Narrative slice has not tested, and a trained router is besides a decision that waits on the general-model probe. Under Branch A the programme is neither a core stage nor silently cancelled: the same dated re-scope assigns it to the first consumer's vertical or retires it, with an owner.

**Two evaluations, each with one owner, one input and one class.**

| Evaluation | Owner | Question | Position |
|---|---|---|---|
| Stage 1 decision quality | `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md` | Do the five candidate invariants produce a net `H-Factory` increment on the first consumer's surface? | Before the gate; blocks every waiting stage |
| Kernel correctness (Track U, including assembly latency) | `2026-12-02-mind-frame-deterministic-assembly.md` | Does the Phase 1A kernel behave as specified? | Before the gate; an input to Stage 1, not a utility claim |
| Lifecycle evaluation | S12 below | Does the complete feature meet its cost, recall, drift, latency and restore gates? | After the gate; blocks release |

Stage 1 speaks only to the first consumer's surface. A pass proves utility on that surface; it proves neither cross-surface transfer nor the five invariants' universality, and it says nothing about S6's cost goal. Transfer is tested by Stage 2A and Stage 2B, whose freeze lists and surface-only claim rule are `2026-12-02-stage-2-transfer-validation.md`'s; this record does not own them. The cross-track acceptance matrix that binds Track U, `H-Factory`, Track M and the lifecycle evaluation to one evidence owner per row is `2026-12-02-consumption-acceptance-and-evaluation.md`; no metric moves between owners there either. The router model-selection and benchmark programme is a third regime that matrix maps and `2026-12-02-router-model-selection-and-benchmark-program.md` owns; it is neither of the evaluations above, no metric moves from it into either, and a trained router — the one training-related decision this corpus holds — is decided after its general-model probe, not here.

**Lifecycle metrics.** All are measured after the gate, in the S12 run, with the status-quo baseline measured in the same run. A mandatory gate blocks its stage or the release; a reported metric is published without blocking.

| Metric | Owner stage | Input | Class | Condition |
|---|---|---|---|---|
| Cost per accepted task | mechanism S6/S7, measured S12 | three size buckets plus a real export; baseline measured in the same run | Mandatory | at least 60% below the status-quo baseline on every bucket |
| Document Recall@5, MRR@10 | S7, measured S12 | 400 labelled questions | Mandatory | ≥ 0.85 and ≥ 0.75 |
| Section Recall@10 | S7, measured S12 | same questions at the low-noise setting | Mandatory | ≥ 0.70 |
| Drift precision and false-positive rate | S8, measured S12 | labelled change set with and without lineage | Mandatory | precision ≥ 0.95; false positives ≤ 1% of unchanged anchors |
| Write-gate plus commit latency | S1–S5 (delivered), measured S12 | one 8 KiB document | Mandatory | p99 ≤ 50 ms |
| Catch-up per step | S5 (delivered), measured S12 | chains of 100, 1 000 and 10 000 one-document commits from 10%, 50% and 100% behind | Mandatory | per-step p99 ≤ 100 ms; 10 000 steps ≤ 30 s |
| Compiler-version rebuild | S5 (delivered), measured S12 | a 500-document Mind | Mandatory | p99 ≤ 2 s, one transaction per document |
| Rank invariance and isolation | S7, measured S12 | one Mind before and after another Mind's corpus doubles; hidden documents among the top candidates | Mandatory | identical order and ties; `k` visible rows; no visible score or order changes when hidden documents are added or removed |
| Old-client response bytes | S9, measured S12 | a peer without the features; a collection with no document-backed entry | Mandatory | dynamic entries byte-identical; the document-free collection byte-identical |
| Restore from backup | S12 | a completed backup | Mandatory | every read, version and history answer identical on a fresh host |
| L1 first-pass closure | S6, measured S12 | accepted tasks needing no hydration | Reported | target ≥ 70% |
| Head-discovery cost | S5 (delivered), measured S12 | collection head enumeration on every collection search and catch-up invocation | Reported | measured per search and separately from replay; it is a search-path cost, not avoided by the cursor |
| Cache hit rate | S5 (delivered), measured S12 | a rename series and a revert series | Reported | target ≥ 90% |
| Index backfill | S5 (delivered), measured S12 | a 2 000-document collection written before the indexes | Reported | batches of 100; measured |
| Oracle whole-document baseline | S7, measured S12 | the same corpus and questions | Reported | bounds the achievable gain; no gate |
| Optional model enhancement | S6/S7, measured S12 | the same corpus with enhancement enabled and disabled | Reported | deterministic baseline is mandatory; enhancement quality/cost reported separately, with model/prompt/input provenance |

**Stage gates for the waiting stages** carry over from the rejected record unchanged in substance; each is now conditional on the gate.

- S6: a container L1 is bounded child navigation and key constraints, a document L1 is the section outline with a complete handle per section, and L2 is exact leaf content; container views are served in-process with a required validated Mind scope, and container L2 is refused by name; admission runs before any `ReadBinding` method; pinned handles return their version and never answer `ViewStale`; a hidden item answers as absent. The stage closes on these in-process read contracts; the peer reachability of its container tool is S9's evidence.
- S7: hidden rows in the top candidates still yield `k` visible rows and change no visible score or order; the search predicate is the read predicate item by item; L0 is document-ranked; every result carries `document_ref {collection, entry_id}`; embedding identity and projection mode are checked separately.
- S8: the drift classification holds; a successor attaches only to a published target; declared lineage replays after a crash; no automatic re-anchor; shared history replays in-process under a validated Mind scope. The stage closes on these in-process history contracts; the peer reachability of the qualified history receiver is S9's evidence.
- S9: the direct round trip, explicit layer selection with no implicit traversal, `read_container_view` reachable from a peer with a required validated Mind scope, the qualified history receiver reachable from a peer, shared stable ids, the negotiated delete tool with its tombstone replay, the receipt lookup, the old-client bytes and the conformance cases pass. S6's and S8's peer reachability is this stage's evidence, so no stage's gate names its successor.
- S10: schemas, cohort, assemble carrier, scoped FFI and SDK parity are delivered.
- S11: the read-only provider passes the read and write-refusal groups without a compiler or a vector channel.
- S12: the restore drill passes, then the lifecycle evaluation runs on the complete feature; the deterministic baseline runs first and any model enhancement is reported separately.

**If a lifecycle gate misses, the response is a mechanism fix or a recorded decision — not a dropped layer and not a restated goal.** That rule governs a started stage; it does not override the gate that decides whether the stage starts.

## Alternatives considered

- **Keep the old record and run Stage 1 as a parallel track.** No record changes. Rejected: S6+ would proceed regardless of the gate, so the stop rule would bind nothing.
- **Reject the old record with no replacement.** Honest about the reversal. Rejected: S1–S5 are delivered, and the dependency order for S6–S12 is still right; a tree with no home for eight stages is the omission the old record was written to prevent.
- **Revise the old record in place.** One record, one history. Rejected: the owner's constraint "never a smaller feature" is reversed by Branch A, and a reversal must stay visible as a supersession rather than be erased from the record that stated it.
- **Make the gate a plan checkpoint instead of a decision.** Cheap. Rejected: a plan cannot cancel milestones or bind later iterations; only a decision record does that.
- **Put S6 into Phase 1A so the frame reads layered from day one.** Lower cost per frame sooner. Rejected: Arm 1 would then pack whole entries while Arm 2 reads through L0/L1/L2, and the measured delta would be "five invariants plus layering" instead of the five invariants.
- **Put the S7 mechanism behind the gate with its evaluation.** Keeps the stage whole. Rejected: every Stage 1 arm needs the same retrieval channel, so the mechanism must precede the gate; only its corpus-scale evaluation waits.
- **Cancel S6–S12 outright under Branch A.** Simplest ledger. Rejected: the first consumer's vertical may still need several of them; a dated re-scope with an owner decides per stage.
- **Start the router programme at the gate, or let its benchmark gate a waiting stage.** Early evidence. Rejected: each piece needs the S6 layered read, the Mod loader, the Phase 1B validity row, the egress grant or the sink destination class; and a dialogue-memory instrument on another surface is not a lifecycle gate (`2026-12-02-router-model-selection-and-benchmark-program.md`).
- **Fix a narrative distribution before Stage 2B.** Ready data. Rejected: it rests on the Narrative slice's transfer, which Stage 2B tests; a distribution fixed before that slice assumes its result, and a trained router waits on the general-model probe besides. A narrative distribution means both things it can mean: the narrative-dominant training distribution the router inputs assume, and a router distributed — deployed — to the Narrative surface.

## Acceptance criteria

- S1–S5 are referenced as delivered through their implemented records; this record restates none of their acceptance rows as proposals.
- The stage table lists S6, S7, S8, S9, S10, S11 and S12 with a gate condition, a "must precede" and an owner each, and no waiting stage is marked optional or dropped.
- Phase 1A's reader is named narrow: no L0 card, L1 outline, hydration handle or container view is built before the gate.
- The dependency order S6 → S7 evaluation → S8 → S9 → S10 → S11 → S12 is preserved, and S7's mechanism is recorded as delivered pre-gate and shared by every arm.
- The record names two evaluations with distinct owners and states that Stage 1 measures utility on the first consumer's surface only and proves nothing about transfer or universality.
- Every lifecycle metric names an owner stage, an input and a class; assembly latency and Track U are owned by the MindFrame record, not by S12.
- Under Branch B, each waiting stage starts in order; under Branch A, none starts before a dated re-scope decision on this record assigns it to the first consumer's vertical or retires it with an owner.
- The Stage 1 outcome is recorded as a revision or re-scope action on this record with a date and an owner.
- S6 and S8 close on their in-process read and history contracts; `read_container_view` reachability, the qualified history receiver and conformance are S9 evidence, and no waiting stage's gate depends on a later stage.
- `2026-11-27-full-lifecycle-delivery-and-evaluation.md` sits in `rejected/process/` with a frozen body and a Status line naming this record.
- The router, routing-trajectory capture and the router benchmark start only under Branch B (or a dated re-scope under Branch A); none is a stage in the table or a metric in either evaluation; no narrative distribution is adopted before Stage 2B records its result — neither the narrative-dominant training distribution nor a router distribution (deployment) to the Narrative surface.

## Risks

- **Branch A leaves S6–S12 without a universal home.** Mitigation: the dated re-scope is mandatory and recorded on this record; a stage with no assignment cannot start.
- **Two evaluations drift into one.** Mitigation: one owner, one input and one class per metric; no metric appears in both tables or in the router benchmark's.
- **The narrow reader grows into S6 before the gate.** Mitigation: its scope is closed to cards, outlines, handles and container views, and the hard-constraint record owns what it reads.
- **The gate result is contested.** Mitigation: the benchmark record's pre-registration is frozen by digest before any Phase 1A implementation; this record takes the branch as given.
- **Restaging reads as scope reduction.** Mitigation: every waiting stage keeps its scope and gate; only the start condition changes, and the record says so.
- **The router programme has no stage row and may be read as unscheduled.** Mitigation: its position is fixed here and each piece has its own record and owner; the re-scope under Branch A names it like any waiting stage.
