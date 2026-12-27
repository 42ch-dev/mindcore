# ADR: MindFrame is assembled by a zero-provider deterministic kernel path, separate from recall_context
Status: implemented — sole standing record after proposed twin removal under 2026-12-26 scope pruning
Date: 2026-12-02
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-soft-procedure-slot.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-consumption-acceptance-and-evaluation.md` (rejected), `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md` (rejected), `2026-12-02-gated-knowledge-lifecycle-after-s5.md` (rejected), `2026-12-02-production-hardening-and-data-control.md`, `2026-11-27-hybrid-knowledge-index-strategy.md`, `2026-11-27-dual-store-knowledge-boundary.md`, `2026-11-25-three-delivery-forms.md`, `2026-11-27-per-document-versioning.md`, `2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-dual-speed-recall-orchestration.md`

## Problem

The only context surface is `tools.mindcore.recall_context`. It ranks one memory page and the Mind's live Knowledge rows with a hybrid score that calls `embedder.embed_batch` on the hot path and `reasoner_permutation` whenever a `Reasoner` is configured, then packs memory records first and Knowledge second into one byte budget, skipping what does not fit and reporting only `tokens_used` (`crates/mindcore-spi/src/workflows.rs`, `rank`, `pack`; `ContextPack`, `crates/mindcore-spi/src/lib.rs`). Its output depends on provider responses, it is not zero-model, it has no reserved slot for rules, it cannot say what it suppressed or could not anchor, and it is reachable only as a SPOKE tool (`.agents/specs/architecture/serving-seam.md`).

The product direction needs a different object: a frame with fixed slots, a reproducible watermark, completeness flags, and a local assembly latency inside a 5–15 ms band. Four things are undecided in the written algorithm and each one blocks a test. The slot-to-ledger map is undefined — where a memory record renders, whether Cognition has a slot, and which fusion applies to which ledger. "100% reproducible" collides with validity windows, because two assemblies at different instants read different states. The latency target collides with S5's read discipline, where a read that names a document projects it to head first. And only one delivery form can reach a pack today, while three forms reach one kernel.

## Decision

MindFrame assembly is a zero-provider deterministic path with one optional `RetrievalMod`, delivered across `mindcore-runtime` (`assemble_mind_frame`), `mindcore-nshm` (`assembleMindFrame`), `mindcore-cli` (`frame` and `mind_frame`), and Mind Viewer (`ContextPreview`). While `writer_ready` is false on a half-promoted store (`I-000503`), frame assembly stays on the read-only fallback. Identical inputs and watermark replay byte-identically; `host_ext` is allowlisted and decision-bearing keys are refused; `mod_hints` and sub-list validation are enforced. Unanchored and suppressed items are named rather than packed, hard-rule overflow halts before `M2`, and grant or snapshot movement between admission and release refuses the frame.

The revision tail and Track U1–U5 conditions/results remain unshipped and are not marked complete here.

### Implementation evidence

- `crates/mindcore-spi/src/frame.rs::assemble_session_releasing`
- `crates/mindcore-runtime/src/mind.rs::assemble_mind_frame`
- `crates/mindcore-runtime/tests/{scoped_parity.rs,frame_anchor_verifiers.rs}`

## Alternatives considered

- **Make `recall_context` return the frame.** One surface. Rejected: a served tool with a `{records, knowledge, tokens_used}` contract and reasoner stages cannot become a zero-model frame without a SPOKE-visible change and a different latency class.
- **Compose the frame host-side from `recall_context` and `knowledge_get`.** No kernel change. Rejected: several round trips, no reserve, and budgets that cannot be made consistent between calls.
- **Return the overflow frame before the release step.** Nothing to re-verify on a halt. Rejected: the halted frame carries every rule's bytes; a grant or snapshot that moves between admission and release must refuse it as it refuses any content-bearing frame.
- **Narrow the replay claim instead of adding the input.** Fewer parameters. Rejected: the consumption contract promises re-presentation, and an operation that cannot receive the handle it promises to accept makes the promise untestable; the optional `watermark` input is the carrier.
- **Rely on the document cursors to notice a Fact revocation.** No new member. Rejected: a Fact revoke writes `revoked_at` on `knowledge_entries` and moves no cursor, so a re-presented watermark would return the pre-revocation frame; `knowledge_rev` is the member that moves, or every replay would have to be predicate-enforced.
- **Embed the query inside the assembly.** Fewer host duties. Rejected: a provider call on the fast path breaks both the zero-provider and the latency promises.
- **Keep the optional reasoner rerank on the frame.** Reuse the delivered stage. Rejected: a permutation from a model is outside the engine's control; rerank stays on `recall_context` only.
- **A model-backed router as a stage inside assembly, or as the seam `RetrievalMod`.** One path (the router inputs). Rejected: a model call inside the frame breaks the zero-provider and latency promises, and the seam is pure and calls no model; the router is a new workflow operation over the ranked candidate set (`2026-12-02-active-recall-router-capability.md`).
- **`M0` = identity plus a Cognition projection.** Makes the third ledger visible. Rejected: Zero-Mod has no `CognitiveMod`, and the product decision is no raw Cognition slot.
- **`M1` as a soft-procedure slot with its own reserved procedure kinds.** Richer `M1`. Rejected: it needs a second reserved vocabulary nothing declares; hard rules are the only procedures the kernel can identify without a grammar change.
- **One ranked list across Knowledge and Memory.** Simpler packing. Rejected: the two ledgers score on different scales; fusing them needs a cross-ledger score the delivered memory cache and the retrieval channel do not share.
- **Read the system clock inside assembly.** Fewer parameters. Rejected: two calls at different instants differ by construction; `now` must be an input for U5 to mean anything.
- **Fold `counterparty_id` into `scene_ctx`.** One less parameter. Rejected: the counterparty is a first-class scene and Mod input the host names explicitly; burying it in free text makes it unauditable.
- **No Mod seam, or a general one.** Either Arm 3 cannot act inside the kernel, or every slot kind is injectable. Rejected: Stage 1 must run one deterministic RetrievalMod through the same kernel path every arm uses, and nothing more (`2026-12-02-zero-mod-core-kernel-boundary.md`).
- **Trust the `RetrievalMod` result.** No check. Rejected: a Mod could re-admit a suppressed item or smuggle one in; the sub-list check is one comparison and keeps the boundary enforceable.
- **Facade, binding and tool in Phase 1A.** Every form from day one. Rejected: Stage 1 runs in-process in Rust; the binding and the peer carrier add surfaces the experiment does not use and the `host_ext` red line discourages.
- **Omit `mod_hints` until the first Mod.** One less empty member. Rejected: the field is part of the stable contract; a consumer written against Zero-Mod must not change shape when a Mod runs.
- **Audit `host_ext` and ignore a decision key.** Lenient. Rejected: a host whose logic was silently dropped proceeds as if it ran; refusal is the honest answer.

## Consequences

- **The latency figure depends on S5's catch-up-on-read discipline.** Mitigation: U5 measures with a current projection and catch-up outside the window, and says so; a cold figure is reported beside it.
- **Two assembly paths coexist** until a future convergence decision. Mitigation: shared scoring helpers serve both; `recall_context` evolves independently (see `2026-12-27-cjk-tokenizer-and-query-ranked-recall.md` for query-ranked Knowledge packing and 50/50 water-filling).
- **A call without `query_vec` ranks lexically only** and may recall less. Mitigation: it is a declared input, readiness flags say which channel served, and Stage 1 pins the vector channel on for every arm.
- **`M1` holds hard rules only.** It reads narrower than "active procedures"; a soft-procedure slot is a later grammar decision, not an omission.
- **The watermark grows with the documents read.** Mitigation: it lists only documents the frame actually read.
- **The seam is one optional parameter today and the obvious place to add a second.** Mitigation: the static signature check and the sub-list check; a second slot kind needs its own record.

The former proposed twin was deleted under `.agents/adr/implemented/process/2026-12-26-v03-scope-pruning-and-adr-cleanup.md`; unshipped criteria remain incomplete and are not marked done here.
