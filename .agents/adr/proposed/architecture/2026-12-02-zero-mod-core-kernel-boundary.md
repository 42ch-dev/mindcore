# ADR: The kernel is the Zero-Mod Core: five candidate invariants, everything else is a Mod or a Host Profile
Status: proposed — the delivered subset is recorded in the same-name implemented record; unfinished acceptance remains here
Date: 2026-12-02
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`, `2026-12-02-quarantined-restore-and-external-forgetting.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-11-27-hybrid-knowledge-index-strategy.md`, `2026-11-27-dual-store-knowledge-boundary.md`, `2026-11-25-three-delivery-forms.md`, `2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-write-path-delta-sensor.md`, `2026-12-02-routing-trajectory-data-sovereignty.md`, `2026-12-02-dual-speed-recall-orchestration.md`, `2026-12-02-action-oriented-evidence-rendering.md`, `2026-12-02-router-model-selection-and-benchmark-program.md`

## Problem

The product direction defines the kernel by a boundary: a small, deterministic, zero-model core that holds five invariants, with everything that shapes a mind — Mods — and everything that hosts it — Host Profiles — kept outside it. That direction exists only as an external research report. None of the decisions that draw the boundary has a tracked home: which invariants are kernel, that learning and feedback rules are host-side, that production hardening waits for Stage 1, that assembly is zero-model with a reserved hard-constraint slot. Without them the benchmark's treatment arm has no definition, and every later Mod or Profile decision is argued from memory.

The repository already holds the substrate and one context surface. S1–S5 are delivered. The served `tools.mindcore.recall_context` ranks with a hybrid score that calls the embedder on the hot path and an injected reasoner when one is configured, then packs memory records first and knowledge second into one byte budget (`crates/mindcore-spi/src/workflows.rs`, `SpiMindWorkflows::recall_context`). That is a served workflow tool with a `{records, knowledge, tokens_used}` contract (`.agents/specs/architecture/serving-seam.md`), not a deterministic frame. Nothing records why the frame is not simply a mode of that tool.

Nothing stops the three leaks that confounded earlier rounds. A learning rule placed in the Mod layer gives the treatment arm the host's state-machine advantage. A `host_ext` carrying guard or waiver logic does the same. A correctness suite used as the gate crowns universality before any transfer is tested. And hardening built before the premise is tested thickens a layer that may be cancelled.

## Proposal

The standing decision and implementation evidence for the delivered subset are in
`../../implemented/architecture/2026-12-02-zero-mod-core-kernel-boundary.md`. That record is authoritative for what runs now. This record retains only the unfinished proposal and acceptance below.

## Alternatives considered

- **A `LearningRuleMod` in Layer B.** One place for every learning rule. Rejected: the rules are host-specific, a kernel-level learning rule hands the treatment arm the state-machine advantage Stage 1 must deny it, and this placement was one of the recorded leaks.
- **Build the Phase 1B hardening first.** A production-ready kernel before any measurement. Rejected: it thickens a layer whose premise is unproven and delays the experiment that decides whether the layer survives.
- **Make `recall_context`'s packing stage the frame.** No second path. Rejected: it is a served workflow tool with reasoner stages and a `{records, knowledge, tokens_used}` wire contract; a zero-model frame is a different contract at a different latency class, and changing the served shape is a SPOKE-visible change Stage 1 does not need.
- **Hard constraints as high-weight ranked `M2` items.** No new slot. Rejected: a weight is relative to the other matches, so a burst of strong matches still displaces a rule; only a reserved slot guarantees the floor.
- **A sixth invariant for semantic contradiction detection.** Rejects contradictions rather than pointers. Rejected: unsolved, and a Mod or Phase 2 concern; Phase 1A marks structural conflicts only.
- **Put the full S6 layered read into Phase 1A.** Lower cost per frame from day one. Rejected: only the treatment arm would read through the layers, so the measured delta would be "five invariants plus layering".
- **No Mod injection point at all.** Zero hooks. Rejected: Arm 3 could not act inside the kernel, Branch C would be vacuous, and Stage 1 must measure one deterministic RetrievalMod through the same kernel path every arm uses.
- **A general Mod bus with a loader and a `mod_state` store in Phase 1A.** Every slot kind injectable. Rejected: Stage 1 needs one deterministic RetrievalMod over soft `M2`; a loader, per-Mod state and `CognitiveMod` or `DistillationMod` slots thicken the layer under test. Phase 1A gets one pure seam and nothing else.
- **A raw Cognition slot in the frame.** Would make the third ledger visible directly. Rejected: Cognition reaches the frame only through a `CognitiveMod` projection, and Zero-Mod has none; before the gate Cognition stays reachable through `cognition_read`.
- **Record this as a spec.** Shorter. Rejected: a spec states what is true now; before Stage 1 the invariants are a bet with rejected alternatives that must outlive the plan.
- **Write the Host Profile contract alongside.** Complete the three layers at once. Rejected: the Game and Narrative trade-offs are Stage 2A/2B questions whose real alternatives are not yet weighed; writing them now records strawmen.
- **Build the router programme in Phase 1A, or place the router inside `assemble_mind_frame`.** Ready at the gate; one path. Rejected: it is none of the four Phase 1A contents, it thickens the layer under test, and a model call inside the frame breaks invariant 5 — the router's own alternatives (`2026-12-02-active-recall-router-capability.md`).

## Acceptance criteria

- The Phase 1A build contains only the four items listed under "complete contents" above — the five-invariant kernel, the narrow reader, the benchmark harness and the Stage 1 fixture producer — and a review against the grep-able exclusion list finds none of the excluded items: no product batch path, no Mod loader or `mod_state` store, no `DistillationMod` slot.
- A review against the exclusion list finds none of the router programme in the Phase 1A build: no `ActiveRecallRouter`, no `route_recall`, no `Route` or `Delta` task kind, no dual-speed trigger, no short-ID codec or decision validator, no reverse edge or resolver, no trajectory sink and no renderer (grep-able); no model-backed router enters assembly.
- No Mod is loaded by default; Arm 3 runs with exactly the one deterministic `RetrievalMod` the pre-registration names, through the seam and no other path.
- Every frame item carries a domain label and its own version.
- Track U passes 100% on the Stage 1 fixture set under the conditions `2026-12-02-mind-frame-deterministic-assembly.md` names; the Track U report states that it proves kernel correctness only.
- Before the gate the frame is reachable in-process only; no SPOKE operation carries it.
- The tracked text calls the invariants candidates and every Stage 1 outcome is stated for the first consumer's surface only.

## Risks

- **The candidate invariants may be wrong.** This record does not claim otherwise; Stage 1 is the detector, and Branch A of its gate narrows the positioning.
- **Two assembly paths coexist** until the post-gate convergence decision. Mitigation: one scoring function serves both, `recall_context` is frozen as shipped, and the convergence decision is named as owed.
- **Arm 1 must bypass delivered safety.** Default reads already omit retired entries and every operation admits under live grants, so the control configuration is one the product refuses. Mitigation: Arm 1 exists only inside the benchmark harness (`2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`).
- **The `RetrievalMod` seam is the one place a Mod can act**, so it is the place a later change will widen. Mitigation: the single optional parameter, the sub-list check and the exclusion list are acceptance criteria; a second slot kind needs its own record.
- **A boundary record with no code is forgotten** when someone adds "one small hook". Mitigation: the static signature check and the grep-able exclusion list are acceptance criteria; the implementing plan cites this record.
- **Phase 1A reads as a reduced scope.** It is an ordering, not a reduction: every waiting stage keeps its scope behind the gate (`2026-12-02-gated-knowledge-lifecycle-after-s5.md`).
- **"Every record carries an anchor" is not true today** for adopted copies or existing memory rows. Mitigation: the frame refuses unanchored items and names them; no legacy row is migrated.
