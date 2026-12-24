# ADR: A Host Profile is a consumer-side bundle of verdict rule, human mechanism, admission and update modes, halt disposition and adoption tax — never a kernel switch
Status: proposed — the delivered subset is recorded in the same-name implemented record; unfinished acceptance remains here
Date: 2026-12-02
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-stage-2-transfer-validation.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`, `2026-12-02-quarantined-restore-and-external-forgetting.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-11-25-three-delivery-forms.md`, `2026-11-27-spoke-knowledge-protocol-gaps.md`, `2026-11-28-create-outcome-uncertain-after-commit.md`

## Problem

The kernel boundary record says that learning rules, halt disposition, admission modes and adoption tax are host-side, and stops there. The product direction names three consumers and lists their contents, but nothing tracked says what a Profile *is* — its contract with the kernel — so each consumer will invent one: the first consumer reading `completeness_flags` one way, a game engine another, and an authoring tool not at all.

Two overclaims sit in the product text waiting to leak. "Active Git Specs L1" collides with the read model's `L1`, so a reader cannot tell whether the constraint set is a read layer. "`AutoAdmit` + `ContinuousStream`" can be read as skipping admission, which invariant 3 forbids. Without a record both readings reach the kernel.

The first consumer's decision-time state machine — its action guard, single waivers, snapshot pinning, multi-round rework — must live somewhere. Not in the kernel: the `host_ext` red line exists because it was smuggled there before. Not in the treatment arm: Stage 1 denies it to Arm 2 on purpose. It is Phase 1B host work, and nothing says so.

And a halt: the kernel detects a hard-constraint overflow and halts, and never resolves it (`2026-12-02-hard-constraint-reserve-and-rule-overflow.md`). Three consumers, three dispositions, one kernel rule — and no record of which consumer does what.

## Proposal

The standing decision and implementation evidence for the delivered subset are in
`../../implemented/architecture/2026-12-02-host-profile-contract.md`. That record is authoritative for what runs now. This record retains only the unfinished proposal and acceptance below.

## Alternatives considered

- **Keep the learning rule in a `LearningRuleMod`.** The earlier design's fourth slot. Rejected: the rules are consumer-specific, and a Mod-layer learning rule hands the treatment arm the state-machine advantage Stage 1 must deny it — the leak the revised draft's own revision list records and the kernel boundary record closes.
- **A kernel `profile: Factory | Game | Narrative` parameter.** One switch. Rejected: a kernel branch per consumer is the hard-coding the product note forbids, the kernel's output would depend on a flag the benchmark cannot audit, and it is the first thing the anti-corruption rule bans.
- **Build the first consumer's guard in Phase 1A because it needs it.** Production-ready sooner. Rejected: it is the state machine Stage 1 must deny Arm 2; building it first re-creates the recorded leak and thickens the layer under test.
- **One profile with per-consumer configuration.** Less to write. Rejected: the three differ in kind — a single-shot first verdict, a streaming interaction, an author's pacing — not in parameter values; a configuration surface would hide the differences behind keys.
- **`AutoAdmit` as "skip admission".** Faster streams. Rejected: ACL-first is invariant 3; `AutoAdmit` is an admission *shape* — direct through the gate — and never the absence of a grant check.
- **Dispose of a halt inside the kernel, per consumer.** Fewer host duties. Rejected: the kernel would then know consumers, and `WAITING_HUMAN` is a host process, not a frame state the kernel can hold.
- **Write the Game and Narrative thresholds now so the record is complete.** Complete on day one. Rejected: no measurement exists; a threshold written before Stage 2A/2B is a guess that would bind the slice it claims to test.
- **Treat Narrative's "disclosure pacing" as a frame budget concern.** Fits the token model. Rejected: it is an author-process constraint; the kernel's hard-constraint notion does not cover it, and forcing it into a budget would invent a requirement.
- **No Profile record until Branch B.** Wait for the contents. Rejected: the kernel-to-Profile contract — four items — is needed now so the Stage 1 harness and the Phase 1B plan share one shape; the contents can wait, the contract cannot.
- **Put the first consumer's governance detail in this record's table.** One place for everything. Rejected: the table would carry Phase 1B mechanisms beside Phase 1A facts, and a reader could not tell which side of the gate a row sits on; the hardening record owns every Phase 1B mechanism.
- **Adopt the earlier design's recommended starting Mods per consumer.** A ready default pack. Rejected: the revised draft requires Arm 3 before any default pack; a starting pack is the claim the ablation has not yet supported.
- **Let the first consumer's verbs stand in core records because it is the only consumer today.** Rejected (generic-core record): the product is a generic core; the verbs live here, and the core says "the first consumer".

## Acceptance criteria

- Every host obligation a Profile carries maps to one of the four contract items; the review lists the mapping.
- An `AutoAdmit` write in any profile admits before any read, and an admitted one lands: the Stage 2A slice shows both halves — an unauthenticated `AutoAdmit` composition refused with `NOT_AUTHORIZED` before any stream hit, and an admitted one visible in the next frame after release re-verification.
- The Stage 1 harness records a halt as a halted work order; the Stage 1 run's `host_ext` audit is empty or non-decision only, and its keys are `correlation_id` and `timestamp`.
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner, each at its gate position.

## Risks

- **The first consumer's column reads as decided.** Mitigation: every row names Phase 1B or Stage 2A/2B as its position; nothing is built before the gate, and the acceptance rows say so.
- **`PinnedSnapshot` collides with the frame's explicit `now` input.** Stated: a work order pins its frame by pinning `now` and the watermark; the mechanism is built on that in Phase 1B, not beside it.
- **A consumer may ignore `completeness_flags`.** Mitigation: `overflow_halt` is named so it cannot be mistaken for a completeness note, and this record makes disposition the consumer's stated obligation.
- **The two admission shapes may not fit the Game's streaming writes.** Mitigation: `ContinuousStream` is an update mode; the write is still admitted and still one of the two shapes — the Stage 2A slice tests it before it is claimed.
- **Branch A cancels two of the three columns.** Kept: that is what the gate is for; the record is written so the cancellation costs no kernel change.
- **Three records share the first consumer's column** — this one, the hardening record and the egress and quarantine records. Mitigation: the split is by kind — this record is the mapping and the policy, the hardening record every Phase 1B mechanism, egress and quarantine their own mechanisms — and each cites the others by name.
