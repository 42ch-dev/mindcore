# ADR: A routing trajectory is an outbound egress under a data-sovereignty rule — default off, consented, isolated per consumer, retained, forgotten, never learned from at rank time

Status: proposed — no sink exists, the egress grant and the forgetting list it depends on are Phase 1B, and the inputs specify a shared cross-consumer log this record refuses
Date: 2026-12-02
Scope: What a routing trajectory is and where it is not stored; who consents and under which grant; per-consumer isolation; retention; forgetting of logs and of trained weights; the rule that the kernel never learns from an outcome; and why nothing of it exists before Phase 1B
Related: `2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`, `2026-12-02-quarantined-restore-and-external-forgetting.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-router-benchmark-and-release-gate.md`

## Problem

Input A specifies a `RoutingTrajectorySink`: one JSONL/SQLite format, shared by every consumer, recording `(domain_id, envelope, decision, resolved evidence ids, external outcome signal)` per routed call, so that a cross-domain training flywheel can mix every consumer's real traffic into one model. Input B is silent on capture; it names the single-turn trajectory only as what must never become history.

The envelope is the most sensitive shape the kernel builds: the current input, the recent window, vitals, and the host's state. A shared, cross-consumer log of it is an egress of every consumer's private content under one format. `domain_id` is a consumer identifier in core data; the outcome signal is a consumer verb. And the records already refuse every piece: reading a datum and sending it to a model are two disclosures, and the second needs its own grant (Phase 1B — `2026-12-02-egress-policy-and-late-result-revocation.md`); the kernel stores `mod_state` opaquely and reads no derived state to decide (`2026-12-02-mod-lifecycle-and-data-sovereignty.md`); no rank-time read of an outcome and no kernel learning rule (`2026-12-02-knowledge-production-and-admission.md`); copies the kernel does not hold are named, not deleted (`2026-12-02-quarantined-restore-and-external-forgetting.md`); no stage writes backwards (`2026-12-02-end-to-end-knowledge-lifecycle.md`).

Two questions the inputs leave open are the ones that matter most: a trained weight is a copy that cannot forget, and the benchmark whose histories would train it has unknown rights.

## Proposal

**The rule is decided before any sink exists.** Nothing here is built before Phase 1B; the decisions are recorded now so the sink is never built without them.

**What a trajectory is.** One record per routed call: the envelope **as sent** — short IDs, summaries, no stable id, because the short-ID table dies with the call (`2026-12-02-recall-envelope-short-id-validation.md`) — the validated decision, and the bytes and anchor digests of any linked evidence the pack carried (`2026-12-02-linked-evidence-hydration.md`). A sample is self-contained in content, never in address: no stable id, because an id in a log lets a log reader address the ledger. There is no `domain_id` field and no outcome field. An outcome is an ordinary Memory record the consumer writes (`2026-12-02-generic-core-and-consumer-boundary.md`); whether and which outcomes may label a trajectory is the consumer's Profile rule, and joining one is the training programme's business, never the kernel's (`2026-12-02-host-profile-contract.md`).

**Where it is not.** Not a Knowledge, Memory or Cognition write; not `mod_state`; not a journal row. A trajectory is an **outbound egress** — bytes leaving the kernel to a sink the host names — and it never feeds back: no read path consults it, no rank changes from it, no Mod reads it, no frame item is derived from it.

**Default off.** No configuration installs a sink and the kernel holds no trajectory store. Capture is enabled per Mind, per consumer, by the owner.

**Consent and grant, both required.** Capture requires an egress grant for the envelope's datum classes **to the sink as a destination class**, and the data owner's recorded consent for those datum classes at a named consent revision that the trajectory carries. A trajectory sink is not a model: nothing is inferred at the far end, bytes are only kept. The egress record's policy maps `(datum class, model class)` today, and a model class is the wrong key for a store (`2026-12-02-egress-policy-and-late-result-revocation.md`); **that record must gain a sink destination class** — a named place bytes are written to and retained, beside its model classes, under the same allow-or-refuse map and the same `egress_rev` on tightening — at the revision that adds router and trajectory coverage, and no sink is built before it lands. Absent the grant or the consent, the routed call proceeds unchanged and no trajectory is written: capture is an observer, and a refusal to log never blocks or degrades a route.

**Isolation per consumer.** A sink belongs to one consumer — one tenant's space. The kernel writes no cross-consumer log and defines no shared format. Input A's cross-domain flywheel is, at most, an operator's composition over per-consumer exports, each under its own consent, performed outside the kernel; it is never a kernel sink.

**Retention.** A retention bound declared by the consumer per sink; entries past it are purged. A log is not monotonic storage — unlike the ledger, which forgets by marker, a trajectory can and must be deleted — and the bound is recorded on the sink's configuration receipt.

**Forgetting reaches the copy.** A forget intent names the sink in its cloud-copy receipt as a copy the kernel does not hold, with the sink's deletion or retention state (`2026-12-02-quarantined-restore-and-external-forgetting.md`); a retained trajectory copy appears by name in a restore's replay report so the owner decides before unseal. The kernel cannot delete what it does not hold and says so.

**Trained weights.** Weights trained on trajectories are a copy that cannot forget, so three rules hold. Training on captured trajectories is a separate owner decision per consumer, recorded before any run — capture consent does not imply it. A model trained on one consumer's trajectories is not served to another consumer without that consumer's recorded consent. And the kernel holds no weights and exposes no `learn`: a trained router is a provider behind the trait (`2026-12-02-active-recall-router-capability.md`), and a changed `RouterIdentity` resets the router to *not yet ablated* on every surface (`2026-12-02-mod-lifecycle-and-data-sovereignty.md`).

**No rank-time learning.** The kernel updates nothing from an outcome at read time. Weights change only between deployments, as a new `RouterIdentity`; a rank changes only through the frame's pure inputs.

**Position.** Phase 1B at the earliest — it cannot precede the egress grant, the sink destination class or the forgetting list — and Branch B. The benchmark's probe sets carry their own rights (`2026-12-02-router-benchmark-and-release-gate.md`).

## Alternatives considered

- **A kernel `RoutingTrajectorySink` writing one cross-consumer format (Input A).** One flywheel. Rejected: a consumer identifier in core data, a consumer verb as a field, and an egress of every consumer's private content under one consent the owner never gave.
- **Store trajectories as Memory records.** One store fewer. Rejected: the envelope carries other principals' content and derived state; a record is recallable, so a model's past routing would re-enter a future frame — the self-excitation the inputs name — and the kernel would then hold a copy it must forget by marker.
- **Store trajectories in `mod_state`.** Namespaced. Rejected: not a Mod's derived state, and the kernel must not read it.
- **Capture by default, opt out.** More data. Rejected: the envelope is the most sensitive bytes in the system; consent precedes capture.
- **Block the route when capture is refused.** Consistent. Rejected: the owner's refusal to log must not cost them the feature; capture observes.
- **Stable ids in the trajectory.** Joinable. Rejected: an id in a log addresses the ledger; bytes and digests make the sample self-contained without it.
- **A kernel `learn()` or an online weight update from outcomes.** Closes the loop. Rejected: the learning-rule refusal; the kernel changes nothing at read time.
- **Forget trajectories by marker like the ledger.** Uniform. Rejected: a log is not monotonic storage; it is purged, and the forgetting list records the copy's state.
- **One cross-consumer model trained on the shared log.** More data per model. Rejected: a cross-consumer model is a consent composition per consumer, never a default; the cost of sovereignty is less data per model.
- **Build the sink before Phase 1B.** Ready for the router. Rejected: without the egress grant and the forgetting list there is nothing to consent under and nothing to forget through.
- **File a sink under a model class.** No change to the egress record. Rejected: a model class names where bytes go to be inferred on; a sink is a store, and a grant written for a model either over-admits every store or misses the one the owner meant. A destination class says what it is.

## Acceptance criteria

- No trajectory sink, store or format exists in Phase 1A or before Phase 1B (grep-able) — the Phase 1A half is the kernel boundary record's exclusion-list row; no default configuration captures anything.
- With capture enabled under a valid egress grant to the sink's destination class and a recorded consent, a routed call writes one trajectory carrying no stable id and no consumer identifier field; with either absent it writes none, and the routed pack is byte-identical to a captured run's.
- The sink destination class and its named refusal are the egress record's row (`2026-12-02-egress-policy-and-late-result-revocation.md`).
- Two consumers' sinks are disjoint; no kernel path reads one consumer's sink on another's behalf.
- An entry past its retention bound is purged; a forget intent names the sink in its cloud-copy receipt; a retained copy is named in a replay report.
- No kernel read path, rank, Mod or frame item consults a trajectory (grep).
- A training run on captured trajectories is a dated owner decision per consumer, recorded before the run; the re-ablation a changed `RouterIdentity` causes is the router capability record's row.
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner, at position Phase 1B.

## Risks

- **Per-consumer sinks mean less training data per model.** Kept: that is the price of sovereignty, and a cross-consumer model remains available as an explicit consent composition.
- **Capture is a second egress surface to audit, and the egress record has no destination class for a store today.** Mitigation: the sink destination class is the egress record's own addition, owed before any sink exists; until it lands no sink is built, and the trajectory carries the consent revision it was written under.
- **A purge is a delete, and the rest of the store never deletes.** Kept: the rule is per store kind — the ledger forgets by marker, a log by deletion — and the forgetting list is the bridge between them.
- **Trained weights outlive every consent a consumer gave.** Stated plainly: that is why training is its own decision and why a changed `RouterIdentity` is a new, unablated router.
