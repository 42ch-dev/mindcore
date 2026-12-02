# ADR: The MindFrame consumer contract: slot admission, ordering, budgets, watermark use, capability degrade, degrade flags and three-form parity

Status: proposed — the frame does not exist before the Phase 1A kernel, its consumer contract is untested, and the parity owed across the three delivery forms cannot be shown while only the in-process form reaches the frame before the gate
Date: 2026-12-02
Scope: What a caller of `assemble_mind_frame` may rely on — the read order, what each slot guarantees, ordering, budgets, how the watermark is used and refused, the refusals, the capability degrade contract and the degrade flags, the output shape — and the parity rule across the facade, the native binding and the SPOKE tool; assembly mechanics stay in the assembly record; every word is the consumer-neutral vocabulary
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-12-02-soft-procedure-slot.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-quarantined-restore-and-external-forgetting.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-11-27-spoke-knowledge-protocol-gaps.md`, `2026-11-27-per-document-versioning.md`, `2026-11-25-three-delivery-forms.md`, `2026-11-27-hybrid-knowledge-index-strategy.md`, `2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-linked-evidence-hydration.md`, `2026-12-02-dual-speed-recall-orchestration.md`, `2026-12-02-action-oriented-evidence-rendering.md`

## Problem

The assembly record fixes how the frame is built. A consumer needs a different thing: what it may rely on, what it must check before it reads a slot, how long a frame stays valid, and what every error looks like from every delivery form. Without that, the first consumer encodes assumptions the assembly never promised, and the second consumer on another form encodes different ones.

Three delivery forms reach one kernel, so one authorization rule holds for each (`2026-11-25-three-delivery-forms.md`). Today one tool, `tools.mindcore.recall_context`, is the only SPOKE surface for a context pack (`.agents/specs/architecture/serving-seam.md`); the facade `Mind` exposes `recall`, not a frame (`crates/mindcore-runtime/src/mind.rs`). The frame before the gate is in-process only. Parity between forms is a debt the moment a second form ships, and nothing names it as one.

A frame is valid for one watermark. A consumer that caches it past a revocation serves a withdrawn item. The assembly record defines zero-lag revocation from the kernel's side; the consumer's side — when to re-present a watermark, when to re-assemble, when a held frame has expired — is unwritten.

And degrade is pervasive by design: a halt, a pending conflict, `unanchored[]`, `suppressed[]`, `truncated[]`, a lexical-only channel when `query_vec` is `None`. A consumer that reads `M2` without reading flags gets a confident answer from a frame that was never usable.

## Proposal

**Vocabulary.** This record uses the consumer-neutral vocabulary of `2026-12-02-generic-core-and-consumer-boundary.md`: a frame, a halt, a correlation id, a capability. No consumer's verb appears in it; what a consumer calls a halt's disposition is the Profile record's (`2026-12-02-host-profile-contract.md`).

**The read order.** A consumer reads a frame in this order and skips no step: (1) a refusal — there is no frame; (2) `overflow_halt` — the frame is not a decision input, and the consumer disposes (`2026-12-02-host-profile-contract.md`); (3) `conflict_pending` — the named ids are absent on purpose and neither side of a conflict is reliable; (4) `truncated[]`, `unanchored[]`, `suppressed[]` — what is missing and why; (5) the slots. A consumer that reads `M2` before (2) and (3) is using the frame outside its contract; the kernel makes that mistake harmless on a halt by leaving `M2` empty, and no convention makes it harmless on a pending conflict.

**A routed pack's read order (post-gate).** `route_recall` answers a `RoutedPack`, never a frame stage; it reuses the frame's deterministic substrate and its hard part is the frame's `M1`, byte-identical to the un-routed frame's (`2026-12-02-active-recall-router-capability.md`). A consumer reads it in the same order as a frame and then the route: (1) a refusal — there is no pack; post-gate that includes `RouterUnavailable` when no router is configured, as `deliberate` answers `ReasonerUnavailable`; (2) `overflow_halt` — the hard rules did not fit, so nothing was ranked, no route was attempted and no router was called; the consumer disposes as it does for a frame (`2026-12-02-host-profile-contract.md`); (3) `conflict_pending` — the named ids are absent on purpose; (4) `truncated[]`, `unanchored[]`, `suppressed[]` — what is missing and why; (5) `route_degrade` — on a pack that got past the flags, exactly one of `provider_failed`, `deadline_exceeded`, `invalid_output`, `decision_refused`, `envelope_over_budget` or — from Phase 1B, when the route was discarded at release under an older `egress_rev` — `egress_revoked`; the pack is then the un-routed authorized pack with no router output on it, and the deep read the host asked for did not happen; (6) `epistemic` — `abstain` leaves `intent` and `directives` empty, and a `tentative` intent is model text to check against the evidence, never a fact; (7) the slots; (8) the route's `directives` and `intent` last, as hints that never override a rule (`2026-12-02-action-oriented-evidence-rendering.md`). Linked evidence follows the item that cites it (`2026-12-02-linked-evidence-hydration.md`).

**Slot admission — what each slot guarantees.**

| Slot | Guaranteed | Not guaranteed |
|---|---|---|
| `M0` | the Mind's registry identity | anything derived from it |
| `M1` | every applicable live hard rule, whole — or the frame halted; after the gate, soft procedures follow under their own budget (`2026-12-02-soft-procedure-slot.md`) | that the rules fit; the halt is the guarantee |
| `M2` | every item is live, anchored, unsuppressed and outside every undecidable conflict, in the declared order | completeness — `truncated[]` names what did not fit — or recall quality |
| `M_delta` | the `N` newest memory records at `now`, each with its revision — live at `now`, and from Phase 1B inside its term where one is recorded — then `scene_ctx` verbatim | that `N` is tunable per call; it is frozen in the Stage 1 pre-registration; that a consumer evaluates a term itself |
| `mod_hints` | which Mod ran, if any | that a Mod ran at all; empty in Zero-Mod |

**Ordering is contract; scores are not.** Slots are emitted `M0`, `M1`, `M2`, `M_delta` — the stable parts before the volatile tail, which a consumer may exploit for prefix caching as a hint and nothing more; no hit rate is a gate. `M1` in document position, then Fact entry id. `M2` in rank order with stable-id ties. `M_delta` newest first. The frame carries order and never a score: a consumer must not read rank as confidence, and a consumer that thresholds invents a second selection rule outside the kernel's invariants.

**Budgets.** `B_total` is the caller's. `B_min_reserve` is the kernel constant of Phase 1A, frozen in the pre-registration; no caller sets it (`2026-12-02-hard-constraint-reserve-and-rule-overflow.md`). `token_meter` reports tokens per slot, `B_total`, `B_min_reserve` and `B_m2_remain`, and nothing else is metered.

**Watermark use.** The watermark is the consumer's only handle on validity, and its structure is the assembly record's (`memory_snapshot`, `knowledge_rev`, the per-document cursor triples, `now`); the operation's optional `watermark` input is the carrier for re-presenting it (assembly record), and a **replay request** is that watermark together with the explicit `now` the frame was assembled under and the same inputs. Every carrier that ships the operation carries the complete replay request — `watermark`, `now`, and the budget and host-state inputs when present — so no form can express a fresh call it cannot replay.

- *Re-present.* A consumer that needs the same frame again presents the same watermark and the same inputs. The kernel answers from the pinned versions or refuses with the existing revision-conflict code; it never re-reads a moved snapshot silently. In the generic vocabulary this is the state-update primitive: a consumer that pins presents the same watermark, and one that streams presents a new `now` (`2026-12-02-generic-core-and-consumer-boundary.md`).
- *Do not hold past a revocation.* The kernel's release transaction is the last check it makes. The zero-lag bound is one in-flight frame; a frame held by a consumer after release is the consumer's responsibility, and a consumer that holds frames longer than one call re-assembles. Phase 1A's frame carries no expiry; the earliest-expiry figure the earlier design puts on a frame is a Phase 1B member of the composite cache (`2026-12-02-production-hardening-and-data-control.md`). From Phase 1B a record's own term is a storage-owned validity record the candidate predicate reads, so a consumer never evaluates a term (same record).
- *Opaque.* A consumer stores and re-presents `projection[]` and `memory_snapshot`; it does not interpret them. The cursor triple is the S5 cursor (`2026-11-27-derived-knowledge-indexes.md`) and its shape follows that record, not this one.
- *Not a snapshot.* The watermark is a version vector. A related-document operation is a sequenced publication, and a reader may see one document at its new version and another at its old (`2026-11-27-per-document-versioning.md`). A consumer that needs all-or-none reads one document.
- *No cache.* Phase 1A has no frame cache; the composite watermark cache is Phase 1B with its own record. A cache is where a revoked item survives, so its absence before the gate is a property, not a gap.

**Refusals — no frame.** `PermissionDenied`, because admission refused before any storage read; `HOST_EXT_DECISION_BEARING`; the existing revision-conflict code at release, because the snapshot moved; a named refusal for a `RetrievalMod` result that is not a sub-list of its input; `CapabilityUnavailable` where the read binding refuses. Phase 1B adds one: a quarantined restore refuses every assembly by name (`2026-12-02-quarantined-restore-and-external-forgetting.md`). A refusal never carries a partial frame and no slot is readable after one.

**The capability degrade contract.** A capability absent from `MindCapabilities` (`crates/mindcore-spi/src/lib.rs`: `embedder`, `reasoner`, `policy_hook`) or from the call degrades explicitly, never silently, and the frame says which degrade served:

| Absent | Degrade | How the consumer sees it |
|---|---|---|
| `Embedder`, or `query_vec` `None` | lexical channel only | the channel readiness flag |
| `Reasoner` | `recall_context` skips its rerank leg; the frame never called one | no change on the frame — it was never needed |
| `Batch` | sequential single writes with the same admission, anchors and receipts — post-gate, and only for a request whose semantics a sequence honours; a strict request is refused, never downgraded | the batch receipt's `mode: sequential` (`2026-12-02-batch-production-and-capability-degrade.md`) |
| `Peer` version | a peer without the frame feature negotiates nothing; the carrier refuses by capability, never by a silently changed answer | `CapabilityPortMissing` with the wire code — post-gate, with the carrier (`2026-11-27-spoke-knowledge-protocol-gaps.md`) |
| `ActiveRecallRouter` (post-gate) | `route_recall` refuses with `RouterUnavailable` — the deep path a host calls on purpose is never silently the fast path; a router that is present but fails, overruns its deadline or returns a refused decision drops the whole route, and so does an envelope that cannot be brought under `max_input_tokens` | `RouterUnavailable` with no pack; or the un-routed authorized pack with `route_degrade` naming exactly one cause (`2026-12-02-active-recall-router-capability.md`) |

A graph-retrieval fallback for a missing `Embedder` is not a channel: the retrieval channel is lexical and vector only (`2026-11-27-hybrid-knowledge-index-strategy.md`).

**Degrade — a frame with flags.** A halt with its unfit ids and budget gap; `conflict_pending` with `conflict_ids[]`; `unanchored[]`; `suppressed[]`; `truncated[]` — the omitted items, and after the gate an oversized procedure's descriptor carrying the complete handle to hydrate it by; and a lexical-only `M2` stated by the readiness flag. Every degrade is a flag; there is no silent degrade. A consumer that ignores flags gets no error and no warning — the contract is that it must not ignore them, and the read order is where that is enforced.

**Output.** `MindFrame` is one serialisable structure — the four slots, `mod_hints`, `completeness_flags`, `watermark`, `host_ext_keys` — byte-identical for equal inputs across two processes (the assembly record's U5). Rendering a frame into prompt text is the consumer's; the kernel never renders text for a model, so the determinism guarantee covers the structure and nothing a consumer does with it.

**Rendering stays consumer-side.** After the gate a pure, optional reference renderer may ship — a pure function over `(frame, route) → text`, no I/O, no model, deterministic, carrying no consumer's vocabulary, and shipped outside the kernel crates' contract surface. It is a shared convention, not a contract; the contract is the structure. The kernel never renders: no kernel crate's signature returns prompt text (`2026-12-02-action-oriented-evidence-rendering.md`).

**Three-form parity.** The same request yields the same frame and the same refusal codes on every form that carries it. Before the gate: in-process only — a `MindWorkflows` operation and a facade method on `Mind` (assembly record). After the gate: the native binding function and the SPOKE carrier (`tools.<ns>.assemble_mind_frame`, `2026-11-27-spoke-knowledge-protocol-gaps.md`). Parity is owed the moment the second form ships: a parity test runs one request through every shipped form and asserts byte-identical frames and refusal codes, for a fresh request and for a complete replay request — the watermark and the explicit `now` — alike, and the binding's shipping gate covers the same replay and refusal request. Until then parity is a debt with a named owner — S9 and S10 — and not a claim.

**`recall_context` coexistence.** Unchanged. A consumer wanting the served tool's `{records, knowledge, tokens_used}` keeps it; one wanting the frame calls `assemble_mind_frame`. Whether the two converge is a post-gate decision the assembly record names as owed.

## Alternatives considered

- **Fold the consumer contract into the assembly record.** One record. Rejected: it would own both how the frame is built and what a caller may rely on; the second consumer on a second form needs the latter without the mechanics, and the mechanics are already long.
- **Let the consumer read slots and trust them.** Simpler consumer. Rejected: a halted frame or a pending conflict makes `M2` unusable by construction; the read order is the contract, and an empty `M2` on a halt is the only part the kernel can enforce for the consumer.
- **Return scores in `M2` so a consumer can threshold.** More control. Rejected: rank is not confidence; a consumer-side threshold is a second selection rule the invariants never checked.
- **A frame cache keyed by `mind_id` and query.** Faster repeats. Rejected before the gate: a cache is where a revoked item survives, and the zero-lag definition would be violated at the cache; the composite cache is a Phase 1B decision with its own record.
- **Treat the watermark as a snapshot token.** Simpler mental model. Rejected: it is a version vector; a consumer that assumes isolation observes a mix across documents and blames the kernel.
- **Serve the frame through `tools.mindcore.recall_context` so parity is free.** One tool. Rejected: a served tool with a reasoner-stage contract cannot become a zero-model frame without a SPOKE-visible change (the assembly record's first alternative).
- **Ship the binding and the SPOKE carrier in Phase 1A to prove parity now.** Parity from day one. Rejected: Stage 1 runs in-process; the carriers add surfaces the experiment does not use and invite `host_ext` leakage (assembly record).
- **Fail with an error on `conflict_pending` instead of a flagged frame.** Louder. Rejected: the consumer needs `M1` and the named ids to dispose; an error discards both.
- **Make `B_min_reserve` a consumer parameter.** Tunable per consumer. Rejected (hard-constraint record): the arms pack under one reserve; host tuning is a Phase 1B host mechanism.
- **Render the frame into prompt text in the kernel.** One less consumer duty. Rejected: rendering is a consumer decision about format and model, and the determinism guarantee would then have to cover rendering, which no requirement asks.
- **A kernel renderer as a contract, or a dropped route that falls back to the deterministic pack silently.** One renderer for all; invisible to the caller. Rejected: rendering is the consumer's and the reference renderer is an optional pure convention (`2026-12-02-action-oriented-evidence-rendering.md`); a dropped route is the deterministic authorized pack plus a named flag, never the flag omitted (`2026-12-02-active-recall-router-capability.md`).
- **A graph-retrieval fallback when the `Embedder` is absent.** The earlier design's degrade. Rejected: the retrieval channel is lexical and vector only; a third channel is a new decision, not a degrade.
- **A KV-cache hit-rate gate on `M0`.** The earlier design's U5 figure. Rejected: 2.1.1's U5 is reproducibility and latency; the stable-first order is kept as a hint and a hit rate is not a gate.
- **A silent capability degrade.** Transparent. Rejected: the direction's rule is an explicit degrade; a consumer that cannot tell lexical from vector ranking cannot tell what it is relying on.

## Acceptance criteria

- A frame with `overflow_halt` carries no `M2`; a consumer following the read order finds the halt before any slot.
- A `conflict_pending` frame names its ids in `conflict_ids[]` and packs neither side; one fixture each populates `truncated[]`, `unanchored[]` and `suppressed[]`.
- Re-presenting a watermark through the `watermark` input answers the same frame; a moved snapshot, knowledge revision or cursor answers the revision-conflict code and no frame.
- A memory record past its term is absent from the frame by the predicate; no consumer-side term check exists (Phase 1B).
- Every refusal (`PermissionDenied`, `HOST_EXT_DECISION_BEARING`, a sub-list violation) returns no partial frame on any form that carries the operation.
- With no `Embedder` or `query_vec` `None`, the readiness flag says lexical only; with a vector it does not; `recall_context` without a `Reasoner` skips its rerank leg and the frame is unchanged either way.
- The facade and `MindWorkflows` return byte-identical frames for the same request; the parity test for the binding and the SPOKE carrier is an acceptance criterion of the stage that ships them and covers the complete replay request, watermark and explicit `now`.
- `token_meter` reports every slot and both budgets; no score appears anywhere in the frame.
- The frame carries no rendered prompt text, and no consumer's identifier appears in its allowlist beyond `correlation_id` and `timestamp`.
- `recall_context` answers with byte-identical wire shape.
- No frame cache exists in Phase 1A (grep-able).
- Post-gate: a `RoutedPack` is read in the order above; its explicit degrade and hard-part parity are the router capability record's rows, the trimming rule behind `envelope_over_budget` is the envelope record's row, and the kernel's never-rendering rule is the rendering record's row.
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner.

## Risks

- **Consumers will read `M2` first.** Mitigation: `M2` is empty on a halt by construction; the read order is in the contract, and the first consumer's harness is written against it.
- **Pre-gate parity is one form.** Stated: the parity debt is named with its owner stage and becomes a test the moment a second form ships.
- **A consumer holds a frame past release.** Mitigation: the contract names the bound and the duty — re-assemble; the zero-lag definition is the assembly record's.
- **The watermark shape may change with S6.** Mitigation: consumers treat it as opaque; the assembly record owns its shape and the cursor record its fields.
- **No frame cache means every call re-ranks.** Kept: Phase 1A measures that cost in U5; the composite cache is a Phase 1B decision with its own record, not a shortcut taken here.
- **A degrade stated only in a flag can be missed.** Mitigation: the readiness flag and the receipt's `mode` are named members, and the read order puts flags before slots.
