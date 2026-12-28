# ADR: The MindFrame consumer contract: slot admission, ordering, budgets, watermark use, capability degrade, degrade flags and three-form parity
Status: implemented — the delivered subset is the standing decision; unfinished acceptance remains in the same-name proposed record
Date: 2026-12-02
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-12-02-soft-procedure-slot.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-quarantined-restore-and-external-forgetting.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-consumption-acceptance-and-evaluation.md` (rejected), `2026-12-02-gated-knowledge-lifecycle-after-s5.md` (rejected), `2026-11-27-spoke-knowledge-protocol-gaps.md`, `2026-11-27-per-document-versioning.md`, `2026-11-25-three-delivery-forms.md`, `2026-11-27-hybrid-knowledge-index-strategy.md`, `2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-dual-speed-recall-orchestration.md`, `2026-12-02-action-oriented-evidence-rendering.md`

## Problem

The assembly record fixes how the frame is built. A consumer needs a different thing: what it may rely on, what it must check before it reads a slot, how long a frame stays valid, and what every error looks like from every delivery form. Without that, the first consumer encodes assumptions the assembly never promised, and the second consumer on another form encodes different ones.

Three delivery forms reach one kernel, so one authorization rule holds for each (`2026-11-25-three-delivery-forms.md`). MindFrame assembly now ships across multiple surfaces (`assemble_mind_frame` in `mindcore-runtime`, `assembleMindFrame` in `mindcore-nshm`, `frame` and `mind_frame` in `mindcore-cli`, and `ContextPreview` in `apps/mind-viewer`), alongside `tools.mindcore.recall_context` (`.agents/specs/architecture/serving-seam.md`). Parity between forms and flags stays explicit as remaining criteria close.

A frame is valid for one watermark. A consumer that caches it past a revocation serves a withdrawn item. The assembly record defines zero-lag revocation from the kernel's side; the consumer's side — when to re-present a watermark, when to re-assemble, when a held frame has expired — is unwritten.

And degrade is pervasive by design: a halt, a pending conflict, `unanchored[]`, `suppressed[]`, `truncated[]`, a lexical-only channel when `query_vec` is `None`. A consumer that reads `M2` without reading flags gets a confident answer from a frame that was never usable.

## Decision

Consumers read refusal, halt, conflict and completeness before slots. An overflow has no M2; conflicts name both sides and pack neither; watermark replay is stable and a moved snapshot, knowledge revision or cursor is refused without a partial frame. Facade and workflow frames agree, token_meter reports slots and budgets without scores, frames carry no rendered prompt, recall_context’s wire shape is unchanged, and routed packs retain degrade and hard-part parity.

`CompletenessFlags` carries optional `retrieval_readiness` (`RetrievalReadiness { lexical, vector, truncated }`) populated from the frame's retrieval `response.readiness`, reporting lexical-only versus hybrid channel service on assembled frames and omitted on the wire when absent (such as a halted frame with no search response), so older serialized frames stay byte-identical. `recall_context` without a `Reasoner` skips its rerank leg and leaves the frame unchanged. Only the memory-past-term validity predicate remains proposed in the same-name `proposed/` record.

### Implementation evidence

- `crates/mindcore-spi/src/frame.rs::{MindFrame,CompletenessFlags}` (`retrieval_readiness` copied from `response.readiness`)
- `crates/mindcore-spi/src/retrieval.rs::RetrievalReadiness`
- `crates/mindcore-runtime/src/frame.rs` (lexical versus hybrid `retrieval_readiness` frame tests) and `crates/mindcore-runtime/tests/scoped_parity.rs`
- `crates/mindcore-reference/src/probe.rs`
- `.agents/specs/architecture/facade.md` and `.agents/specs/architecture/mind-model.md`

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
- **A KV-cache hit-rate gate on `M0`.** The earlier design's U5 figure. Rejected: the revised draft's U5 is reproducibility and latency; the stable-first order is kept as a hint and a hit rate is not a gate.
- **A silent capability degrade.** Transparent. Rejected: the direction's rule is an explicit degrade; a consumer that cannot tell lexical from vector ranking cannot tell what it is relying on.

## Consequences

- **Consumers will read `M2` first.** Mitigation: `M2` is empty on a halt by construction; the read order is in the contract, and the first consumer's harness is written against it.
- **Pre-gate parity is one form.** Stated: the parity debt is named with its owner stage and becomes a test the moment a second form ships.
- **A consumer holds a frame past release.** Mitigation: the contract names the bound and the duty — re-assemble; the zero-lag definition is the assembly record's.
- **The watermark shape may change with S6.** Mitigation: consumers treat it as opaque; the assembly record owns its shape and the cursor record its fields.
- **No frame cache means every call re-ranks.** Kept: Phase 1A measures that cost in U5; the composite cache is a Phase 1B decision with its own record, not a shortcut taken here.
- **A degrade stated only in a flag can be missed.** Mitigation: the readiness flag and the receipt's `mode` are named members, and the read order puts flags before slots.

The same-name proposed record owns every unfinished acceptance criterion. This implemented record does not mark those criteria complete.
