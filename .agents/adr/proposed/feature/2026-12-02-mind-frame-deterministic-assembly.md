# ADR: MindFrame is assembled by a zero-provider deterministic kernel path, separate from recall_context

Status: proposed — an authenticated in-process baseline returns frames, watermarks and partial completeness flags; it implements the hard reserve, `M2` packing, watermark replay refusal and optimistic (non-atomic) release revalidation. `M_delta` revision tail, the full completeness flag set and latency remain proposed/unmeasured until Track U runs.
Date: 2026-12-02
Scope: The `assemble_mind_frame` contract — its inputs, the one `RetrievalMod` seam, the slot map onto the Knowledge, Memory and Cognition ledgers, the zero-provider fast path, the determinism conditions, the watermark, `completeness_flags`, the `host_ext` audit rule, the delivery forms that reach it before the gate, and the Track U suite that verifies it
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-soft-procedure-slot.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-11-27-hybrid-knowledge-index-strategy.md`, `2026-11-27-dual-store-knowledge-boundary.md`, `2026-11-25-three-delivery-forms.md`, `2026-11-27-per-document-versioning.md`, `2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-dual-speed-recall-orchestration.md`

## Problem

The only context surface is `tools.mindcore.recall_context`. It ranks one memory page and the Mind's live Knowledge rows with a hybrid score that calls `embedder.embed_batch` on the hot path and `reasoner_permutation` whenever a `Reasoner` is configured, then packs memory records first and Knowledge second into one byte budget, skipping what does not fit and reporting only `tokens_used` (`crates/mindcore-spi/src/workflows.rs`, `rank`, `pack`; `ContextPack`, `crates/mindcore-spi/src/lib.rs`). Its output depends on provider responses, it is not zero-model, it has no reserved slot for rules, it cannot say what it suppressed or could not anchor, and it is reachable only as a SPOKE tool (`.agents/specs/architecture/serving-seam.md`).

The product direction needs a different object: a frame with fixed slots, a reproducible watermark, completeness flags, and a local assembly latency inside a 5–15 ms band. Four things are undecided in the written algorithm and each one blocks a test. The slot-to-ledger map is undefined — where a memory record renders, whether Cognition has a slot, and which fusion applies to which ledger. "100% reproducible" collides with validity windows, because two assemblies at different instants read different states. The latency target collides with S5's read discipline, where a read that names a document projects it to head first. And only one delivery form can reach a pack today, while three forms reach one kernel.

## Proposal

The in-process entry binds an authenticated `FrameSession`: the session generates section and
Fact admission and exposes only admitted rule reads, scoped retrieval and authorized memory.
Memory recall uses the explicit subject and selection in `MemoryRecallRequest`; its live records
carry content, revision and anchor into `FrameItem::Memory`. The session supplies stored vectors
under the requested identity to the pure scorer, without invoking a provider. The process-wide
workflow and unauthenticated Mind handle have no session and refuse frame assembly.

**Inputs.**

```text
assemble_mind_frame(mind_id, principal, counterparty_id, scene_ctx, query_text,
                    query_vec: Option<Vec<f32>>, B_total, host_ext, now,
                    watermark: Option<Watermark>, retrieval_mod: Option<RetrievalMod>) -> MindFrame
```

- `query_vec` is an input, computed by the host outside the fast path; `None` means the lexical channel alone.
- `now` is an explicit input. The assembly path never reads the system clock; reproducibility is a condition on equal inputs, and the clock is one of them. The kernel's one clock read is the Phase 1B composite cache's expiry check, which is off this path (`2026-12-02-production-hardening-and-data-control.md`).
- `scene_ctx` is host-authored text carried verbatim into `M_delta`; the kernel does not interpret it.
- `counterparty_id` is an explicit parameter the kernel carries into the scene and Mod context; it never widens authorization. The authorized scope is resolved from `(mind_id, principal)` alone, which is the delivered admission shape.
- `B_min_reserve` is not a parameter; it is the kernel constant of `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`.
- `retrieval_mod` is the one Mod seam (`2026-12-02-zero-mod-core-kernel-boundary.md`): an optional pure modifier over the already-visible, already-suppressed, non-hard `M2` candidate list. Zero-Mod passes `None`. It may filter and re-order that list and nothing else: it never sees a hard rule, a suppressed or revoked item or a refused candidate, it calls no model, and the kernel refuses its result unless it is a sub-list of the input. No Mod loader or `mod_state` store exists.
- `watermark` is the optional replay input: `None` assembles from the current snapshot and records it; `Some(w)` re-presents a watermark an earlier frame returned, and the kernel answers from the pinned versions or refuses — it never re-reads a moved snapshot silently. A replay request is this watermark together with the `now` the frame was assembled under and the same inputs; every carrier that ships the operation carries the complete request (`2026-11-27-spoke-knowledge-protocol-gaps.md`).

**Return shape.**

```text
MindFrame { M0, M1, M2, M_delta, mod_hints, completeness_flags, watermark, host_ext_keys }
```

`mod_hints` is always present and part of the stable contract: empty in Zero-Mod, populated only when a Mod runs.

**Slot map onto the ledgers.** Each slot has one ledger, one source and one order.

| Slot | Content | Ledger | Source | Order |
|---|---|---|---|---|
| `M0` | identity | none (kernel metadata) | the Mind's registry row | one item |
| `M1` | the applicable hard constraints, whole | Knowledge | the loader of `2026-12-02-hard-constraint-reserve-and-rule-overflow.md` | document position, then Fact entry id |
| `M1` procedure part | live `procedure` sections inside the admitted read set, under `B_proc` | Knowledge | the narrow reader's procedure read, reusing the L1 position order | document position, then section id; truncated entries carry a continuation position |
| `M2` | recalled evidence | Knowledge (soft sections and soft Facts) and Memory (records) | the retrieval channel (`2026-11-27-hybrid-knowledge-index-strategy.md`); Knowledge sub-slot under reciprocal-rank fusion of the lexical and optional vector channels; Memory sub-slot under the delivered memory score with the supplied vector | rank, ties by stable id; then the optional `retrieval_mod` |
| `M_delta` | revision tail and scene focus | Memory | the `N` most recent memory records at `now`, each with its own revision, then `scene_ctx` verbatim; `N` is frozen in the Stage 1 pre-registration | newest first |

Cognition has no slot: it reaches the frame only through a `CognitiveMod` projection, and Zero-Mod has none (`cognition_read` stays its surface). `M2` is filled from one candidate list built by alternating the two sub-slots in rank order — first Knowledge, then Memory. The optional `retrieval_mod` may filter or re-order that list; the packer then fills `B_m2_remain` in list order, packing each item whole or skipping it, never cutting it. A memory record already in `M_delta` is not repeated in `M2`; its tokens are counted in `M_delta`. Every item carries its domain label, its own version and its anchor (`2026-12-02-provenance-anchors-across-kmc.md`); the two ledgers are never fused into one score.

**The procedure part is a separate frame member.** Post-gate, `MindFrame` carries `m1` (the hard part, byte-identical to Phase 1A) followed by `m1_proc` (the procedure part of `2026-12-02-soft-procedure-slot.md`); the meter reports `M1_hard` and `M1_proc` apart. A Phase 1A consumer that reads only `m1` sees exactly what it saw. The third `M1` part — a `CognitiveMod` projection — has no producer in this kernel: the only shipped Mod seam, `retrieval_mod`, filters or re-orders the `M2` candidate list and never contributes to `M1`.

**Assembly order.**

1. **Admission before any read.** `admit_mind` → live grants → coverage, then the memory ACL order (`crates/mindcore-spoke/src/content.rs`, `recall_body`). A denied caller receives `PermissionDenied` and no storage read happens; no `ReadBinding` method runs before admission succeeds.
2. **One snapshot.** The memory snapshot and the projection cursor set of every document read are taken on one path and recorded as the watermark.
3. **Live revisions and `S_sup`.** Superseded and revoked items are removed from the candidate set and named (`2026-12-02-read-path-supersession-and-revocation.md`).
4. **Hard constraints.** Loaded whole into `M1`; on overflow the frame halts — no `M2` is ranked or packed and the frame carries `M1`, the flags and the watermark only — and, because a halted frame still carries content, it passes step 7 like any other frame instead of returning early.
5. **`M0` and `M_delta`.**
6. **`M2`.** The visible-candidate predicate runs before scoring; unanchored items are dropped to `unanchored[]`; the pure scorer ranks; the alternating candidate list is built; the optional `retrieval_mod` filters or re-orders it, with `counterparty_id` and `scene_ctx` in its context, and its result is checked to be a sub-list of the input; the packer fills `B_m2_remain`.
7. **Release.** One final transaction re-reads the grants and the snapshot in the `settle_recall` shape; a moved snapshot refuses with the existing revision-conflict code rather than releasing a frame from a state the caller was never admitted to. Every content-bearing frame — complete or halted — leaves only through this step.

**Zero-provider fast path.** The frame calls no `Reasoner` and no `Embedder`. `rank` is split into a pure `score` (the existing `hybrid_scores` and stable sort over stored vectors and the supplied query vector) and its provider legs (query and miss embedding, reasoner permutation); `assemble_mind_frame` uses `score` only, and `recall_context` keeps its behaviour and wire shape unchanged. One retrieval path, two callers. A `RetrievalMod` on the seam is bound by the same rule: it calls no model.

**Zero router calls, by construction.** `assemble_mind_frame` takes no `MindCapabilities`, so a configured `ActiveRecallRouter` is unreachable from the frame. The router lives only in the post-gate `route_recall` operation, which reuses this record's deterministic substrate — admission, one snapshot, the hard-rule load with its reserve, `score` and the release step — over the soft candidates and calls no router when that substrate halts: a hard-rule overflow is answered as the frame answers it, with `rule_overflow` and `overflow_halt`, no route and no router call. `recall_context` takes `caps` and never reads `router`, so its behaviour and wire shape stay byte-unchanged (`2026-12-02-active-recall-router-capability.md`). A deep read is that explicit call, never an `host_ext` key (`2026-12-02-dual-speed-recall-orchestration.md`).

**Determinism.** Given equal `(mind_id, principal, counterparty_id, scene_ctx, query_text, query_vec, B_total, host_ext, now, watermark)`, the same `retrieval_mod` when one is passed, the same memory snapshot, the same knowledge revision and the same projection cursor set, two processes produce a byte-identical frame. Ties are broken by stable id, maps are emitted in sorted key order, and the frame carries order, not scores.

**Watermark.**

```text
watermark { memory_snapshot, knowledge_rev,
            projection: [(document_ref, projected_version, projected_commit, compiler_version)],
            now }
```

It lists only the documents the frame read, plus one revision for the Facts: `knowledge_rev` is a monotonic counter the Fact store advances on every entry write, supersession and revocation, so a revoked Fact moves the watermark although no document did. A later call that presents the same watermark is answered from the same pinned versions; a memory snapshot, a knowledge revision or a cursor that has moved is refused, not re-read. The cursor triple is the S5 cursor (`2026-11-27-derived-knowledge-indexes.md`), so "watermark" in this record means this structure and nothing looser.

**`completeness_flags`.**

| Flag | Meaning |
|---|---|
| `rule_overflow`, `overflow_halt` | the applicable rules did not fit; nothing was ranked or packed |
| `overflowed_rule_ids[]`, `overflow_needed_tokens`, `overflow_budget` | what did not fit and the budget it had |
| `conflict_pending`, `conflict_ids[]` | a suppression was undecidable; the named items were packed on neither side |
| `suppressed[]` | the superseded items removed from the candidate set |
| `unanchored[]` | the items refused for a missing or unverifiable anchor |
| `truncated[]` | budget-dropped ranked items; every successful frame also seeds the fixed markers `unavailable:anchor-validation`, `unavailable:revision-tail` and `unavailable:source-bytes`, and a halted frame adds `unavailable:memory-anchor-enumeration`. These are fixed capability markers, not per-item absence signals; `unavailable:revision-tail` reports that the `M_delta` revision tail is not delivered in this baseline and is removed when Track U delivers it. After the gate, `truncated[]` also names an omitted procedure with its continuation position and its complete pinned handle. An oversized first procedure emits the fixed descriptor in `truncated[]` with a continuation; the descriptor is bounded to fit `B_proc`. If `B_proc` cannot hold the descriptor, assembly refuses with a budget-too-small error before emitting any procedure. |
| `token_meter` | tokens per slot, `B_total`, `B_min_reserve`, `B_m2_remain`; post-gate `M1` is metered as `M1_hard` and `M1_proc` apart |

**`host_ext` audit rule.** The kernel accepts an empty `host_ext` or one whose keys are on the Phase 1A allowlist (`correlation_id`, `timestamp`), records the keys on `host_ext_keys`, reads none of the values for any decision, and refuses any other key with `HOST_EXT_DECISION_BEARING`. The key names no consumer: the first consumer passes its own identifier as the correlation id (`2026-12-02-generic-core-and-consumer-boundary.md`). Refusal over silent ignoring: a consumer whose guard logic was dropped must find out, not proceed as if it ran.

**Zero-lag revocation, defined.** No cache or index hit is served after a revocation that committed before the assembly's admission check; a revocation that commits after that check and before release is caught by the release transaction; one in-flight frame is the bound. Track U's revocation check is stated against this definition, not against a literal zero.

**Delivery forms before the gate.** The frame is reachable in-process only: a `MindWorkflows` operation and a facade method on `Mind` (`crates/mindcore-runtime/src/mind.rs`), under the one authorization rule the three forms share (`2026-11-25-three-delivery-forms.md`). The native binding function and the SPOKE carrier ship after the gate (`2026-11-27-spoke-knowledge-protocol-gaps.md`); Stage 1 runs in-process on purpose, because a peer round trip adds channel variance and invites `host_ext` leakage.

**What this record does not own.** Assembly mechanics are here. The consumer's contract — the read order, watermark use, the capability degrade contract, the refuse-and-flag shape and the parity owed across the three delivery forms — is `2026-12-02-mindframe-consumption-and-delivery-contract.md`. A halt's disposition is the consumer's (`2026-12-02-host-profile-contract.md`); a Mod's lifecycle and state are `2026-12-02-mod-lifecycle-and-data-sovereignty.md`'s; the six-stage loop this frame is stage four of is `2026-12-02-end-to-end-knowledge-lifecycle.md`; the soft procedures `M1` gains after the gate are `2026-12-02-soft-procedure-slot.md`'s; and the acceptance rows for U1 to U5 sit in the matrix of `2026-12-02-consumption-acceptance-and-evaluation.md`. Every word here is the consumer-neutral vocabulary of `2026-12-02-generic-core-and-consumer-boundary.md`.

**Track U — kernel verification.** This record owns Track U and assembly latency; the gated lifecycle's metric table has no assembly row. Track U proves kernel correctness, never universality or utility.

| Check | Passes when | Conditions |
|---|---|---|
| U1 provenance and K/M/C fidelity | 100% of packed items carry a verifiable anchor and the right domain | Stage 1 fixture set |
| U2 read-path non-contradiction | 100%: no suppressed item packed; every undecidable case flagged, pointer-decided or declared-key | fixture set contains each structural case and one declared-key case (`2026-12-02-read-path-supersession-and-revocation.md`) |
| U3 retrieval-time revocation | 100%, zero leaks under the definition above | grant revoked before admission; revoked between admission and release; a Fact revoked between admission and release; the same on the halted path — an overflow frame whose grant or snapshot moves before release is refused and releases no rule body |
| U4 reserve and overflow | 100%: squeeze cases halt with no `M2`; fitting rules are byte-complete | at least one squeeze case |
| U5 deterministic assembly | 100% equal bytes across two processes; local p99 below 15 ms | frozen Stage 1 asset set, warm projection with catch-up outside the measured window, `query_vec` precomputed, `retrieval_mod` `None` (Zero-Mod), release build; hardware class named in the report; cold p99 and Arm 3's p99 reported separately |

The U5 figure is the Zero-Mod path with `retrieval_mod` `None`; a seam `RetrievalMod` calls no model, and Arm 3's assembly latency is reported beside it. The 15 ms bound is the upper edge of the 5–15 ms band and is an assembly figure, not an end-to-end inference figure.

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

## Acceptance criteria

- A counting test double records zero `Reasoner` and zero `Embedder` calls during assembly, with both configured.
- The same counting double records zero router calls during assembly with an `ActiveRecallRouter` configured, and the signature carries no `MindCapabilities`; a dual-speed host leaves the frame byte-unchanged — the router capability record's zero-call row (`2026-12-02-active-recall-router-capability.md`, `2026-12-02-dual-speed-recall-orchestration.md`).
- The same inputs, snapshot, cursor set and `now` produce a byte-identical frame in two processes; a second call presenting the same watermark through the operation's `watermark` input returns the same frame.
- The facade returns the frame; `recall_context` answers with byte-identical wire shape; no SPOKE operation carries the frame before the gate.
- A `host_ext` with a key outside the allowlist is refused with `HOST_EXT_DECISION_BEARING`; an allowed one is recorded on `host_ext_keys`.
- `mod_hints` is present and empty on every Zero-Mod frame; with a `RetrievalMod` passed it is populated by that Mod.
- A `RetrievalMod` that returns an item outside its input is refused by name; one that filters or re-orders yields a visible-candidate set, `M1` and `suppressed[]` equal to the Zero-Mod run's, with only `M2` membership or order changed.
- `counterparty_id` reaches the scene and Mod context handed to the seam and never changes the authorized scope.
- Each of U1 to U5 passes under its stated conditions, and the U5 report names corpus, projection state, build and hardware, with the cold figure beside the warm one.
- An unanchored item appears in `unanchored[]` and not in `M2`; a suppressed item appears in `suppressed[]` and not in any slot; an undecidable suppression sets `conflict_pending` and packs neither side.
- Rules that exceed the reserve produce `rule_overflow`, `overflow_halt`, the unfit ids, and no `M2`; rules that fit are byte-complete whatever the memory volume.
- A revocation that commits before admission yields no item; one that commits between admission and release refuses the frame. The same holds for a revoked Fact (`knowledge_rev` moved) and for a halted frame: a re-presented watermark never returns a revoked Fact, and an overflow frame whose grant or snapshot moved before release is refused with no rule body released.

## Risks

- **The latency figure depends on S5's catch-up-on-read discipline.** Mitigation: U5 measures with a current projection and catch-up outside the window, and says so; a cold figure is reported beside it.
- **Two assembly paths coexist** until the post-gate convergence decision. Mitigation: one scoring function serves both; `recall_context` is frozen as shipped.
- **A call without `query_vec` ranks lexically only** and may recall less. Mitigation: it is a declared input, readiness flags say which channel served, and Stage 1 pins the vector channel on for every arm.
- **`M1` holds hard rules only.** It reads narrower than "active procedures"; a soft-procedure slot is a later grammar decision, not an omission.
- **The watermark grows with the documents read.** Mitigation: it lists only documents the frame actually read.
- **The seam is one optional parameter today and the obvious place to add a second.** Mitigation: the static signature check and the sub-list check; a second slot kind needs its own record.
