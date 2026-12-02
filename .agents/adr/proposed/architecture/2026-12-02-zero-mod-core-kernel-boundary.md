# ADR: The kernel is the Zero-Mod Core: five candidate invariants, everything else is a Mod or a Host Profile

Status: proposed — the product direction that draws this boundary exists only as an external research report; the five invariants are registered candidates whose utility on the first consumer's surface the Stage 1 benchmark has not yet measured and whose transfer no test has attempted
Date: 2026-12-02
Scope: What the kernel is before the Stage 1 gate — the five candidate invariants and the delivered substrate each maps onto, the Layer A / Layer B / Layer C separation, the Zero-Mod baseline, what Phase 1A builds and what it may not, and the Mod slot boundary
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`, `2026-12-02-quarantined-restore-and-external-forgetting.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-11-27-hybrid-knowledge-index-strategy.md`, `2026-11-27-dual-store-knowledge-boundary.md`, `2026-11-25-three-delivery-forms.md`

## Problem

The product direction defines the kernel by a boundary: a small, deterministic, zero-model core that holds five invariants, with everything that shapes a mind — Mods — and everything that hosts it — Host Profiles — kept outside it. That direction exists only as an external research report. None of the decisions that draw the boundary has a tracked home: which invariants are kernel, that learning and feedback rules are host-side, that production hardening waits for Stage 1, that assembly is zero-model with a reserved hard-constraint slot. Without them the benchmark's treatment arm has no definition, and every later Mod or Profile decision is argued from memory.

The repository already holds the substrate and one context surface. S1–S5 are delivered. The served `tools.mindcore.recall_context` ranks with a hybrid score that calls the embedder on the hot path and an injected reasoner when one is configured, then packs memory records first and knowledge second into one byte budget (`crates/mindcore-spi/src/workflows.rs`, `SpiMindWorkflows::recall_context`). That is a served workflow tool with a `{records, knowledge, tokens_used}` contract (`.agents/specs/architecture/serving-seam.md`), not a deterministic frame. Nothing records why the frame is not simply a mode of that tool.

Nothing stops the three leaks that confounded earlier rounds. A learning rule placed in the Mod layer gives the treatment arm the host's state-machine advantage. A `host_ext` carrying guard or waiver logic does the same. A correctness suite used as the gate crowns universality before any transfer is tested. And hardening built before the premise is tested thickens a layer that may be cancelled.

## Proposal

**The kernel implements exactly five candidate invariants**, each mapped onto the delivered substrate:

| # | Candidate invariant | Delivered substrate it maps onto | Owned by |
|---|---|---|---|
| 1 | Provenance and epistemic separation: Knowledge, Memory and Cognition are separate ledgers, and every record carries a source anchor | `knowledge_entries` and documents (Knowledge), `memory_records` (Memory), `cognition_records` (Cognition); `2026-11-27-dual-store-knowledge-boundary.md` | `2026-12-02-provenance-anchors-across-kmc.md` |
| 2 | Read-path non-contradiction: superseded items are removed at assembly and an undecidable removal is marked, never blended | the `superseded_by` retirement marker and per-document versions | `2026-12-02-read-path-supersession-and-revocation.md` |
| 3 | Zero-lag retrieval-time revocation: admission, grant liveness and revocation are checked before any cache or index is read | `admit_mind` → `live_grant` → coverage (`crates/mindcore-spoke/src/admission.rs`) | `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-read-path-supersession-and-revocation.md` |
| 4 | Hard-constraint supremacy: applicable hard constraints are loaded whole into a reserved slot and an overflow halts the frame | nothing yet; `recall_context` shares one budget | `2026-12-02-hard-constraint-reserve-and-rule-overflow.md` |
| 5 | Deterministic frame assembly: a zero-model fast path whose output is a pure function of its inputs | pure compiler, stable-sort ties, `hybrid_scores` | `2026-12-02-mind-frame-deterministic-assembly.md` |

The invariants are **candidates**. Stage 1 tests whether they produce utility on the first consumer's surface (`2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`); Stage 2A and Stage 2B test whether they transfer without a kernel rewrite. Tracked text calls the kernel the candidate universal kernel and never claims cross-surface universality before those tests exist.

**Three layers, one direction of dependency.**

- **Layer A — the kernel.** The five invariants above and nothing that shapes or hosts a mind.
- **Layer B — Mods.** Three slot kinds only: `CognitiveMod` (mind-state vectors, deterministic update operators, compact text projections), `RetrievalMod` (activation, viewpoint filtering and re-ordering of non-hard `M2` candidates), `DistillationMod` (raw-text evidence and import). Every Mod defaults off.
- **Layer C — Host Profiles.** Learning and feedback rules, the disposition of a halted frame, admission and update modes, and the adoption tax of a surface. These are consumer concerns and never kernel or Mod concerns; the three consumers' profiles carry them (`2026-12-02-host-profile-contract.md`). The consumer-neutral vocabulary Layers A and B speak, and the rule that no consumer's verb enters the core, are `2026-12-02-generic-core-and-consumer-boundary.md`'s.

**Data sovereignty.** Core Knowledge, Memory and Cognition assets belong to the kernel. A Mod reads them and writes only its own `mod_state[mod_id]`; unloading or replacing a Mod leaves every core asset untouched. The one Mod seam Phase 1A has is pure — it returns a list and writes nothing — so no `mod_state` store exists before the gate. The lifecycle — manifest, load, unload, replace, ablation state — is `2026-12-02-mod-lifecycle-and-data-sovereignty.md`'s.

**The Mod slot boundary.** A Mod modulates softly and never touches a constraint:

- through the one seam it may filter and re-order the already-visible, already-suppressed, non-hard `M2` candidate list after the kernel's fusion;
- it may not alter the visible-candidate predicate, load, drop or re-order a hard constraint, re-admit a suppressed or revoked item, or add a model call to the zero-provider fast path;
- `assemble_mind_frame` carries exactly one optional Mod parameter: a pure `RetrievalMod` over that candidate list. Zero-Mod passes `None`. No other slot kind has an injection point, there is no general callback or second Mod slot, and no Mod loader or `mod_state` store is built in Phase 1A; the kernel refuses a `RetrievalMod` result that is not a sub-list of its input (`2026-12-02-mind-frame-deterministic-assembly.md`);
- soft modulation is not automatically safe: writing into `M0`, `M1` or `M_delta` or changing `M2` order can still drift a decision, so a Mod enters any surface's default pack only after its own Arm 3 ablation meets the Track M gate.

**The Zero-Mod baseline.** With no Layer B Mod loaded, the kernel plus the default pure reciprocal-rank fusion runs completely. This configuration is `Zero-Mod`, it is Arm 2, and it is the control for every benchmark and the baseline of every Track M delta. Zero-Mod means no Layer B Mod, never "no host": the host still writes terminal states into the kernel's ledgers.

**Phase 1A builds only what makes Stage 1 runnable, once, shared by every arm.** Its complete contents are — this is the one authoritative Phase 1A contents list, and every other record's Phase 1A statement is a delivery view of it that cites it:

- the five-invariant kernel: `assemble_mind_frame` with its one pure `RetrievalMod` seam, the retrieval channel mechanism it ranks through (lexical and optional vector search over the existing `document_index`, `section_index` and `vectors` rows, one visible candidate set, rank fusion — `2026-11-27-hybrid-knowledge-index-strategy.md`), and the three mechanism decisions it consumes (hard constraints, supersession and revocation, anchors);
- the narrow reader over the delivered S5 projection rows and the Git store: hard-rule sections by their reserved kind with their bytes at the pinned version, and live Facts;
- the benchmark harness: the four arm configurations, the harness-only control of Arm 1, the `host_ext` audit, the Track U suite, the attribution report and the synthetic second consumer that runs beside Track U as the composability proof (`2026-12-02-generic-core-and-consumer-boundary.md`). The synthetic consumer writes through the delivered boundaries only: before the gate "as a batch" means the delivered batch operations — the related-document operation and the Memory capture — and for Facts and Cognition a sequence of single writes under one correlation id, because no per-family batch identity or receipt exists before the gate.
- the Stage 1 fixture producer — a benchmark-harness function, not a kernel path: it loads the frozen fixture manifests through the four delivered write boundaries, one family at a time, in declared order, with per-item anchors and derived request ids, and answers a per-arm load receipt (`2026-12-02-batch-production-and-capability-degrade.md`).

**Phase 1A builds none of the following**, and the list is grep-able so a review can prove it: the S6 layered read (L0 cards, L1 outlines, hydration handles, container views, the admitted read set, collection-qualified reads); S8 to S12; the egress policy and its revision (`2026-12-02-egress-policy-and-late-result-revocation.md`); quarantine restore (`2026-12-02-quarantined-restore-and-external-forgetting.md`); the composite watermark cache and the first consumer's pinning, waivers and action guard (`2026-12-02-production-hardening-and-data-control.md`); the external forgetting list; the long-context engine (`2026-12-02-batch-production-and-capability-degrade.md`); the general product batch path — the per-family batch identity and `BatchReceipt` as a runtime contract and the sequential fallback (`2026-12-02-batch-production-and-capability-degrade.md`); the shadow bus; the soft-procedure vocabulary (`2026-12-02-soft-procedure-slot.md`); any Mod loader, `mod_state` store, or Mod slot kind beyond the `RetrievalMod` seam — the runtime `DistillationMod` slot included; semantic conflict detection; multi-round rework; any Host Profile decision-time logic; any SPOKE carrier for the frame. These are post-gate or Phase 1B work, funded only by the gate's Branch B (`2026-12-02-gated-knowledge-lifecycle-after-s5.md`).

**`assemble_mind_frame` is a new kernel path.** `recall_context` keeps its served contract and wire shape unchanged; a configured `Reasoner` makes it non-fast-path, and that stays documented behaviour. Whether the two paths converge is a post-gate decision recorded then, not an assumption here. One retrieval path serves both callers: the scoring function is split from its provider legs, and the frame calls only the pure part.

**The kernel detects a hard-constraint overflow and halts. It never resolves one.** Disposition belongs to the consumer (`2026-12-02-host-profile-contract.md`); the core records no consumer's disposition verb (`2026-12-02-generic-core-and-consumer-boundary.md`).

**`host_ext` is audited, never consulted.** The kernel reads no `host_ext` value to make a decision. In Phase 1A it accepts an empty `host_ext` or one whose keys are on a short allowlist of non-decision context (`correlation_id`, `timestamp`), records the keys it received on the frame, and refuses any other key with a named refusal. The key names no consumer: the first consumer passes its own identifier as the correlation id (`2026-12-02-generic-core-and-consumer-boundary.md`). A consumer's mechanisms — the first consumer's pinning, waivers and guard (`2026-12-02-host-profile-contract.md`, `2026-12-02-production-hardening-and-data-control.md`) and the Phase 1B egress revision — never enter `host_ext`: each is held and enforced in the host shell's live-state seam, which passes the kernel only its explicit inputs, and never through a hard-coded kernel branch.

**Policy hooks exist as names only.** `AdmissionPolicy`, `StateUpdateMode` and the `Capabilities` degrade are declared so that later records share one vocabulary; none is built in Phase 1A. The `Embedder` degrade is the existing optional-embedding degrade of `MindCapabilities` (`crates/mindcore-spi/src/lib.rs`), not a new mechanism; the `Batch` degrade — sequential single writes through the same boundary, named on the receipt, built post-gate — is `2026-12-02-batch-production-and-capability-degrade.md`'s. The hooks' semantics are the production record's (`2026-12-02-knowledge-production-and-admission.md`).

**Vocabulary fixed here.** `L0`, `L1`, `L2` name read layers only; the host's autonomy range is written "autonomy level 0–2". One spelling per Mod: `mod-default-rrf`, `mod-actr-decay`, `mod-pov-filter`, `mod-manual-ingest`, `mod-mrs-longctx`. "Watermark" means the frame's recorded input state, defined in `2026-12-02-mind-frame-deterministic-assembly.md`.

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

## Acceptance criteria

- The Phase 1A build contains only the four items listed under "complete contents" above — the five-invariant kernel, the narrow reader, the benchmark harness and the Stage 1 fixture producer — and a review against the grep-able exclusion list finds none of the excluded items: no product batch path, no Mod loader or `mod_state` store, no `DistillationMod` slot.
- `assemble_mind_frame`'s signature carries exactly one optional Mod parameter — the `RetrievalMod` seam — and no general callback or second Mod slot; no other `*Mod` type appears in it (static check).
- `recall_context` behaviour and wire shape are byte-unchanged.
- No Mod is loaded by default; Arm 3 runs with exactly the one deterministic `RetrievalMod` the pre-registration names, through the seam and no other path.
- A `RetrievalMod` that returns an item outside its input list is refused by name; one that only filters or re-orders yields a frame whose visible-candidate set, `M1` and `suppressed[]` equal the Zero-Mod run's.
- Every frame item carries a domain label and its own version.
- The frame records the `host_ext` keys it received; a decision-bearing key is refused by name; the Stage 1 run's audit log is empty or non-decision only.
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
