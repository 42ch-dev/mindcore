# ADR: A Mod owns only mod_state[mod_id]: manifest, load, unload, replace, ablation and core-asset isolation
Status: proposed — the delivered subset is recorded in the same-name implemented record; unfinished acceptance remains here
Date: 2026-12-02
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-11-27-dual-store-knowledge-boundary.md`, `2026-11-19-cognition-carrier.md`, `2026-11-27-canonical-knowledge-format.md`, `2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-routing-trajectory-data-sovereignty.md`, `2026-12-02-write-path-delta-sensor.md`, `2026-12-02-router-model-selection-and-benchmark-program.md`

## Problem

The kernel boundary record draws the Mod slot boundary — three slot kinds, soft modulation only, every Mod defaults off, one pure `RetrievalMod` seam in Phase 1A — and stops at the seam. The product direction adds a sovereignty rule: a Mod reads and writes only its own `mod_state[mod_id]`, and unloading or replacing a Mod leaves the core assets untouched. Nothing tracked says what that store is, who versions it, what a Mind declares when it loads a Mod, or what replace means when the new version reads a different shape.

Three questions have no home, and each one gets an ad hoc answer the first time a Mod is loaded: where a `CognitiveMod` keeps its vector between calls; what happens to that vector when the Mod is replaced; and whether a `DistillationMod` that produces Knowledge is a Mod write or a host write. The production record answers the third — a Mod proposes and the host submits — and this record carries the consequence.

The ablation rule exists as an experiment — Arm 3, Track M — but not as a lifecycle state. Nothing says that a Mod which has never been ablated is in a different position from one that was ablated and rejected, or that a Mod accepted on one surface is unproven on another.

And a retraction reaches derived state too: when a source is withdrawn, the habits and relations a Mod derived from it must be shielded at once, not after a background recompute. In Phase 1A no Mod has state, so the rule is recorded here as the Mod-side owner and built with the loader.

## Proposal

The standing decision and implementation evidence for the delivered subset are in
`../../implemented/architecture/2026-12-02-mod-lifecycle-and-data-sovereignty.md`. That record is authoritative for what runs now. This record retains only the unfinished proposal and acceptance below.

## Alternatives considered

- **A `LearningRuleMod` as a fourth slot.** The earlier design's table. Rejected: the revised draft moves the learning rules to the consumer's Profile; the kernel boundary record already refuses the placement, and the production record shows feedback entering as a write.
- **A fourth ledger for behavioural evidence with its own settlement.** The earlier design's second track. Rejected: the revised draft fixes three ledgers; behavioural state a Mod derives lives in that Mod's `mod_state`, and its settlement operators are Mod internals, not kernel rows.
- **Let a Mod write a Fact or a document directly.** Fewer host steps. Rejected: a Mod writing Knowledge is an unattributed author; the dual-store record forbids pipeline-authored documents; a DistillationMod proposes and the host submits under its principal.
- **Store a `CognitiveMod`'s vector on the Cognition carrier.** One store fewer. Rejected: the carrier is the Mind's current judgment (`2026-11-19-cognition-carrier.md`); a Mod's state is not a judgment, and putting it there makes every unload a carrier write.
- **Delete `mod_state` on unload.** No residue. Rejected: a reload would lose state the Mod paid to compute; a purge is a separate, explicit decision with its own record in the receipt.
- **Auto-migrate state on replace.** Seamless upgrades. Rejected: a migration written by the old Mod is the old Mod's code running under the new one's name; a new version declares its schema and migrates its own state.
- **A general Mod bus with a loader and a `mod_state` store in Phase 1A.** Everything injectable. Rejected (kernel boundary record): Stage 1 needs one deterministic RetrievalMod; a loader and a state store thicken the layer under test.
- **A `SHADOW` manifest mode.** The earlier design's A/B run. Rejected: the revised draft replaces it with the Arm 3 ablation; a parallel-shadow run that does not affect output is a harness configuration of Arm 3 at most, never a kernel Mod mode.
- **Mod policy hints clamped to a host ceiling.** The earlier design's third product. Rejected: the revised draft lists only slot writes and `M2` order as Mod products; a Mod that proposes a policy is outside the soft-modulation boundary.
- **Ablate once, globally.** One result per Mod. Rejected: Track M's result is per surface; a Mod that lifts one surface may drift another, and the state is kept per surface.
- **Unablated Mods allowed in a non-default pack.** A sandbox for experiments. Rejected: a pack is default or it is not; an unablated Mod in any pack is unaudited drift, and the direction's rule is Arm 3 before any default pack.
- **Mod state in a kernel-readable table so the ranker can use it.** Smarter ranking. Rejected: that is a kernel learning rule reading Mod state — the leak the kernel boundary record closes; the kernel stores `mod_state` opaquely.
- **Register the router as a Mod in the per-Mind manifest, or run it as a model-backed `RetrievalMod` on the seam.** One lifecycle for everything. Rejected: the seam is pure and calls no model; the router is injected per call like `Reasoner`, holds no `mod_state`, and only its ablation state is this record's (`2026-12-02-active-recall-router-capability.md`).
- **Leave Mod output unmarked in the frame for compactness.** Smaller frame. Rejected: an unmarked Mod line is indistinguishable from a kernel line, and a reviewer could not attribute a drift to its source.
- **Wait for background recompute after a retraction.** Simpler invalidation. Rejected: a derived item whose source is withdrawn must be shielded on the next read, not after a job; the synchronous marker is the rule.
- **Keep the invalidation marker inside `mod_state`.** One namespace. Rejected: the kernel would have to read opaque Mod bytes to know which items to shield, which isolation rule 4 forbids; the dependency belongs to the kernel because the retraction is the kernel's event.

## Acceptance criteria

- Core Knowledge, Memory and Cognition stores are byte-identical before load, after load, after unload and after replace — one comparison per transition.
- A Mod whose identity digest changed is *not yet ablated*; a replacement with a different `state_schema_version` starts with empty state and the prior state is retained under its version.
- An ablated-rejected Mod is absent from that surface's default pack, and the state is a dated corpus action with an owner.
- A retracted source shields its derived items on the next read, before any recompute; a derived item with another live source is kept with an updated basis; a crash after a document head moves and before the mask is updated still shields the item on the next read, because the recorded anchor no longer matches; no core read path consults `mod_state` (grep-able) (Phase 1B).
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner, each at its gate position.

## Risks

- **Opaque `mod_state` means the kernel cannot inspect a Mod's state for safety.** Kept: a Mod's safety is proven by ablation, not inspection; inspection would make the kernel read intent.
- **Retained state on unload accumulates.** Mitigation: purge is explicit and named in the receipt; a bounded-retention rule is post-gate work with the loader.
- **The per-surface ablation state multiplies with surfaces.** Kept: that is the Track M rule; three surfaces is the current bound and Branch A removes two.
- **The Phase 1A seam is pure and needs no state, so this record's lifecycle rules are untested before the gate.** Stated: they are decisions, not claims; the loader's plan cites this record and its acceptance becomes testable then.
- **An ablation result ages as the Mod or the assets change.** Mitigation: the ablation names the Mod's identity digest; a changed Mod is *not yet ablated* again.
