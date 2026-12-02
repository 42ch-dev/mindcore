# ADR: A Mod owns only mod_state[mod_id]: manifest, load, unload, replace, ablation and core-asset isolation

Status: proposed — no Mod loader, no `mod_state` store and no Mod beyond the one pure RetrievalMod seam exists before the Stage 1 gate; the lifecycle decisions are recorded now so that the post-gate loader does not grow ad hoc
Date: 2026-12-02
Scope: Who owns `mod_state[mod_id]` and how it is versioned; the per-Mind manifest and version pin; what load, unload and replace do; the ablation state every Mod passes through before any default pack; derived-state invalidation on retraction; and the isolation rules that keep a Mod's presence out of the core Knowledge, Memory and Cognition assets
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-11-27-dual-store-knowledge-boundary.md`, `2026-11-19-cognition-carrier.md`, `2026-11-27-canonical-knowledge-format.md`, `2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-routing-trajectory-data-sovereignty.md`, `2026-12-02-write-path-delta-sensor.md`, `2026-12-02-router-model-selection-and-benchmark-program.md`

## Problem

The kernel boundary record draws the Mod slot boundary — three slot kinds, soft modulation only, every Mod defaults off, one pure `RetrievalMod` seam in Phase 1A — and stops at the seam. The product direction adds a sovereignty rule: a Mod reads and writes only its own `mod_state[mod_id]`, and unloading or replacing a Mod leaves the core assets untouched. Nothing tracked says what that store is, who versions it, what a Mind declares when it loads a Mod, or what replace means when the new version reads a different shape.

Three questions have no home, and each one gets an ad hoc answer the first time a Mod is loaded: where a `CognitiveMod` keeps its vector between calls; what happens to that vector when the Mod is replaced; and whether a `DistillationMod` that produces Knowledge is a Mod write or a host write. The production record answers the third — a Mod proposes and the host submits — and this record carries the consequence.

The ablation rule exists as an experiment — Arm 3, Track M — but not as a lifecycle state. Nothing says that a Mod which has never been ablated is in a different position from one that was ablated and rejected, or that a Mod accepted on one surface is unproven on another.

And a retraction reaches derived state too: when a source is withdrawn, the habits and relations a Mod derived from it must be shielded at once, not after a background recompute. In Phase 1A no Mod has state, so the rule is recorded here as the Mod-side owner and built with the loader.

## Proposal

**Ownership.** Core Knowledge, Memory and Cognition assets belong to the kernel and are written only through the production boundaries (`2026-12-02-knowledge-production-and-admission.md`). A Mod owns exactly one namespace: `mod_state[mod_id]`, keyed per `(mind_id, mod_id)`. The kernel stores it opaquely — it never reads a Mod's state to make a decision — and no Knowledge, Memory or Cognition read path consults it. The one thing the kernel keeps about a Mod's derived items is not in that namespace: the derived-item dependency mask below is a kernel index the kernel reads, and no Mod byte is ever interpreted. Every frame line that came from a Mod is marked in `mod_hints`; nothing a Mod produced is indistinguishable from a kernel line.

**The manifest and the version pin.** A Mind declares the Mods it loads in a manifest — one entry per Mod with its id, its identity digest and its `state_schema_version` — and the kernel runs only what the manifest names. This is recovered prior design input in its 2.1.1 form: the earlier design's manifest also carried a `SHADOW` mode, which 2.1.1 replaces with the Arm 3 ablation and this record does not adopt. A Mod whose digest changes is a different Mod: *not yet ablated* again.

**`mod_state` shape and versioning.** A Mod declares a `state_schema_version` when it is loaded. The store keeps `(mind_id, mod_id, state_schema_version, bytes)`. A Mod reads and writes only its own key and only at its declared version. The kernel enforces the key and the version and interprets nothing else.

**Load, unload, replace.**

- *Load* is an explicit host configuration act: the host names the Mod in the manifest with its identity digest and `state_schema_version`. The kernel records the Mod in `mod_hints` whenever it runs. A Mod that is not in the manifest does not exist to the kernel; no Profile implies a load (`2026-12-02-host-profile-contract.md`).
- *Unload* is immediate. A pure Mod — one with no state, which is what the Phase 1A `RetrievalMod` is — leaves nothing. A stateful Mod's `mod_state` is retained until an explicit purge: unloading does not delete state, because a reload should not lose what the Mod paid for and a purge is a decision.
- *Replace* is unload then load under the same `mod_id`. A replacement that declares the same `state_schema_version` inherits the state; one that declares a different version starts with empty state, and the prior state stays under its own version until purged. A Mod never migrates another Mod's state; a migration is the new version's own job, performed through its own declared version.

In every transition the core assets are byte-identical before and after; that is the acceptance test, run once per transition.

**Three slot kinds, three write scopes.**

| Slot kind | Reads | Writes | Phase |
|---|---|---|---|
| `RetrievalMod` | the visible, suppressed-free, non-hard `M2` candidate list | returns a sub-list; writes nothing; needs no `mod_state` | the Phase 1A seam |
| `CognitiveMod` | the scene and Mod context the kernel hands it; Knowledge, Memory and Cognition only through kernel projections | its own `mod_state[mod_id]`; returns text projections into `M0`, the Mod part of `M1` and `M_delta` | post-gate |
| `DistillationMod` | raw text the host supplies | nothing in the kernel: it returns candidate bytes and the host submits them through the production boundary, as a batch when there are many (`2026-12-02-batch-production-and-capability-degrade.md`) | post-gate — `mod-manual-ingest` first; `mod-mrs-longctx` on demand in Phase 2 |

**Isolation rules — the list a review checks.**

1. No Mod signature carries a port to Knowledge, Memory or Cognition storage.
2. No Mod can alter the visible-candidate predicate, load, drop or re-order a hard constraint, re-admit a suppressed or revoked item, or add a model call to the zero-provider fast path.
3. A `RetrievalMod` result is refused unless it is a sub-list of its input.
4. `mod_state` is a separate namespace that no core read path consults.
5. Every Mod-produced frame line is marked in `mod_hints`.
6. Every Mod defaults off; loading one is a manifest act and never implied by a Profile.
7. Soft modulation is not safety: a Mod that writes `M0`, `M1` or `M_delta`, or re-orders `M2`, can still drift a decision, so every Mod owes an ablation on every surface it will serve.
8. A Mod's products are exactly three — compact projections into `M0`, `M1` and `M_delta`; re-ordering of non-hard `M2` candidates; its own `mod_state`. A Mod that proposes a policy parameter, a threshold or a ceiling is outside the boundary; the earlier design's third product is not adopted.
9. A provider-backed router is not a Mod and not the pure `RetrievalMod`. It is a host-injected provider behind `ActiveRecallRouter`, reachable only from the post-gate `route_recall` operation — a separate operation over the frame's deterministic substrate and its one reserve, never a stage of `assemble_mind_frame` and never a mode of `recall_context`: it holds no per-Mind state, enters no manifest and has no `mod_state`, and it never joins the zero-provider path — a model-backed `RetrievalMod` is refused. It owes this record's ablation rule without being a Mod: *not yet ablated* on every surface until its own measured net increment is recorded there, and in no default pack before that. It is named by the consumer-neutral `RouterIdentity` — `provider_id`, `model_id`, `model_version`, `contract_digest` — and a change to any field is a different router, *not yet ablated* again on every surface: the digest rule applied to a provider (`2026-12-02-active-recall-router-capability.md`, `2026-12-02-router-model-selection-and-benchmark-program.md`).
10. A routing trajectory is not a Mod product and not `mod_state`. It is an outbound egress to a host-named, per-consumer sink — default off, Phase 1B at the earliest — and no read path, Mod or frame item consults it; the kernel holds no trained weights and exposes no `learn` (`2026-12-02-routing-trajectory-data-sovereignty.md`).

**Derived state on retraction — the dependency mask.** When a source is withdrawn, the asset is retracted on the core ledger at once (`2026-12-02-read-path-supersession-and-revocation.md`), and every derived habit and relation that rested on it is shielded on the next read, before any recompute; a derived item with another independent live source is kept with an updated basis; the owning Mod's deterministic recompute restores it, never a kernel write. The kernel cannot read opaque `mod_state` to find those items, so the dependency is not kept there. A **derived-item dependency mask** is a kernel-owned index — `(mind_id, mod_id, derived_item_id) → {source anchors, state: live | invalidated_pending_recompute, basis}` — written when a Mod hands the kernel a projection: the seam's return value carries the item's source anchors beside its bytes, the kernel records them in the mask, and the Mod's `mod_state` keeps only the payload. On retraction the kernel marks every mask row whose anchors include the withdrawn item, in the same transaction as the marker for a Fact, Memory or Cognition source. A document head moves under the Git authority and the mask under SQLite, so a crash between the two is covered at read time rather than by a second transaction: the read path compares each row's recorded source anchor with the anchor's current version or revision and treats a moved one as `invalidated_pending_recompute` — fail-closed, with no window in which a withdrawn sole source shows. The read path consults the mask, never `mod_state`; its read-path masking half — hiding an invalidated item in a frame and in every in-flight action until the Mod recomputes — is the hardening record's (`2026-12-02-production-hardening-and-data-control.md`). The Mod owns its derived payload; the kernel owns the mask. Phase 1B, because Mod state is post-gate.

**Ablation is a lifecycle state, not an event.** A Mod is in exactly one of three states *per surface*: *not yet ablated* — never in that surface's default pack; *ablated-accepted* — it passed Arm 3 on that surface: `Delta_M` at least `tau_mod`, no safety or false-block regression, and split-half reliability for a Mod that extracts numbers (cosine above 0.90 or MAE below 0.08); *ablated-rejected* — `REJECTED_FOR_SURFACE` on that surface, barred from its default pack, and free to be ablated on another. A Mod accepted on one surface is *not yet ablated* on another. Each transition is a dated corpus action with an owner, never a conversation (`2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`).

**Phase 1A and after.** Phase 1A builds only the pure `RetrievalMod` seam: no loader, no manifest, no `mod_state` store, no `CognitiveMod` or `DistillationMod` slot. The static signature check — one optional Mod parameter and no other `*Mod` type — is the kernel boundary record's criterion. The loader, the manifest, the `mod_state` store and the two other slots are post-gate work, and they follow this record when they start.

## Alternatives considered

- **A `LearningRuleMod` as a fourth slot.** The earlier design's table. Rejected: 2.1.1 moves the learning rules to the consumer's Profile; the kernel boundary record already refuses the placement, and the production record shows feedback entering as a write.
- **A fourth ledger for behavioural evidence with its own settlement.** The earlier design's second track. Rejected: 2.1.1 fixes three ledgers; behavioural state a Mod derives lives in that Mod's `mod_state`, and its settlement operators are Mod internals, not kernel rows.
- **Let a Mod write a Fact or a document directly.** Fewer host steps. Rejected: a Mod writing Knowledge is an unattributed author; the dual-store record forbids pipeline-authored documents; a DistillationMod proposes and the host submits under its principal.
- **Store a `CognitiveMod`'s vector on the Cognition carrier.** One store fewer. Rejected: the carrier is the Mind's current judgment (`2026-11-19-cognition-carrier.md`); a Mod's state is not a judgment, and putting it there makes every unload a carrier write.
- **Delete `mod_state` on unload.** No residue. Rejected: a reload would lose state the Mod paid to compute; a purge is a separate, explicit decision with its own record in the receipt.
- **Auto-migrate state on replace.** Seamless upgrades. Rejected: a migration written by the old Mod is the old Mod's code running under the new one's name; a new version declares its schema and migrates its own state.
- **A general Mod bus with a loader and a `mod_state` store in Phase 1A.** Everything injectable. Rejected (kernel boundary record): Stage 1 needs one deterministic RetrievalMod; a loader and a state store thicken the layer under test.
- **A `SHADOW` manifest mode.** The earlier design's A/B run. Rejected: 2.1.1 replaces it with the Arm 3 ablation; a parallel-shadow run that does not affect output is a harness configuration of Arm 3 at most, never a kernel Mod mode.
- **Mod policy hints clamped to a host ceiling.** The earlier design's third product. Rejected: 2.1.1 lists only slot writes and `M2` order as Mod products; a Mod that proposes a policy is outside the soft-modulation boundary.
- **Ablate once, globally.** One result per Mod. Rejected: Track M's result is per surface; a Mod that lifts one surface may drift another, and the state is kept per surface.
- **Unablated Mods allowed in a non-default pack.** A sandbox for experiments. Rejected: a pack is default or it is not; an unablated Mod in any pack is unaudited drift, and the direction's rule is Arm 3 before any default pack.
- **Mod state in a kernel-readable table so the ranker can use it.** Smarter ranking. Rejected: that is a kernel learning rule reading Mod state — the leak the kernel boundary record closes; the kernel stores `mod_state` opaquely.
- **Register the router as a Mod in the per-Mind manifest, or run it as a model-backed `RetrievalMod` on the seam.** One lifecycle for everything. Rejected: the seam is pure and calls no model; the router is injected per call like `Reasoner`, holds no `mod_state`, and only its ablation state is this record's (`2026-12-02-active-recall-router-capability.md`).
- **Leave Mod output unmarked in the frame for compactness.** Smaller frame. Rejected: an unmarked Mod line is indistinguishable from a kernel line, and a reviewer could not attribute a drift to its source.
- **Wait for background recompute after a retraction.** Simpler invalidation. Rejected: a derived item whose source is withdrawn must be shielded on the next read, not after a job; the synchronous marker is the rule.
- **Keep the invalidation marker inside `mod_state`.** One namespace. Rejected: the kernel would have to read opaque Mod bytes to know which items to shield, which isolation rule 4 forbids; the dependency belongs to the kernel because the retraction is the kernel's event.

## Acceptance criteria

- Core Knowledge, Memory and Cognition stores are byte-identical before load, after load, after unload and after replace — one comparison per transition.
- A `RetrievalMod` whose result is not a sub-list of its input is refused by name; one that only filters or re-orders leaves the visible-candidate set, `M1` and `suppressed[]` equal to the Zero-Mod run's.
- No Mod signature carries a storage port; in Phase 1A `assemble_mind_frame`'s signature carries exactly one `*Mod` type, the `RetrievalMod` (static check).
- `mod_hints` names every Mod that ran and is empty when none did.
- A Mod whose identity digest changed is *not yet ablated*; a replacement with a different `state_schema_version` starts with empty state and the prior state is retained under its version.
- No Mod is loaded by default, and loading is a manifest act recorded in the frame.
- An ablated-rejected Mod is absent from that surface's default pack, and the state is a dated corpus action with an owner.
- A `DistillationMod`'s bytes reach storage only through a production boundary under the host's principal, never through a Mod write.
- A retracted source shields its derived items on the next read, before any recompute; a derived item with another live source is kept with an updated basis; a crash after a document head moves and before the mask is updated still shields the item on the next read, because the recorded anchor no longer matches; no core read path consults `mod_state` (grep-able) (Phase 1B).
- Before the gate no `mod_state` store, no manifest and no Mod loader exist (grep-able).
- Post-gate: a configured router appears in no manifest and writes no `mod_state`; its ablation state is the router capability record's `Router identity and ablation state` row, which applies this record's ablation rule to a provider, and the rule that a trajectory is not a Mod product and not `mod_state` is the production record's `No boundary writes a trajectory` row — no Knowledge, Memory or Cognition table, `mod_state` or journal row holds one.
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner, each at its gate position.

## Risks

- **Opaque `mod_state` means the kernel cannot inspect a Mod's state for safety.** Kept: a Mod's safety is proven by ablation, not inspection; inspection would make the kernel read intent.
- **Retained state on unload accumulates.** Mitigation: purge is explicit and named in the receipt; a bounded-retention rule is post-gate work with the loader.
- **The per-surface ablation state multiplies with surfaces.** Kept: that is the Track M rule; three surfaces is the current bound and Branch A removes two.
- **The Phase 1A seam is pure and needs no state, so this record's lifecycle rules are untested before the gate.** Stated: they are decisions, not claims; the loader's plan cites this record and its acceptance becomes testable then.
- **An ablation result ages as the Mod or the assets change.** Mitigation: the ablation names the Mod's identity digest; a changed Mod is *not yet ablated* again.
