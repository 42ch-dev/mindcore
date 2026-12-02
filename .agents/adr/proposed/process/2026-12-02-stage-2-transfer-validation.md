# ADR: Transfer is tested by two independent migration slices after Branch B — Game, then Narrative — with definitions frozen first and no kernel rewrite

Status: proposed — both slices are scheduled only by the gate's Branch B, neither `H-Game` nor `H-Narrative` has a definition or a threshold, the adoption taxes are undecided, and nothing may run before Stage 1; the record fixes what each slice freezes and what its result may claim
Date: 2026-12-02
Scope: The two migration slices that test whether the five candidate invariants transfer — their independence, their position after Branch B, the no-kernel-rewrite rule, what each freezes before it runs, the adoption-tax decisions, the streaming-admission invariant test, the surface-only claim a result may carry, whether a slice's arms include a model-backed router, and when the narrative freeze list may adopt SMR
Related: `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-11-25-three-delivery-forms.md`, `2026-11-27-spoke-knowledge-protocol-gaps.md`, `2026-12-02-router-model-selection-and-benchmark-program.md`, `2026-12-02-active-recall-router-capability.md`

## Problem

The product direction names Stage 2A (Game NPC) and Stage 2B (Narrative) as independent migration slices that test whether the five candidate invariants transfer without rewriting the kernel, forbids merging them, and lists their metrics as names only. The benchmark record says the same and stops. Nothing says what a slice *is* — its script, its arms, what it freezes, who reads the result — so the first slice will be designed after the gate under schedule pressure, with thresholds chosen after seeing results.

The adoption taxes are undecided: a Unity or Unreal C-ABI or a local bridge for the game surface; an authoring-tool timeline integration for narrative, with the direction's own note that buyer evidence is weaker there and no demand is to be fabricated. A tax undecided becomes a tax paid twice.

The synthetic second consumer proves composability, not transfer (`2026-12-02-generic-core-and-consumer-boundary.md`). Without this record the two are easily confused, and the kernel is crowned universal on a compile-time test.

## Proposal

**Two slices, independent, unmerged, after Branch B only.** Stage 2A and Stage 2B run as separate experiments with separate pre-registrations, separate fixtures and separate reports, and neither cites the other's result. Under Branch A both are cancelled (`2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`). Their scheduling is Branch B's; their order is the owner's — the direction suggests the low-cost game slice first because buyer evidence is stronger there.

**No kernel rewrite.** A slice runs the Layer A kernel — the five invariants, `assemble_mind_frame` and the write boundaries — exactly as it passed Stage 1. A slice that cannot pass without a kernel change records a failed transfer and the change it would have needed; it does not patch the kernel. A kernel change between the slices is a new Stage 1. The full SPI is not claimed byte-identical to Stage 1: its post-gate provider extension is bounded in the router-arm paragraph below.

**What each slice freezes before it runs.** Its own pre-registration, hashed by digest under Stage 1's discipline, contains:

1. the `H-` metric definitions — the direction names them only. Game surface: cross-session consistency, multi-player relationship isolation, author hard-constraint breaches, and end-to-end dialogue latency measured on the chosen channel, broken out into assembly, inference and channel and adoption overhead. Narrative surface: point-of-view leakage, long-span character arc out-of-character rate, author disclosure pacing accuracy. The narrative freeze list **may adopt the paper's SMR definitions** as its `H-Narrative` metric, and only inside this hashed pre-registration and only once `MemReal-Bench`'s release and licence are recorded as dated facts; until then any dialogue-memory probe the slice freezes is an in-house SMR-style set under the evaluation contract, with its source named. A standalone router probe's number is never the slice's evidence (`2026-12-02-router-model-selection-and-benchmark-program.md`).
2. the thresholds and the minimum sample.
3. the fixture script. Game: multi-session, multi-player, with author hard constraints and a mid-session rule hot-fix that retracts an old setting. Narrative: multi-chapter, multi-viewpoint — one character knows what another does not — with a canon revision.
4. the arms: traditional retrieval, the Zero-Mod Core, and the Core plus exactly one Mod through the seam — the same rule as Arm 3, one deterministic Mod, ablated. **Whether the arms also include a model-backed router is stated here, per slice**: a router arm is `Core + router` under a pinned `RouterIdentity` (item 5), compared against the same `Zero-Mod Core` arm with the hard part byte-identical, and it is its own arm — never a Mod and a router in one arm, so the delta is attributed (`2026-12-02-active-recall-router-capability.md`).
5. the pinned model and embedding identity — and every router arm's `RouterIdentity`.
6. the adoption-tax decision.
7. the Track U re-run — U1 to U4 and U5 byte parity on the slice's own fixtures, because "transfer as is" is a claim about the invariants, not only about utility; U5's latency is a metric the slice measures under item 8, not a test the re-run asserts.
8. the latency evidence: the end-to-end dialogue latency observed on the chosen channel against the slice's pre-registered bound, with assembly (under the U5 conditions), inference, and channel and adoption overhead broken out beside it — the end-to-end figure is the measurement and the breakdown explains it; neither replaces the other and no component figure is summed in place of the measurement.

**The adoption-tax decision.** Game: a C-ABI into Unity or Unreal, or a local bridge over the daemon's Unix socket (`2026-11-25-three-delivery-forms.md`) — decided in the pre-registration, with the channel cost measured, because the direction records that SPOKE carries an adaptation tax for those engines. Narrative: an authoring-tool timeline integration, or none — the slice may decide that the buyer evidence does not justify a tax and run in-process; that is a recorded decision, not an omission.

**The streaming-admission invariant test.** The game surface's `AutoAdmit` with `ContinuousStream` is a Stage 2A invariant test, not a new invariant, and it runs on the Layer A kernel exactly as it passed Stage 1 — where Memory is `capture` then `review` and no direct Memory write exists. The host-side composition is therefore named and adds no kernel write path: the game host shell issues `capture` and, under its `AutoAdmit` policy, immediately issues the deterministic `review` decision the policy names — `promote`, with no model and no human in the loop — so the write lands live through two delivered boundary calls and is still an admitted write with a receipt. The test has two halves, and a negative-only run does not pass it. Negative: an unauthenticated `capture` or `review` is refused with `NOT_AUTHORIZED` before any cache or stream hit (`2026-12-02-host-profile-contract.md`). Positive: an admitted composed write becomes live and is visible in the next frame assembled after release re-verification, and is absent from a frame whose watermark predates it. A slice that cannot show both halves records a failed transfer and the kernel change it would have needed (`2026-12-02-knowledge-production-and-admission.md`).

**Narrative's pacing is not a frame budget.** Author disclosure pacing is an author-process constraint the kernel's hard-constraint notion does not cover (`2026-12-02-hard-constraint-reserve-and-rule-overflow.md`). The narrative slice measures it as an `H-Narrative` metric from the host side and does not push it into the reserve.

**What a result may claim.** A pass on one slice: the five invariants transferred to that surface, under that fixture, with that tax. It is not universality, not transfer to the other surface, and not a claim about any third surface. A fail: the invariants did not transfer as is, and the recorded kernel change is the evidence. Either result is a dated corpus action on the gated lifecycle record (`2026-12-02-gated-knowledge-lifecycle-after-s5.md`).

**A router arm is transfer evidence for that surface, and the router never moves into Stage 1.** A model-backed router is post-gate and in no Stage 1 arm; a slice that runs one adds it before the slice, never during it. What it adds is the post-gate SPI provider extension — the `ActiveRecallRouter` trait, `MindCapabilities.router`, the `Route` task kind and the `route_recall` operation — pinned by version in the slice's pre-registration, never a Layer A change: the five invariants, `assemble_mind_frame` and the boundaries are the Stage 1 bytes, and the Layer A kernel diff over the slice's run stays empty. The full SPI is not byte-identical to Stage 1 once that extension is pinned, and no record claims it is. Its result — the router's increment on that surface, under that fixture, with that tax — is that surface's transfer evidence for the router, as the slice's own result is for the five invariants: it is not `H-Factory` evidence, it does not re-open Stage 1, it is not the other slice's evidence, and a pass on either slice is not universality. A router benchmark never substitutes for a Stage 1 or a Stage 2 result, and the SMR a standalone probe reports is not `H-Narrative` until this slice freezes and runs it (`2026-12-02-router-model-selection-and-benchmark-program.md`).

## Alternatives considered

- **Merge the slices into one test.** Half the cost. Rejected: the direction forbids it — a merged test measures an average of two surfaces and cannot say which transferred.
- **Run a slice before Stage 1.** Earlier evidence. Rejected: the gate precedes every thickening; a slice before the gate is thickening.
- **Prove transfer by a fixture inside the MIND ladder.** Cheap. Rejected — the prior decision this direction replaces: generality is a migration property, not a fixture property.
- **Allow a kernel patch when a slice fails.** Salvage the result. Rejected: the test is "without kernel rewrite"; a patch converts a failed transfer into an unmeasured one.
- **Write the thresholds now so the record is complete.** Rejected: no measurement exists; a threshold written before the fixture is a guess that binds the slice it claims to test.
- **Skip the narrative slice because buyer evidence is weak.** Save cost. Rejected: the direction schedules it independently and forbids fabricating demand; not fabricating demand is not the same as not testing transfer.
- **Use SPOKE for Unity or Unreal without measuring the tax.** Assume zero. Rejected: the direction records the adaptation tax; an unmeasured tax is a hidden latency and a hidden channel variance.
- **Treat the synthetic consumer's pass as the transfer result.** Already have it. Rejected: composability is not transfer (generic-core record).
- **Report only the component figures and never the end-to-end one.** Keeps the split clean. Rejected: assembly and inference alone cannot substantiate the user-facing budget; the end-to-end dialogue latency is measured on the channel and the breakdown is reported beside it — never one summed number in place of the measurement, never the components without it.
- **Reuse Stage 1's `H-Factory` thresholds.** One threshold set. Rejected: Track H is never cross-substituted.
- **Run the slices without re-running Track U on the new fixtures.** Utility only. Rejected: "transfer as is" is a claim about the invariants; utility without the invariants holding is a different kernel.
- **Merge the slices' reports into one transfer verdict.** One decision. Rejected: two surfaces, two claims; a merged verdict is the universality claim the direction refuses before both run.
- **Add a direct Memory write path for the game's `AutoAdmit`.** One kernel call. Rejected: the slice runs the kernel unchanged and tests transfer as is; composing `capture` with an immediate deterministic `review` honours the policy through the delivered boundary, and a new write path is the kernel rewrite the slice forbids.
- **Put the router in every slice's arms by default.** Measured everywhere. Rejected: a slice tests whether the five invariants transfer as is; a router arm is a second question the slice answers only if it froze it, and a slice that must add one to pass has recorded a failed transfer (`2026-12-02-active-recall-router-capability.md`).
- **Adopt the paper's SMR definitions now as `H-Narrative`.** A ready definition. Rejected: the benchmark behind them is unreleased and unlicensed as of 2026-12-02; the slice may adopt them only after that is a dated fact, and inside its own hashed pre-registration (`2026-12-02-router-model-selection-and-benchmark-program.md`).
- **Read a standalone router probe as the narrative slice's result.** Reuse a run. Rejected: the probe is not the slice's fixture, tax or pre-registration; a slice's evidence is its own run.

## Acceptance criteria

- Each slice's pre-registration exists with its digest before any slice code; items 1 to 8 are all present.
- No slice runs before the gate's Branch B is recorded as a corpus action; under Branch A neither runs.
- The Layer A kernel diff over a slice's run is empty — a router arm's SPI provider extension is pinned in the pre-registration before the slice, never added during it; a slice that needed a Layer A change records a failed transfer and the change.
- Each slice reports Track U on its own fixtures, its `H-` metrics, the end-to-end dialogue latency with its assembly, inference and channel breakdown against the pre-registered bound, the measured adoption tax, and a conclusion stated as surface-only.
- The narrative slice records its adoption-tax decision even when the decision is none.
- The game slice shows both halves of the streaming-admission test: an unauthenticated `AutoAdmit` composition refused before any stream hit, and an admitted one visible in the next frame after release re-verification; the kernel diff is empty for both.
- The synthetic consumer's result appears in no slice's report as transfer evidence.
- Neither slice's report cites the other's result.
- Each slice's pre-registration states whether its arms include a model-backed router; a router arm pins its `RouterIdentity`, no slice carries a Mod and a router in one arm, and the router is in no Stage 1 arm.
- The narrative slice adopts SMR as `H-Narrative` only inside its hashed pre-registration and only after `MemReal-Bench`'s release and licence are recorded as dated facts; no slice cites a standalone router probe as its result.
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner, at positions Stage 2A and Stage 2B.

## Risks

- **Two slices double the cost.** Kept: independence is the decision; each is low-cost by design — a script fixture, not a product.
- **A slice designed after the gate under schedule pressure.** Mitigation: this record fixes the freeze list; the digest discipline is Stage 1's.
- **A kernel change between the slices.** Mitigation: it is a new Stage 1 by rule.
- **The narrative tax may be none, which reads as a gap.** Mitigation: recorded as a decision with the evidence.
- **A pass on the game slice invites the universality claim before narrative runs.** Mitigation: the claim rule is surface-only and the gated lifecycle records each result separately.
- **A router arm in a slice doubles its cost and invites a universality claim.** Mitigation: the arm is the slice's frozen choice, the claim rule is surface-only, and a router benchmark never crowns universality (`2026-12-02-router-model-selection-and-benchmark-program.md`).
