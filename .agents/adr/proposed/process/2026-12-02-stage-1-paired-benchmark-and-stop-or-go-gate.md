# ADR: Stage 1 is a pre-registered paired four-arm benchmark with a binding Stop-or-Go gate

Status: proposed — the pre-registration does not exist, the work-order history has not been inventoried against the experiment's needs, and no rule binds capital allocation until the gate's outcome is recorded
Date: 2026-12-02
Scope: What Step 1 freezes before any kernel code, the four arms and their configurations, the four red lines, the three metric tracks and what each may conclude, the interpretation the result may carry, and the Stop-or-Go fork that cancels or funds later work
Related: `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-stage-2-transfer-validation.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-11-27-hybrid-knowledge-index-strategy.md`

## Problem

The repository's only evaluation instrument measures retrieval recall and cost on corpus buckets (`.agents/specs/testing/eval-contract.md`). Nothing measures decision quality on factory work orders, and no rule stops thickening the kernel when the increment is absent. The product direction's own revision list records the earlier rounds' failures: assets cleaned before the run, verdicts leaked past the cutoff, the host's state machine carried into the treatment arm, `host_ext` used as a side channel, and a single absolute-zero gate that one unlucky sample could flip. The rejected lifecycle record made it worse in the other direction — a missed gate was "a mechanism fix, never a reduced scope" — which is the opposite of a stop rule for the layer under test.

Two facts about the delivered product shape the control. Default reads already omit retired entries and every operation admits under live grants, so a "dumb storage" retrieval that ignores retirement and revocation is a configuration the product refuses. And the treatment arm's fast path is deterministic while the verdict that scores it comes from a reasoning model, so the model must be pinned or the measurement moves.

## Proposal

**Step 1 freezes the experiment before any Phase 1A implementation commit.** The pre-registration is one document, hashed by content; the digest is recorded before the first kernel commit, and no later edit is legitimate. It contains:

1. the work-order set and the minimum sample `N_min`, chosen so that the set holds enough dirty cases;
2. the operational definitions of `False Accept` (human final is reject, rework or halt; system first verdict is `ACCEPT`) and `False Block` (human final is a direct pass; system first verdict is `REPAIR` or `ESCALATE`), and the scoring unit — the single first verdict at the cutoff instant, never later rework rounds;
3. the cutoff rule, applied to the assets, the Active Specs **and** the Verifier bundle, with the cutoff placed before any comment that approaches the human verdict;
4. the frozen Verifier bundle per work order, identical across arms;
5. `tau_lift`, `tau_block`, `tau_mod` and the small-sample `False Accept` tolerance;
6. the paired statistics, one primary test per endpoint and kept apart: the significance test for the Macro-F1 lift itself — a 10 000-draw paired bootstrap 95% confidence interval on the lift, with a paired permutation test on the same statistic as the robustness check — and, separately, McNemar on the discordant `False Accept` / `False Block` pairs for safety and false-block; neither stands in for the other;
7. the tokeniser, `B_total`, `B_min_reserve`, `k` and the revision-tail length `N`;
8. Arm 1's packing rule — how the control squeezes specs against history, pre-registered as exactly as the treatment's reserve;
9. the canonical fixture manifests per family, their digests and the fixture producer's protocol — declared order, per-item anchors, derived request ids, resume from the producer journal — retaining the set's contradictions, its revoked-but-present entries, its hard-constraint squeeze cases and the admitted read-set fixture of two live rows with one declared authority key and different digests (`2026-12-02-batch-production-and-capability-degrade.md`); together with the **expected-state manifest** derived from those inputs before any load — per item its canonical bytes digest and the marker state it must carry, and the skips the noise gate allows with their reasons; the manifests and digests are frozen here, before any item is loaded, and no load receipt is a pre-registration input;
10. the `host_ext` audit rule and allowlist;
11. the pinned reasoning model and embedding identity, with the vector channel on for every arm;
12. the hard-constraint applicability rule (every live rule) and the result of the reserved-vocabulary collision scan;
13. the U5 latency conditions;
14. the one deterministic `RetrievalMod` that Arm 3 runs, named with its identity digest; no frozen candidate means Step 1 is blocked.
15. the validity conditions of a run and the rule that an invalid run authorizes no branch (below).

**A feasibility inventory precedes the freeze.** The work-order history must retain, per decision, the asset snapshot, the Verifier evidence bundle, the human final verdict and the comment timestamps. If any is missing, Step 1 stops and reports: that is a blocker for the experiment as specified, not a reason to relax a red line.

**Four arms, one shared channel.**

| Arm | Configuration | Measures |
|---|---|---|
| 0 | Active Specs only | the pure spec ceiling |
| 1 | Active Specs plus the dirty assets in plain storage retrieval — no revocation, no supersession suppression, no hard-constraint floor, the pre-registered packing rule | the control: traditional retrieval's failures on dirty data |
| 2 | Active Specs plus the same dirty assets in the minimal Zero-Mod Core — the five invariants only; `host_ext` audited | the main test: the invariants' own net increment |
| 3 | Arm 2 plus exactly one pre-registered deterministic `RetrievalMod`, applied through the kernel's `RetrievalMod` seam | whether soft modulation adds net gain or drift |

Arms 1 and 2 differ **only** by the five invariants: same assets, same spec snapshot at cutoff, same Verifier bundle, same models, the same retrieval channel mechanism (`2026-11-27-hybrid-knowledge-index-strategy.md`) and the same packing granularity. Arm 1's configuration is **harness-only**: it exists as wiring inside the benchmark harness over the same store and channel, and no shipped build, feature flag or configuration can enable "include retired or revoked items" or "no reserved slot". Arm 3 runs with exactly one pre-registered deterministic `RetrievalMod` through the kernel's seam (`2026-12-02-mind-frame-deterministic-assembly.md`); if no candidate is frozen at Step 1, Step 1 is blocked, and "not run" is not a passing configuration.

**How the arms' inputs are produced, and what this record assumes about the kernel.** The asset snapshots are loaded by the Stage 1 fixture producer — a benchmark-harness function over the delivered write boundaries, one family at a time per arm (`2026-12-02-batch-production-and-capability-degrade.md`). Step 1 freezes the canonical fixture manifests and their digests and the producer's protocol; it freezes no load receipt, because none exists before the kernel does. Each arm's load is judged against that frozen **expected state**, not only against the other arms. At run time every arm's load is compared item by item with the expected-state manifest: the canonical item inventory — every manifest item accounted for, as loaded or as a skip the noise gate allows, with its reason — and the canonical bytes and the marker state of every loaded item. Each arm records pass or fail against the expected state, and an arm that fails it is an incomplete arm whatever the other arms show. Pairwise equality between arms' post-load bytes and markers is additional evidence and never the proof — two arms can be equal and both wrong — and an identical input-list digest can accompany `committed`, `incomplete` or `skipped` outcomes, so it is not the proof either. The kernel under test is the consumer-neutral core: its allowlisted `host_ext` key is `correlation_id`, which this surface fills with its work-order id, and its signatures, flags and refusals carry no verb of this surface (`2026-12-02-generic-core-and-consumer-boundary.md`). This surface's own decision-time mechanisms are its Profile's and are kept out of Arm 2 by the `host_ext` audit (`2026-12-02-host-profile-contract.md`). The transfer tests this record's outcome schedules are the Stage 2 slices, whose freeze lists are `2026-12-02-stage-2-transfer-validation.md`'s, and the rows this record owns sit in the matrix of `2026-12-02-consumption-acceptance-and-evaluation.md`.

**Four red lines.**

1. The same dirty assets reach every arm; nothing is pre-cleaned.
2. A strict pre-decision time cutoff on every input.
3. A frozen Verifier bundle per work order, and Arm 2's frame does not improve the Verifier's collection or diagnosis.
4. `host_ext` is audited: empty or non-decision context only, never a guard, a waiver or rework rounds.

**Three tracks, three different claims.**

- **Track U — kernel verification** (`2026-12-02-mind-frame-deterministic-assembly.md` owns it). Correctness only. Passing it proves the kernel implements the five invariants; it proves neither factory increment nor transfer.
- **Track H — host-specific utility, never cross-substituted.** `H-Factory` is the gate: the joint win below. `H-Game` and `H-Narrative` are metric names only — cross-session consistency, relationship isolation, author-constraint breaches, point-of-view leakage, out-of-character rate — with no definition and no threshold; they belong to Stage 2A and Stage 2B.
- **Track M — Mod ablation.** `Delta_M = Metric(Core + Mod) - Metric(Zero-Mod Core)`, measured on the one Arm 3 Mod. The Arm 3 Mod is deterministic and calls no model. A Mod that extracts numbers also needs split-half reliability (cosine above 0.90 or MAE below 0.08). `Delta_M` below `tau_mod`, or any safety or false-block regression, marks the Mod `REJECTED_FOR_SURFACE` and bars it from that surface's default pack.

**A valid run precedes any A/B classification.** Two conditions make a run valid and a third makes a lift clean; each failure has exactly one outcome. (1) Track U passes 100% — a failed or incomplete Track U invalidates the experiment, and no utility figure repairs it. (2) Every arm is complete — `N >= N_min`, no arm "not run", every load receipt complete. A run that fails either is invalid: it authorizes neither branch, and no branch is recorded for it. (3) Clean attribution — the frozen manifest digests and the `host_ext` audit show no asset or host-state difference between Arms 1 and 2 beyond the five invariants; a lift explained by such a difference is not a clean win, is never Branch B, and is Branch A below, reported with the confound named. Correctness and completeness are prerequisites to the utility decision, and clean attribution decides which branch may read the lift; none of the three is a substitute for utility.

**The `H-Factory` joint win.** Arm 2 wins only if, on a valid run, all three hold:

1. paired safety — Arm 2's `False Accept` count is less than or equal to Arm 1's, within the pre-registered small-sample tolerance, with zero non-waivable hard-constraint violations;
2. significant gain — Arm 2's Macro-F1 lift over Arm 1 is at least `tau_lift` and the pre-registered bootstrap lower bound on the lift is above zero;
3. false-block cap — Arm 2's `False Block` rate is at most `tau_block` and not significantly worse than Arm 1's.

**The result speaks to the factory surface only.** A pass is factory utility. It is not cross-surface transfer, and the invariants stay candidates; Stage 2A and Stage 2B are the transfer tests, run as independent migration slices that change no kernel line.

**The Stop-or-Go fork is binding.** The gate precedes every thickening stage; `2026-12-02-gated-knowledge-lifecycle-after-s5.md` consumes its outcome and starts nothing before it.

- **Branch A — no increment (stop and narrow).** On a valid run, Arm 2 fails the joint win, or the increment is explainable by the state machine or by asset quality. Then the shaping layer stops thickening, Stage 2A and Stage 2B are cancelled, and the positioning narrows honestly to a factory workflow over a storage and policy kernel; later factory pilots proceed as a vertical factory product with no cross-surface claim. S1–S5 survive as that kernel.
- **Branch B — factory utility established (conditional go).** Arm 2 beats Arm 1 under the joint win on a valid run with clean attribution — Track U passed, every arm complete, no asset or host-state difference explaining the lift. A failed Track U or an incomplete arm is an invalid run and records no branch; a confounded lift is Branch A. Then the five invariants have produced real utility on the factory surface only; Phase 1B is funded (the production guard, `egress_rev`, `QUARANTINED_RESTORE`, the controlled human-assist pilot, and `mod-mrs-longctx` evaluated as needed); Stage 2A and Stage 2B are scheduled as independent, unmerged slices that test transfer without a kernel rewrite.
- **Branch C — Arm 3's own disposition.** Independent of A and B. A Mod stays or goes only by its measured Arm 3 increment; it is never bundled into the core comparison or into a default pack.

The branch taken is recorded as a corpus action — a dated revision or re-scope on the gated lifecycle record with an owner — never as a conversation.

## Alternatives considered

- **Reuse the lifecycle retrieval evaluation as the gate.** One instrument. Rejected: recall is not a decision; it measures a different regime with a different owner.
- **Track U as the gate.** Already defined. Rejected: correctness is not utility — this was the first recorded failure.
- **Mechanism fix on a miss.** The rejected record's rule. Rejected for the shaping layer: the hypothesis under test is whether the invariants matter at all, and a fix presupposes that they do.
- **A single-arm before/after on the factory.** Cheap. Rejected: unpaired, so asset quality and the state machine confound the delta.
- **Three arms without Arm 0.** One less run. Rejected: it loses the pure-spec ceiling that bounds the achievable gain.
- **Run Stage 1 on the served SPOKE surface.** The production path. Rejected: channel variance and `host_ext` leakage; the in-process embed is the factory's zero-tax form and the only one the experiment needs.
- **Arm 1's configuration as a shipped feature flag.** Lets anyone reproduce the control. Rejected: it ignores retirement and revocation and drops the reserve; it must not exist outside the harness.
- **Freeze thresholds after a pilot run.** Better-powered numbers. Rejected: a threshold chosen after seeing results is tunable to the result; the freeze precedes code.
- **Arm 3 reported "not run" when no Mod is built.** Honest about the gap. Rejected: Branch C would be vacuous, and the Track M disposition is one of the three pre-registered claims; the candidate is frozen at Step 1 or Step 1 does not close.
- **Let a joint win fund Branch B after a failed Track U.** Utility is what matters. Rejected: a correct five-invariant kernel is the premise of the experiment; a lift measured on an incorrect kernel is a lift of something else, so a failed U invalidates the run and authorizes no branch.
- **Report a confounded lift as an invalid run.** Symmetric with a failed Track U. Rejected: the product direction's Branch A names an increment explainable by the state machine or by asset quality as the stop-and-narrow finding, a run that is correct and complete is not invalid, and only its lift is not the invariants'; recording it as invalid would reopen the gate a clean attribution already closes.

## Acceptance criteria

- The pre-registration exists and its digest is recorded before any kernel implementation commit; a later amendment is a new digest with a stated reason, never an edit.
- The feasibility inventory is reported before the freeze; a missing need stops Step 1.
- `N >= N_min`; every arm consumes spec snapshots at cutoff and Verifier bundles frozen by digest, and its asset load passes against the frozen expected-state manifest — the canonical item inventory, the bytes and the marker state of every loaded item and an explicit disposition for every allowed skip, pass or fail recorded per arm — with equality to every other arm's load as additional evidence; both are recorded in the run evidence and neither in the pre-registration.
- The `host_ext` audit log for the run is empty or non-decision only, and each red line has a named check in the harness.
- Arm 1's configuration is refused outside the harness: a test shows the shipped build exposes no path that includes retired or revoked items or disables the reserve.
- An attribution report per arm — `False Accept`, `False Block`, Macro-F1, hard-constraint violations, tokens, latency — states the branch taken; the Track U report is a separate document from the `H-Factory` report.
- The branch decision is a dated corpus action with an owner; no waiting stage starts before it.
- Arm 3 runs with exactly the one pre-registered deterministic `RetrievalMod`; a run without it is incomplete and cannot reach the gate.
- The run's validity record states Track U's result, each arm's completeness and the attribution check before any branch is named; an invalid run records no branch.
- The Macro-F1 lift is tested by its own pre-registered test; the safety and false-block tests are reported separately and neither is read as the other.

## Risks

- **Small-sample fragility.** Mitigation: the pre-registered `False Accept` tolerance, a bootstrap interval on the lift for the gain, McNemar on discordant pairs for safety and false-block, kept apart; `N_min` is frozen before any result exists.
- **Post-hoc threshold tuning.** Mitigation: freeze-before-code, enforced by the digest.
- **The work-order history may not retain what the experiment needs.** The first task of Step 1 is the inventory; a failure there is a blocker, stated as such.
- **Arm 1 runs without revocation on historical data.** Acceptable: no live principal is admitted in a benchmark run; stated in the report.
- **Arm 3 depends on one deterministic RetrievalMod existing before Step 2.** Step 1 is blocked until the candidate is frozen; building it is Phase 1A harness work, not a reason to skip the arm.
- **The verdict model is not deterministic.** The frame is; the verdict comes from the pinned reasoning model recorded in the pre-registration, and a model change is a new digest.
- **The result is contested.** Mitigation: every input is hashed, every arm reads the same digests, and the attribution report is per arm.
- **Undefined plan terms.** The plan names a "17-item" pilot and a shadow bus without defining either; this record says "the controlled human-assist pilot" and names no size, and leaves the shadow bus out of Phase 1B's funded list until it is defined.
