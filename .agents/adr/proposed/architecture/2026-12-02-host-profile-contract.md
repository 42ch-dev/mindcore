# ADR: A Host Profile is a consumer-side bundle of verdict rule, human mechanism, admission and update modes, halt disposition and adoption tax — never a kernel switch

Status: proposed — only the first consumer has a production surface, its decision-time mechanisms are excluded from Stage 1 and belong to Phase 1B, and the other two consumers are Stage 2A/2B slices whose thresholds, latency budgets and transfer results do not exist
Date: 2026-12-02
Scope: What a Host Profile is and may decide, what it may never do to the kernel, the kernel-to-Profile contract, the three named consumers' contents as the product direction states them, which of those contents exist before the Stage 1 gate, who disposes of a halt, where each consumer's Phase 1B mechanism and Stage 2 slice are recorded, and the vocabulary that keeps consumer verbs on this side of the boundary
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-stage-2-transfer-validation.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`, `2026-12-02-quarantined-restore-and-external-forgetting.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-11-25-three-delivery-forms.md`, `2026-11-27-spoke-knowledge-protocol-gaps.md`, `2026-11-28-create-outcome-uncertain-after-commit.md`

## Problem

The kernel boundary record says that learning rules, halt disposition, admission modes and adoption tax are host-side, and stops there. The product direction names three consumers and lists their contents, but nothing tracked says what a Profile *is* — its contract with the kernel — so each consumer will invent one: the first consumer reading `completeness_flags` one way, a game engine another, and an authoring tool not at all.

Two overclaims sit in the product text waiting to leak. "Active Git Specs L1" collides with the read model's `L1`, so a reader cannot tell whether the constraint set is a read layer. "`AutoAdmit` + `ContinuousStream`" can be read as skipping admission, which invariant 3 forbids. Without a record both readings reach the kernel.

The first consumer's decision-time state machine — its action guard, single waivers, snapshot pinning, multi-round rework — must live somewhere. Not in the kernel: the `host_ext` red line exists because it was smuggled there before. Not in the treatment arm: Stage 1 denies it to Arm 2 on purpose. It is Phase 1B host work, and nothing says so.

And a halt: the kernel detects a hard-constraint overflow and halts, and never resolves it (`2026-12-02-hard-constraint-reserve-and-rule-overflow.md`). Three consumers, three dispositions, one kernel rule — and no record of which consumer does what.

## Proposal

**This is a consumer-side record.** Every verb in it — work order, verdict, `WAITING_HUMAN`, guard, ledger — is a consumer's and appears in no core signature, data model or allowlist. The generic concepts these map onto — verdict, outcome, approval, policy, settlement, admission, state update — and the mapping table that is the only place the bridge exists are `2026-12-02-generic-core-and-consumer-boundary.md`'s. The core-level records say "the first consumer" or cite this record; the details live here.

**A Host Profile is a named, host-side bundle with five slots.** (1) the learning and feedback rule, (2) the hard-constraint and human mechanism, (3) the admission mode and the update mode, (4) the halt disposition, (5) the adoption tax — the delivery form and its channel cost. The kernel has no Profile switch, no Profile parameter and no knowledge of which consumer is calling. A Profile is realised entirely in the host shell around the kernel.

**The kernel-to-Profile contract is exactly four things.**

1. `host_ext` — audited, allowlisted to `correlation_id` and `timestamp`, refused when decision-bearing (`2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-generic-core-and-consumer-boundary.md`). A consumer's mechanisms travel here and in the host shell, never in a kernel branch.
2. The halted frame — `overflow_halt` with `overflowed_rule_ids[]`, `overflow_needed_tokens` and `overflow_budget`. The kernel detects; the consumer disposes.
3. `completeness_flags` — the consumer reads them; the kernel never resolves them.
4. The write boundaries — a consumer's feedback enters as attributed writes, singly or in a batch (`2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-batch-production-and-capability-degrade.md`).

**Three consumers, as the product direction states them.** No row below is a threshold, a budget or a result.

| Slot | First consumer — the Stage 1 surface | Game NPC — Stage 2A slice | Narrative — Stage 2B slice |
|---|---|---|---|
| Learning and feedback | a single-reversal terminal ledger: only the external `MERGED_ACCEPTED` and `HUMAN_ACCEPTED` outcomes count; CI green is intermediate evidence; a reversal lands at most once | in-session interaction: player dialogue, quest outcomes and author hot-fixes update relations and memory | author revision: explicit edits and chapter finalization update the character arc and the setting |
| Hard constraints and human mechanism | Active Git Specs with `waivable: true/false`; autonomy level 0–2; `WAITING_HUMAN`; `OUTCOME_UNKNOWN` reconciliation; the `Pre-Execution Guard` | author world-view red lines; engine-state grounding; no operations-console escalation — the engine's safe line is the floor | canon and draft isolation; point-of-view knowledge boundary; author disclosure pacing, which is not a real-time frame budget |
| Admission and update mode | specs and habits through `ManualGate`; inside a work order `PinnedSnapshot` with live hard constraints | in-session memory through `AutoAdmit` with `ContinuousStream` | settings through `ManualGate`; plot advances by timeline versioning |
| Halt disposition | `WAITING_HUMAN` | the engine's safe line | author confirmation |
| Adoption tax | Rust embed, SPOKE Connect or NAPI-RS — no extra channel tax | Unity or Unreal C-ABI, or a local bridge, plus an end-to-end dialogue latency budget | authoring-tool timeline integration; buyer evidence is weaker than the game surface and no demand is fabricated |

**The first consumer's governance detail lives in the hardening record.** Autonomy readiness and its four preconditions, the `WAITING_HUMAN` state machine, the unified guard, the single-reversal ledger's settlement id, source synchronisation and reconnect, pause-learning, corrections with a term, and the isolated take-over and per-Mind exit are all `2026-12-02-production-hardening-and-data-control.md`'s — all recovered prior design input, all Phase 1B, all this consumer's. This record owns which consumer uses which; that record owns the mechanisms.

**What the three share, by construction.** Every consumer's admission — including `AutoAdmit` — is an admitted write: a live grant is read before any cache or stream hit, because the kernel admits before it reads and no Profile can change that order. Every consumer's hard constraints ride the reserved vocabulary and the reserve order of `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`; a Profile never ranks its own rules and never waives one inside the kernel. Every consumer's halt is the same halted frame. A session's memory flush under `ContinuousStream` is a batch through the Memory boundary (`2026-12-02-batch-production-and-capability-degrade.md`), not a stream that bypasses review.

**`ContinuousStream` against the release re-verification.** A stream's writes are each an admitted write with its own receipt; a frame's release transaction re-reads the grants and the snapshot once per frame, whatever the stream's mode. A stream never holds a frame open: a frame assembled mid-stream is valid for its watermark until the next call re-assembles, and a write that lands after release is on the next frame (`2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`).

**`OUTCOME_UNKNOWN` is not `OUTCOME_UNCERTAIN`.** The delivered `OUTCOME_UNCERTAIN` is a binding's create receipt — the store saying a commit's acknowledgement was lost (`2026-11-28-create-outcome-uncertain-after-commit.md`). `OUTCOME_UNKNOWN` is this consumer's host-side reconciliation state for an external action whose receipt was lost, resolved by a read-only probe before anything is confirmed or retried. One is a kernel answer; the other is a Profile state. The Profile record owns the state machine's policy; the hardening record owns its mechanism.

**What this record does not claim.** No `H-Game` or `H-Narrative` definition, threshold or sample size; no transfer result; no dialogue latency figure; no Game or Narrative build. Stage 2A and Stage 2B are independent, unmerged slices that change no kernel line, each with its own freeze list (`2026-12-02-stage-2-transfer-validation.md`), and both are cancelled under Branch A (`2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`). The kernel stays a candidate until they run. The earlier design's "recommended starting Mods" per consumer are not adopted: every Mod defaults off and Arm 3 decides per surface (`2026-12-02-mod-lifecycle-and-data-sovereignty.md`).

**Egress and forgetting are Phase 1B and have their own records.** A Profile's egress policy and ceilings — which datum classes may reach which model classes — are `2026-12-02-egress-policy-and-late-result-revocation.md`'s; the forgetting list and quarantine restore are `2026-12-02-quarantined-restore-and-external-forgetting.md`'s. A Profile decides the policy; neither mechanism is a Profile's to build.

**Vocabulary fixed here.** `L0`, `L1` and `L2` name read layers only. The first consumer's autonomy range is "autonomy level 0–2", which is the earlier design's `L0_PREVIEW`, `L1_ASSISTED` and `L2_AUTONOMOUS`; its constraint set is "Active Git Specs", never "L1". A `waivable` rule is waived by the Profile, never by the kernel, and no waiver mechanism exists before Phase 1B. `ContinuousStream` is an update mode, not an admission shape; both admission shapes are `2026-12-02-knowledge-production-and-admission.md`'s. In the generic vocabulary this record's "first verdict" is a verdict from a frame, its "terminal state" an outcome, its `WAITING_HUMAN` and waiver an approval, its autonomy level a policy, its ledger a settlement (`2026-12-02-generic-core-and-consumer-boundary.md`).

**Before the gate: the first consumer's production side only.** Zero-Mod is not "no host": the Stage 1 assets were produced by the first consumer, and its terminal states sit in the ledgers as ordinary writes. What Stage 1 excludes from Arm 2 is the first consumer's *decision-time* state machine — the guard, waivers, pinning, multi-round rework — and the `host_ext` audit enforces the exclusion. The Stage 1 harness disposes of a halt by recording the work order as halted, not by deciding it. Nothing in this record is built in Phase 1A.

**After the gate.** Branch B funds Phase 1B: the first consumer's guard, waivers, pinning, the egress policy, quarantine restore, and the controlled human-assist pilot, whose size the plan does not define and whose scope the hardening record recovers from the earlier design. Stage 2A and Stage 2B run the Game and Narrative slices with their `H-` definitions and adoption-tax decisions frozen first. Under Branch A the Game and Narrative columns are cancelled and the first consumer's column narrows to a vertical.

## Alternatives considered

- **Keep the learning rule in a `LearningRuleMod`.** The earlier design's fourth slot. Rejected: the rules are consumer-specific, and a Mod-layer learning rule hands the treatment arm the state-machine advantage Stage 1 must deny it — the leak 2.1.1's own revision list records and the kernel boundary record closes.
- **A kernel `profile: Factory | Game | Narrative` parameter.** One switch. Rejected: a kernel branch per consumer is the hard-coding the product note forbids, the kernel's output would depend on a flag the benchmark cannot audit, and it is the first thing the anti-corruption rule bans.
- **Build the first consumer's guard in Phase 1A because it needs it.** Production-ready sooner. Rejected: it is the state machine Stage 1 must deny Arm 2; building it first re-creates the recorded leak and thickens the layer under test.
- **One profile with per-consumer configuration.** Less to write. Rejected: the three differ in kind — a single-shot first verdict, a streaming interaction, an author's pacing — not in parameter values; a configuration surface would hide the differences behind keys.
- **`AutoAdmit` as "skip admission".** Faster streams. Rejected: ACL-first is invariant 3; `AutoAdmit` is an admission *shape* — direct through the gate — and never the absence of a grant check.
- **Dispose of a halt inside the kernel, per consumer.** Fewer host duties. Rejected: the kernel would then know consumers, and `WAITING_HUMAN` is a host process, not a frame state the kernel can hold.
- **Write the Game and Narrative thresholds now so the record is complete.** Complete on day one. Rejected: no measurement exists; a threshold written before Stage 2A/2B is a guess that would bind the slice it claims to test.
- **Treat Narrative's "disclosure pacing" as a frame budget concern.** Fits the token model. Rejected: it is an author-process constraint; the kernel's hard-constraint notion does not cover it, and forcing it into a budget would invent a requirement.
- **No Profile record until Branch B.** Wait for the contents. Rejected: the kernel-to-Profile contract — four items — is needed now so the Stage 1 harness and the Phase 1B plan share one shape; the contents can wait, the contract cannot.
- **Put the first consumer's governance detail in this record's table.** One place for everything. Rejected: the table would carry Phase 1B mechanisms beside Phase 1A facts, and a reader could not tell which side of the gate a row sits on; the hardening record owns every Phase 1B mechanism.
- **Adopt the earlier design's recommended starting Mods per consumer.** A ready default pack. Rejected: 2.1.1 requires Arm 3 before any default pack; a starting pack is the claim the ablation has not yet supported.
- **Let the first consumer's verbs stand in core records because it is the only consumer today.** Rejected (generic-core record): the product is a generic core; the verbs live here, and the core says "the first consumer".

## Acceptance criteria

- The kernel exposes no Profile parameter, enum or switch; a grep finds no consumer identifier in kernel code (the anti-corruption grep of the generic-core record).
- Every host obligation a Profile carries maps to one of the four contract items; the review lists the mapping.
- Every generic concept the mapping uses has a row in the generic-core vocabulary table.
- An `AutoAdmit` write in any profile admits before any read: the Stage 2A slice shows an unauthenticated `AutoAdmit` write refused with `NOT_AUTHORIZED`.
- The kernel's halted frame carries what a consumer needs to dispose — the rules whole, the unfit ids, the budget gap and the watermark — and no `M2`.
- The Stage 1 harness records a halt as a halted work order; the Stage 1 run's `host_ext` audit is empty or non-decision only, and its keys are `correlation_id` and `timestamp`.
- No `H-Game` or `H-Narrative` threshold, latency budget or transfer claim appears in tracked text before its slice runs.
- "Active Git Specs" and "autonomy level 0–2" are the spellings; `L1` names a read layer only; `OUTCOME_UNKNOWN` and `OUTCOME_UNCERTAIN` are never used one for the other.
- No waiver mechanism, guard, pin or egress revision exists in the Phase 1A build (grep-able); each is named in the hardening or egress record with its Phase 1B position.
- Every Phase 1B mechanism this record cites resolves to the hardening, egress or quarantine record and to no other; every Stage 2 decision resolves to the Stage 2 record.
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner, each at its gate position.

## Risks

- **The first consumer's column reads as decided.** Mitigation: every row names Phase 1B or Stage 2A/2B as its position; nothing is built before the gate, and the acceptance rows say so.
- **`PinnedSnapshot` collides with the frame's explicit `now` input.** Stated: a work order pins its frame by pinning `now` and the watermark; the mechanism is built on that in Phase 1B, not beside it.
- **A consumer may ignore `completeness_flags`.** Mitigation: `overflow_halt` is named so it cannot be mistaken for a completeness note, and this record makes disposition the consumer's stated obligation.
- **The two admission shapes may not fit the Game's streaming writes.** Mitigation: `ContinuousStream` is an update mode; the write is still admitted and still one of the two shapes — the Stage 2A slice tests it before it is claimed.
- **Branch A cancels two of the three columns.** Kept: that is what the gate is for; the record is written so the cancellation costs no kernel change.
- **Three records share the first consumer's column** — this one, the hardening record and the egress and quarantine records. Mitigation: the split is by kind — this record is the mapping and the policy, the hardening record every Phase 1B mechanism, egress and quarantine their own mechanisms — and each cites the others by name.
