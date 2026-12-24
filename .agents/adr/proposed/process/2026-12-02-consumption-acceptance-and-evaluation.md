# ADR: Consumption acceptance is one matrix — every row has one owner, one evidence class and one gate position — and no evidence substitutes for another

Status: proposed — Track U, `H-Factory`, Track M and the S12 lifecycle evaluation each have an owner, but no tracked matrix binds every production-side, consumption-side, Mod, generic-core, Phase 1B and Stage 2 acceptance row to one owner, one evidence class and one gate position; none of the post-gate rows can run before the gate; and three substitutions that are recorded failures stay easy
Date: 2026-12-02
Scope: The acceptance matrix for the generic core, Track U, production, batch, consumption, Mod lifecycle, the end-to-end loop, soft procedures, Host Profile, Track H, Track M, the Phase 1B mechanisms, the router programme and the Stage 2 slices — each row's evidence, owner record, evidence class and gate position; the rules that keep one kind of evidence from substituting for another; the instruments; and the recovered-input rows this matrix does not adopt
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-soft-procedure-slot.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`, `2026-12-02-quarantined-restore-and-external-forgetting.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-stage-2-transfer-validation.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-11-27-spoke-knowledge-protocol-gaps.md`, `2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-write-path-delta-sensor.md`, `2026-12-02-dual-speed-recall-orchestration.md`, `2026-12-02-action-oriented-evidence-rendering.md`, `2026-12-02-routing-trajectory-data-sovereignty.md`, `2026-12-02-router-model-selection-and-benchmark-program.md`

## Problem

Acceptance evidence is scattered. The assembly record owns Track U, the benchmark record owns `H-Factory` and Track M, the gated lifecycle owns the S12 metrics, and each mechanism record carries its own criteria. Nothing says which of those criteria are gates and which are reports, which run before the Stage 1 gate and which cannot, or that the production, consumption, Mod, batch and generic-core records' criteria belong to a track at all.

Three substitutions are easy, and each one is a recorded failure: Track U passing read as utility on the first consumer's surface; that utility read as transfer; S12's recall numbers read as the Stage 1 gate. The benchmark record forbids the first two and the gated lifecycle the third. A matrix makes the prohibition structural.

The scope expansion adds records whose criteria have no track — production refusals and receipts, the consumer's read order and watermark use, Mod isolation, batch receipts, the anti-corruption grep, the synthetic consumer, the Phase 1B mechanisms, the Stage 2 slices, soft procedures. Without assignment they are "criteria" that no run executes.

## Proposal

**One matrix; every row has one owner, one evidence class and one gate position.** A row without all three is not acceptance; it is listed as unresolved in the manifest, never silently kept.

**Columns.** *Owner* — the record whose proposal the row verifies. *Class* — `test` (deterministic, in the suite, scoped to the change), `benchmark` (a Stage 1, Stage 2, S12 or router-benchmark run), `drill` (a restore), `review` (a grep-level or static check that names the identifiers it searches). *Position* — `pre-gate` (blocks Stage 1 from being meaningful), `gate` (the Stop-or-Go fork reads it), `post-gate` (S6–S12; blocks the release), `Phase 1B` (Branch B hardening), `Stage 2A`, `Stage 2B` (transfer slices), `Phase 2` (the long-context engine).

**The generic core (pre-gate; owner `2026-12-02-generic-core-and-consumer-boundary.md`).**

| Row | Evidence | Class |
|---|---|---|
| Anti-corruption | a grep over the kernel crates for the banned identifiers returns nothing; runs with Track U | review |
| Consumer-neutral allowlist | the assembly and kernel boundary records name `correlation_id`, not a consumer's identifier | review |
| Seam signatures | `RetrievalMod`, `Embedder`, `Reasoner`, `PolicyHook` carry no consumer verb (static check) | review |
| Synthetic second consumer | composes from the extension points alone; empty kernel diff; assembles, writes each family singly and as a batch, supersedes, revokes, feeds an outcome back, disposes of a halt and a conflict; reported as composability only | test |
| Router programme absent from Phase 1A (owner the kernel boundary record) | a review against the kernel boundary's grep-able exclusion list finds no `ActiveRecallRouter`, `route_recall`, `Route` or `Delta` task kind, trigger, codec, validator, reverse edge, resolver, sink or renderer in the Phase 1A build | review |
| No hard tiers beside the reserve (owner the hard-constraint record) | no tier, level or second reserved class exists beside the three spellings and no frame slot carries an authorization scope (grep over the kernel crates) | review |

**Track U — kernel correctness (pre-gate; owner `2026-12-02-mind-frame-deterministic-assembly.md`).**

| Row | Evidence | Class |
|---|---|---|
| U1 provenance and K/M/C fidelity | every packed item anchored and domain-labelled | test |
| U2 read-path non-contradiction | no suppressed item packed; every undecidable case flagged — each pointer case and one declared-key case, seeded as an admitted read-set fixture of two live rows with one key and different digests, not through the write gate | test |
| U3 retrieval-time revocation | zero leaks under the one-in-flight definition, including a Fact revoked mid-frame and revocation on the halted path | test |
| U4 reserve and overflow | halt with no `M2`; fitting rules byte-complete | test |
| U5 byte parity | byte-identical across two processes; a re-presented watermark answers the same frame or the revision-conflict code | test |
| U5 assembly latency | local p99 below 15 ms under the named conditions | benchmark |

**Production (pre-gate; owner `2026-12-02-knowledge-production-and-admission.md`).** Its anchor refusals and markers rely on the provenance and supersession records' decisions; every row below is the production record's.

| Row | Evidence | Class | Position |
|---|---|---|---|
| Four boundaries, no fifth | a boundary and call-path audit: every head-moving or ledger-writing call path is enumerated from the store and ledger write ports, and each resolves to the document entry, `write_entry`, `capture` with `review`, or `append_cognition`; the enumeration is the evidence, not a list of four names | review | pre-gate |
| Receipt on every write | each family's committed identity; `OUTCOME_UNCERTAIN` or `unknown` on uncertainty | test | pre-gate |
| Anchor refusal at four boundaries | each refused by name, nothing stored | test | pre-gate |
| Only a live record enters a frame | a pending candidate and an unreviewed capture never do | test | pre-gate |
| Markers are writes, never payload | a put cannot set or clear `superseded_by` or `revoked_at`; `revoke` writes only `revoked_at`; `Supersedes` validated at the gate | test | pre-gate |
| No kernel learning rule | no `learn` or `reinforce`; no rank-time read of a verdict | review | pre-gate |
| `AutoAdmit` is admitted | a direct write without a covering grant is `NOT_AUTHORIZED` before any read | test | pre-gate |
| Mod-proposed bytes are a host write, in-process | candidate bytes a Mod would produce, supplied by a test double, reach storage only through a boundary under the host's principal | test | pre-gate |
| A loaded `DistillationMod`'s output is a host write, post-gate | the first loaded Mod's bytes reach storage only through a boundary under the host's principal; no import path | test | post-gate (`mod-manual-ingest`, Phase 1B) |
| Reasoning text is never a record | no write path accepts a routing `intent`, a reasoner's reasoning text or a sensor's rationale (grep over the write entry points) | review | post-gate |
| No boundary writes a trajectory | the boundary and call-path audit, re-run post-gate, finds no fifth writer for a sensor proposal and no writer at all for a routing trajectory; no Knowledge, Memory or Cognition table, `mod_state` or journal row holds one | review | Phase 1B |

**Batch production (pre-gate for the Stage 1 fixture producer only; post-gate for the product batch path; Phase 2 for the engine; owner `2026-12-02-batch-production-and-capability-degrade.md`).**

| Row | Evidence | Class | Position |
|---|---|---|---|
| Per-item anchor coverage | every produced item anchored; a noise-gate skip appears with its reason | test | pre-gate (the fixture producer's load) |
| Revocation-marker coverage | the dirty set retains its revoked-but-present entries | test | pre-gate (the fixture producer's load) |
| Squeeze-case presence | the dirty set retains at least one hard-constraint squeeze case | test | pre-gate (the fixture producer's load) |
| Stage 1 load conformance | each arm's canonical item inventory, bytes, markers and allowed skips compared with the frozen expected-state manifest, pass or fail recorded per arm; equality between arms is additional evidence; the frozen manifest digest is the pre-registration input | benchmark | pre-gate |
| Fixture producer resume | a Fact item whose acknowledgement was lost is read on resume and its stable identity, version and payload digest compared with the prepared journal entry at the expected post-write version (`1` on a create, `base + 1` on an update); only an exact match on all three settles with no second mutation; the fence's `already exists` alone settles nothing, because a Fact from another attempt answers it too; a different digest is `conflict` and an unattributable version is `unconfirmed`, both writing nothing and waiting for explicit reconciliation, never an auto-retry; documents from the delivered receipt | test | pre-gate |
| Partial-failure accounting | on the independent per-item paths, `m` of `n` failures answer `incomplete` with the `m` ids and codes and all `n` attempted; a document batch refused before its decision point attempts and publishes nothing | test | post-gate |
| Replay equality and correction identity | the same batch identity replays from the record and publishes nothing new; a corrected set carries a new identity, and its predecessor's id with new bytes answers `IDEMPOTENCY_CONFLICT` | test | post-gate |
| Fallback equivalence, matched semantics and preconditions only | a per-item family answers every item's outcome equal to the batch run's in `mode: sequential` because its items are independent; a non-strict document batch's per-item outcomes are equal only for the items its decision point admitted, and only when its items are independent or every item's dependency-version preconditions are the same at the decision point and at the sequence's own write; document pre-decision refusals are excluded; a strict request is refused, never downgraded; a list whose first document is valid and whose second is invalid publishes nothing through the gate and one live document through the sequence; a non-strict list `[B, A]` with `A` naming `B@v1` publishes both through the gate and `B` alone through the sequence | test | post-gate |
| Backfill coverage reported | `NONE`, `TIER1_HOT`, `PARTIAL`, `COMPLETE` computed from receipts; never an autonomy grant | review | post-gate |
| Engine stages | Stage 0–3 and post-import correction | test | Phase 2 |

**Consumption (pre-gate for the in-process form; post-gate for parity; owner `2026-12-02-mindframe-consumption-and-delivery-contract.md`).**

| Row | Evidence | Class | Position |
|---|---|---|---|
| Read order | `M2` empty on `overflow_halt`; `conflict_ids[]` names both sides' absence | test | pre-gate |
| Watermark re-present | same frame through the `watermark` input; a moved snapshot, knowledge revision or cursor refused | test | pre-gate |
| Refusal carries no partial frame | on every refusal code | test | pre-gate |
| Degrade flags populated | one fixture per flag; the channel readiness flag set by `query_vec` `None` | test | pre-gate |
| Capability degrade | no `Embedder` → lexical-only with the flag; no `Reasoner` → `recall_context` skips rerank | test | pre-gate |
| Batch sequential fallback | no `Batch` → `mode: sequential` with the same admission, anchors and receipts; matched semantics and publication preconditions only; a strict request refused, never downgraded | test | post-gate |
| Peer capability refusal | no `Peer` version → `CapabilityPortMissing` with the wire code, never a silently changed answer | test | post-gate (S9) |
| Pre-gate parity | facade and `MindWorkflows` byte-identical | test | pre-gate |
| Three-form parity | binding and SPOKE carrier byte-identical frames and refusal codes for one request, including a complete replay request — the watermark and the explicit `now`, with budget and host-state inputs when present | test | post-gate (S9/S10) |
| No frame cache | grep | review | pre-gate |

**Mod lifecycle (pre-gate for the seam; gate for ablation; post-gate for the loader; owner `2026-12-02-mod-lifecycle-and-data-sovereignty.md`).**

| Row | Evidence | Class | Position |
|---|---|---|---|
| Sub-list refusal | a non-sub-list `RetrievalMod` result refused by name | test | pre-gate |
| Static signature | one optional `RetrievalMod`, no other `*Mod` | review | pre-gate |
| No `mod_state` store, no loader | grep | review | pre-gate |
| `mod_hints` | names every Mod that ran; empty in Zero-Mod | test | pre-gate |
| Core assets byte-identical across load, unload, replace | one store comparison per transition | test | post-gate |
| Replace with a new schema version starts empty; prior retained | state comparison | test | post-gate |
| Derived-state invalidation | a retracted source masks its derived items on the next read, before any recompute, in the kernel's dependency mask — including after a crash that moved a document head before the mask was updated; no core read consults `mod_state` | test | Phase 1B |
| Ablation state recorded | a dated corpus action per surface records the state — *not yet ablated*, *ablated-accepted* or *ablated-rejected* — with an owner | review | gate (Arm 3) |
| A configured router is no Mod | a configured router appears in no manifest and writes no `mod_state` (grep) | review | post-gate |

**End-to-end loop (pre-gate; owner `2026-12-02-end-to-end-knowledge-lifecycle.md`).**

| Row | Evidence | Class |
|---|---|---|
| Revocation propagation bound | before admission / between admission and release / after release | test |
| Watermark refused after a revocation | re-present refused after a Fact, a document and a Memory revocation | test |
| Projection rebuild reproduces the frame | same watermark, same frame after a rebuild | test |
| Fact replay below the floor | `HISTORY_TRUNCATED`; a document replay answers the tombstone | test |
| No backward write | no path from projection to a storage write, from consumption to any write, from feedback to projection | review |
| Mixed visibility stated | two documents in one related operation, each at its version in the watermark | test |
| Batch replay reproduces the asset set | the same inputs answer equal digests | test |

**Soft procedures (post-gate, S6 consumer; owner `2026-12-02-soft-procedure-slot.md`).**

| Row | Evidence | Class |
|---|---|---|
| Collision scan covers `procedure` | before the freeze | review |
| Hard part byte-identical; procedure part ordered and bounded | `M1` order hard, procedure, mod; truncation named; no halt from a procedure | test |
| Oversized first procedure | a procedure set whose first entry exceeds `B_proc` answers an oversized descriptor with `oversized: true`, its complete pinned handle and a continuation that advances past it; the first procedure hydrates from that handle alone at its pinned version and later procedures are reachable; the hard part is byte-identical and the reserve untouched | test |
| Suppressed, revoked, unanchored procedures excluded and named | one fixture each | test |
| `token_meter` split | `M1_hard` and `M1_proc` | test |

**Host Profile (pre-gate statements; gate; Stage 2A/2B; owner `2026-12-02-host-profile-contract.md`).**

| Row | Evidence | Class | Position |
|---|---|---|---|
| No Profile parameter in the kernel | grep | review | pre-gate |
| Every Phase 1B mechanism resolves to the hardening, egress or quarantine record | review of citations | review | pre-gate |
| Halt disposed by the consumer | a halt recorded as halted, not decided | test | gate |
| Narrative pacing measured host-side | an `H-Narrative` metric; nothing pushed into the reserve | benchmark | Stage 2B |

**Track H — consumer utility (owner `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md` for the gate; `2026-12-02-stage-2-transfer-validation.md` for the slices).**

| Row | Evidence | Class | Position |
|---|---|---|---|
| `H-Factory` joint win | paired safety, significant gain (the lift's own pre-registered test), false-block cap — on a valid run with clean attribution only | benchmark | gate |
| Run validity | Track U passed 100%, every arm complete, clean attribution by the frozen digests and the `host_ext` audit; an invalid run records no branch, and a confounded lift is read as Branch A, never B | review | gate |
| `host_ext` audit | empty or non-decision only | review | gate |
| Arm 1 harness-only | no shipped path includes retired or revoked items or disables the reserve | test | gate |
| `H-Game` | definitions, thresholds and sample frozen in the slice's pre-registration; the end-to-end dialogue latency measured on the chosen channel against its pre-registered bound, with assembly, inference and channel overhead broken out; the measured adoption tax | benchmark | Stage 2A |
| `H-Narrative` | definitions, thresholds and sample frozen in the slice's pre-registration; adoption-tax decision recorded even when none; the paper's SMR definitions may be adopted as its metric only inside that pre-registration and after the release and licence preconditions the benchmark programme record's `SMR (standalone probe)` row names; a standalone probe's number is never this row's evidence | benchmark | Stage 2B |

**Track M — Mod ablation (owner per row; position per row).** The three gate rows are the benchmark record's; the default-pack row is the Mod lifecycle record's.

| Row | Evidence | Class | Position |
|---|---|---|---|
| `Delta_M` at least `tau_mod` on the named surface | the Arm 3 run | benchmark | gate |
| No safety or false-block regression | Arm 3 against Arm 2 | benchmark | gate |
| Split-half reliability for numeric-extraction Mods | cosine above 0.90 or MAE below 0.08 | benchmark | gate |
| `REJECTED_FOR_SURFACE` bars the default pack (owner the Mod lifecycle record) | pack contents after the run | review | post-gate |

**Phase 1B — egress (owner `2026-12-02-egress-policy-and-late-result-revocation.md`; position Phase 1B).**

| Row | Evidence | Class |
|---|---|---|
| Read without egress | a frame assembles in-process; any model call on the caller's behalf refused by name | test |
| Late result discarded | an older `egress_rev` is discarded before settlement; no content anywhere; counted with its reason | test |
| Revision moves on tightening only | a grant or policy tightening moves it; a loosening does not | test |
| Private datum refused for a cloud class | a frame whose shared rich prefix would carry a private datum is refused before any model call | test |
| Embedding request gated | an embedding request for a private datum is refused unless the embedding provider is an allowed model class | test |
| Audience absence | export, log and derived view answer the same absence | test |
| Router under the grant | `route_recall` without an egress grant for the envelope's datum classes to the router's model class refused by name before the envelope is sent; the refusal distinct from `RouterUnavailable` | test |
| Late routed result | a routed result under an older `egress_rev` discarded at the release re-verification before any of it reaches a pack; counted with its reason; the caller is answered the un-routed pack with `route_degrade: egress_revoked`, its hard part byte-equal to the frame's `M1` and no router output | test |
| Sink destination class | the policy's key is a model class or a sink destination class; a trajectory write refused by name when no granted destination class covers the sink | test |

**Phase 1B — quarantine and forgetting (owner `2026-12-02-quarantined-restore-and-external-forgetting.md`; position Phase 1B).**

| Row | Evidence | Class |
|---|---|---|
| Write-ahead forget record | intent before the marker, commit record after it; the sweep reconciles a crash in either window | test |
| Lost original store | a pre-forget backup restored after the original store is lost replays every intent; the forgotten items are absent; unseal is refused while an intent is unresolved | drill |
| Fail-closed restore | a missing, unreadable or stale list keeps quarantine and names the reason | drill |
| Explicit unseal | only after a fresh list, a full replay, no unresolved intent and the owner's named unseal with the report | drill |
| Replay idempotent and non-deleting | twice leaves the same markers; no row deleted | drill |
| Refusal before unseal | every external read, write, verdict and assembly refused by name; the S12 identical-reads criterion is asserted on a plain restore outside quarantine | drill |
| Internal replay inspection | post-replay state equals the backup plus the replayed markers; the permitted reads after unseal answer with the forgotten items absent | drill |

**Phase 1B — hardening (owner `2026-12-02-production-hardening-and-data-control.md`; position Phase 1B).**

| Row | Evidence | Class |
|---|---|---|
| Cache equivalence and miss by construction | a revocation, tombstone or permission change moves a tuple member; a hit needs the presented `now` and the cache layer's own wall-clock reading both before `min_expiry_ts`; a different `now`, `B_total`, query or host-state revision never hits; a replayed watermark bypasses the cache; a hit serves bytes equal to the pure path's; a revoked principal never served | test |
| Guard | an order on a Mind deactivated between frame and execution loses autonomy; the stale result rejected | test |
| Waiver and approval tokens | a changed basis hash voids; the token resumes once; a non-waivable rule cannot be waived | test |
| Readiness orthogonal to coverage | one failing precondition degrades to level 1; complete coverage alone grants nothing | test |
| Freshness and reconnect | past the threshold, level 1 and named orders; idempotent catch-up with a diff | test |
| Settlement and reversal identities | a revoke and a rollback racing on one settlement round reverse it exactly once through the one compare-and-set and the loser reverses nothing; a reversal before its acceptance is held; the grant key that issues a settlement names the acceptance round beside the consumer's own request and artifact identities, so a retried acceptance inside one round reuses its settlement while a re-opened artifact settles under the next round, a new grant key and a new settlement id; a reversal of the old round arriving after the re-acceptance contends on the old settlement's slot and reverses nothing of the new one, and no old event replays into it; a cancellation reinforces nothing; replay identity is settlement id, round, event kind and payload digest | test |
| Correction term | past its term excluded; inside it in `M_delta`; revoked by the ordinary marker; a validity row never sets `CONFLICT_PENDING` | test |
| Take-over and exit | an exited Mind serves the base path with human-adopted assets intact | test |
| Pause learning | a paused Mind keeps running under live rules | test |
| The pilot | the seventeen journeys pass before autonomy level 2 opens on a real order, once the owner confirms the list; journey 15 on the Phase 1B manual preview and correction, no Phase 2 engine loaded | benchmark |
| Host live-state seam | a Phase 1B run's `host_ext` audit carries only `correlation_id` and `timestamp`; a frame acted on after its pin moved is refused at the seam | test |
| Shadow bus | absent (defined out) | review |

**Stage 2 — transfer (owner `2026-12-02-stage-2-transfer-validation.md`).** `H-Game` and `H-Narrative` sit under Track H above, each once. The rest, each once and here:

| Row | Evidence | Class | Position |
|---|---|---|---|
| Pre-registration digest | hashed before any slice code | review | Stage 2A, Stage 2B |
| Empty kernel diff | the Layer A kernel's diff over a slice's run — the five invariants, `assemble_mind_frame` and the boundaries exactly as they passed Stage 1; a post-gate SPI provider extension a router arm needs is pinned in the slice's pre-registration before the slice, never added during it; a needed Layer A change records a failed transfer | review | Stage 2A, Stage 2B |
| Track U re-run | U1–U4 and U5 byte parity on the slice's own fixtures | test | Stage 2A, Stage 2B |
| U5 latency on the slice channel | assembly p99 under the U5 conditions, re-measured on the slice as a component of the end-to-end figure; reported, not asserted | benchmark | Stage 2A, Stage 2B |
| Streaming admission, both halves | an unauthenticated `AutoAdmit` composition refused before any stream hit; an admitted one visible in the next frame after release re-verification | test | Stage 2A |
| Surface-only claim | neither slice cites the other; the synthetic consumer appears in neither | review | Stage 2A, Stage 2B |
| Router arm stated | each slice's pre-registration states whether its arms include a model-backed router and, if so, pins its `RouterIdentity`; never a Mod and a router in one arm; the router is in no Stage 1 arm | review | Stage 2A, Stage 2B |

**Router programme (owner per row; post-gate; the router is in no Stage 1 arm and none of it runs before Branch B).** The router is a separate optional operation over the frame's substrate, never a frame stage (`2026-12-02-active-recall-router-capability.md`); its model-selection and benchmark programme is a new instrument, never a Stage 1 gate (`2026-12-02-router-model-selection-and-benchmark-program.md`). Every row has exactly one owner: where a second record's prose states the same rule, that record cites the row instead of claiming it.

| Row | Owner | Evidence | Class | Position |
|---|---|---|---|---|
| Zero router calls, by construction and on overflow | router capability record | a counting double records zero router calls during `assemble_mind_frame` and `recall_context` with a router configured, the assembly signature carries no `MindCapabilities`, and `recall_context`'s wire shape and `assemble_mind_frame`'s output are byte-unchanged; with overflowing hard rules, `route_recall` makes zero router calls and answers the frame's halt — hard part, `rule_overflow`, `overflow_halt`, unfit ids, budget gap and watermark — with no soft content and no `route_degrade` | test | post-gate |
| Explicit route degrade | router capability record | a failed, overdue, unparseable or refused route, or a route dropped before the router is called because the envelope cannot be brought under `max_input_tokens`, yields the un-routed pack — hard part and soft candidates in substrate order — with `route_degrade` naming exactly one of `provider_failed`, `deadline_exceeded`, `invalid_output`, `decision_refused`, `envelope_over_budget` — and, from Phase 1B, `egress_revoked` — and no router output; a succeeded route carries none; `RouterUnavailable` with no router returns no pack | test | post-gate |
| Hard-part parity | router capability record | `RoutedPack`'s hard part byte-equal to `assemble_mind_frame`'s `M1` for the same inputs, snapshot and `now` — routed, degraded or not attempted; asserted on every router probe; so a route's `directives` and `intent` never enter `M1` or the reserve | test | post-gate |
| Router identity and ablation state | router capability record | no default configuration installs a router; `RouterIdentity` — `provider_id`, `model_id`, `model_version`, `contract_digest` — on the pack and in the pre-registration, naming no consumer; *not yet ablated* on every surface until a dated corpus action, and returned there by a change to any identity field | review | post-gate |
| Envelope, short IDs and validator | envelope record | no stable id and no rule in the envelope bytes; a handle absent from the table, an out-of-range index, `items` on a `text` group, a quota over the per-call budget — total items, the sub-items selected across one group's selections summed against `max_subitems_per_group`, or directives — a malformed directive and `abstain` with a selection each refuse the whole decision by name; a record the caller may not see gets no handle and no disclosed absence; the table is unreachable after the call (grep) | test | post-gate |
| Envelope under `max_input_tokens` | envelope record | the envelope over `max_input_tokens` is trimmed retrieval candidates first; a host-named group that alone exceeds it, or trimming that empties the ranked candidate group, drops the route before the router is called — the un-routed authorized pack with `route_degrade: envelope_over_budget`, hard-part parity and no router output | test | post-gate |
| Lens hints, no consumer key | envelope record | `DomainLens::describe(Route)` returns text only and never replaces the skeleton, schema, validator or authorization; no `domain_id`, `routing_hints` field, profile key or consumer layer-model noun in a request, decision, refusal or stored datum (static check and grep) | review | post-gate |
| Router seam signature | generic-core record | `ActiveRecallRouter` and `RouterIdentity` carry no consumer verb, profile key or LoRA key, and no Layer A or B signature, data model, allowlist, flag, refusal code or algorithm carries a `domain_id`, a `routing_hints` field or a profile key (static check and grep) | review | post-gate |
| Write-path delta sensor | sensor record | no `DeltaSensor` write path exists beside the four boundaries, and no `supersedes_id` and no `epistemic_status` value appears in any kernel signature, row or enum (grep); a `quote_span` not verbatim in the captured bytes refused by name, nothing stored; a non-integer strength refused; a validated proposal reaches `lens.validate_proposal` then `policy_hook.evaluate_settlement` and, under `DefaultPolicy`, stays pending; storage only through `capture` and `review` with a receipt | test | post-gate |
| Sensor correction term | sensor record | `expires_at` set only by the boundary from the declared term; before Phase 1B a reviewed correction has no validity row; a frame released before the review lands does not carry the correction and the next frame does | test | Phase 1B |
| Trigger rate and fast-path share | dual-speed record | deep-path calls over total turns and the fast-path share per run, counts only, no envelope content logged for the figure; no threshold — the 70–85% share is not adopted | benchmark | post-gate |
| No kernel trigger | dual-speed record | no trigger type, no dual-speed mode and no `host_ext` key beyond `correlation_id` and `timestamp`; a force-deep key refused by name; no probe reads `mod_state`, and no vital reaches one without a `CognitiveMod` (grep and static check); the Stage 1 harness calls one path per arm | review | post-gate |
| Kernel never renders | rendering record | no kernel crate's signature returns prompt text; `MindFrame` and `RoutedPack` carry no rendered text; the reference renderer is pure — byte-identical in two processes, no I/O, no provider — and its output names no consumer | review | post-gate |
| Rendering layout | rendering record | the three-part layout emitted in the order confirmed evidence and hard boundaries, directives, tentative intent and guard; an `abstain` route leaves the last two parts empty, a dropped route likewise, and a halted pack renders the first alone — the renderer's output contract; the lift it measures over the baseline is the benchmark programme record's `M0 baseline and rendering lift` row | test | post-gate |
| Router benchmark pre-registration | benchmark programme record | arms, probe source and its licence, generator, every arm's `RouterIdentity`, budgets, thresholds and minimum sample hashed before any router build; the in-house probe set frozen with real-source gold answers, a recorded human audit of a named sample and a recorded source-user separation; no run or freeze list cites `MemReal-Bench` as a source before its release and licence are dated facts; no model release threshold is a row | review | post-gate |
| Router ablation | benchmark programme record | the net increment of `Core + router` over `Zero-Mod Core` on the surface — the general-model probe first, each candidate general model its own arm, the base model selected from its result by a dated corpus action pinning its `RouterIdentity`; a trained-router arm only after the trained-model decision, itself a later dated action naming the evidence — with no safety or false-block regression; consequence: until the router capability record's dated corpus action records an accepted increment, the router is in no default pack on that surface | benchmark | post-gate |
| Router latency | benchmark programme record | the median per triggered call with assembly, route and generation broken out, measured against the pre-registered bound — neither input's figure is the bound; reported, not asserted | benchmark | post-gate |
| Abstention | benchmark programme record | agreement with a labelled abstention set against the pre-registered bound; the validator's `abstain`-with-empty-selection rule is the envelope record's row | benchmark | post-gate |
| SMR (standalone probe) | benchmark programme record | on the in-house SMR-style probe set under `.agents/specs/testing/eval-contract.md`, with `MemReal-Bench` an additional source only after its release and licence are dated facts; a standalone probe's number is never `H-Narrative` evidence — that adoption is the Stage 2B row under Track H (substitution rule 8) | benchmark | post-gate |
| M0 baseline and rendering lift | benchmark programme record | the deterministic frame's score on the probe set (`M0`, the control of every comparison) and the lift the three-part rendering adds over it, each reported against the pre-registered bound | benchmark | post-gate |
| Recall-Miss vs Realization-Failure split | benchmark programme record | every failure decomposed into a memory the frame never delivered and a memory delivered and not used, reported per arm — the split that chooses between router and rendering investment | benchmark | post-gate |
| Know→Use Gap | benchmark programme record | the distance between what the probe's gold answers establish the system knew and what the reply used, reported per arm against the pre-registered bound | benchmark | post-gate |
| Token bill per 1,000 turns | benchmark programme record | the effective tokens the routed path costs per thousand turns — assembly, route and generation — beside the deterministic path's, reported against the pre-registered bound; not an S12 cost row | benchmark | post-gate |

**Phase 1B — routing trajectory (owner `2026-12-02-routing-trajectory-data-sovereignty.md`; position Phase 1B).** Capture is an observer: with the grant or the consent absent no trajectory is written and the routed call proceeds unchanged.

| Row | Evidence | Class |
|---|---|---|
| Default off | no configuration installs a sink and the kernel holds no trajectory store before Phase 1B; the Phase 1A build has none — the kernel boundary record's exclusion-list row | review |
| Consent and grant both required | with capture enabled under an egress grant to the sink's destination class and a recorded consent, one trajectory per routed call carrying no stable id and no consumer identifier field; with either absent none is written and the routed pack is byte-identical to a captured run's | test |
| Isolation | two consumers' sinks are disjoint; no kernel path reads one consumer's sink on another's behalf; no cross-consumer format is defined | test |
| Retention and forgetting | an entry past its retention bound is purged; a forget intent names the sink in its cloud-copy receipt; a retained copy is named in a restore's replay report | drill |
| No read-back, no rank-time learning | no kernel read path, rank, Mod or frame item consults a trajectory; the kernel holds no weights and exposes no `learn` (grep) | review |
| Training is a separate decision | a training run on captured trajectories is a dated owner decision per consumer, recorded before the run; a model trained on one consumer's trajectories is not served to another without that consumer's recorded consent | review |

**Post-gate lifecycle evaluation (owner `2026-12-02-gated-knowledge-lifecycle-after-s5.md`; position post-gate).** Its metric table stands unchanged — cost per accepted task, Recall and MRR, Section Recall, drift precision, write-gate and catch-up latency, rebuild, rank invariance, old-client bytes, restore, and the reported rows. This record adds one line to it: none of those metrics is a Stage 1 gate, and none of Stage 1's is an S12 metric. The router benchmark is a separate instrument and none of its rows — SMR included — is an S12 metric.

**Substitution rules.**

1. Track U evidence never substitutes for `H-Factory`: correctness is not utility.
2. `H-Factory` evidence never substitutes for `H-Game` or `H-Narrative`: utility on the first consumer is not transfer.
3. The synthetic consumer's pass never substitutes for a slice: composability is not transfer (`2026-12-02-generic-core-and-consumer-boundary.md`).
4. Stage 1 evidence never substitutes for S12 evidence: decision quality is not cost, recall or restore.
5. A pre-gate row cannot be waived by a post-gate pass, and no Phase 1B or Stage 2 row runs before the gate's Branch B.
6. A `reported` metric is published without blocking; a `mandatory` one blocks its stage or the release (the gated lifecycle's classes).
7. A row's evidence is reused only with its original scope and an applicability reason; a later HEAD does not force a rerun of an unaffected row.
8. A router benchmark result never substitutes for `H-Factory` or `H-Game`, and never crowns universality: it measures a component Stage 1 does not contain, on another surface and in another regime, and Track U says nothing about the router. It is not `H-Narrative` evidence before Stage 2B runs; Stage 2B may adopt SMR as its `H-Narrative` metric only inside its own hashed pre-registration and only after `MemReal-Bench`'s release and licence are recorded as dated facts (`2026-12-02-router-model-selection-and-benchmark-program.md`).

**Instruments.** Stage 1's instrument is the pre-registration document hashed by digest (benchmark record). S12's retrieval and cost rows use `.agents/specs/testing/eval-contract.md`. Track U is the kernel's own scoped suite with the U5 latency benchmark. Each Stage 2 slice has its own pre-registration. The router model-selection and benchmark programme is a fifth instrument — a standalone post-gate probe whose arms, probe source, generator, every arm's `RouterIdentity`, budgets, thresholds and minimum sample are hashed before any router is built, on an in-house SMR-style probe set, with `MemReal-Bench` an additional source only after its release and licence are dated facts (`2026-12-02-router-model-selection-and-benchmark-program.md`). No row runs the whole suite locally; CI owns the suite.

**Recovered-input rows this matrix does not adopt.** The earlier design's five-level acceptance is not a structure in the revised draft: levels 1–4 — silhouette, counterfactual suppression, predictive validity G0–G3, per-dimension ablation — are psychological-Mod validation that belongs to a Mod's own ablation if a surface wants them, and none is a row here; the split-half reliability gate is the one piece the revised draft adopts, and it is Track M's. Level 5's seventeen journeys are adopted only as the pilot's scope candidate, pending owner confirmation (hardening record).

## Alternatives considered

- **One evaluation record that owns every metric.** One owner. Rejected (gated lifecycle record): one owner cannot serve two regimes; this record maps, it does not own.
- **Leave the new records' criteria outside any track.** Less bookkeeping. Rejected: a criterion no run executes is documentation, not acceptance.
- **Make Track U the gate.** Already defined. Rejected: correctness is not utility — the first recorded failure.
- **Reuse S12 recall numbers as the Stage 1 gate.** One instrument. Rejected: recall is not a decision.
- **Allow a pre-gate row to be deferred to post-gate when time is short.** Pragmatic. Rejected: a pre-gate row blocks Stage 1 from being meaningful; deferring it makes the gate's result unreadable.
- **Run the whole suite locally per row.** Thorough. Rejected: scoped evidence per change; the suite belongs to CI.
- **A threshold for `H-Game` or `H-Narrative` now.** Complete matrix. Rejected: no measurement exists; the definition precedes the slice, the threshold precedes the run.
- **Parity proven by review instead of a test.** Cheaper. Rejected: byte-identical frames across forms is a testable claim; a review cannot assert bytes.
- **Count a Stage 2A pass as a Stage 2B pass.** One transfer verdict. Rejected: the slices are independent and unmerged by decision.
- **Adopt the earlier design's five-level acceptance as rows.** Complete acceptance. Rejected: levels 1–4 are not decisions in the revised draft (coverage matrix X-05); the split-half gate is already Track M's.
- **Count the synthetic consumer as the Stage 2 pre-check.** Early transfer signal. Rejected: composability is not transfer; it is a pre-gate generic-core row and nothing more.
- **Give the Phase 1B and Stage 2 rows positions of "later".** Vague. Rejected: "later" without a position is the untracked deferral the lifecycle rules forbid; every row names Branch B, a stage or a slice.
- **Put the router in a Stage 1 arm, or read a router benchmark as `H-Factory` evidence.** Measured with the kernel. Rejected: the router is a component Stage 1 does not contain, it thickens the layer under test, and a dialogue-memory benchmark is another surface and regime; a router result never substitutes and never crowns universality (`2026-12-02-router-model-selection-and-benchmark-program.md`).
- **Make the trigger rate a gate, or adopt the inputs' model release thresholds as rows.** Enforceable; ready-made. Rejected: the 70–85% share has no source and moves with the probe and the surface, so the rate is reported (`2026-12-02-dual-speed-recall-orchestration.md`); a model's release criteria are the training track's, not product acceptance (`2026-12-02-router-model-selection-and-benchmark-program.md`).
- **Read a standalone router probe as the narrative slice's `H-Narrative`.** Reuse a run. Rejected: the slice adopts SMR only inside its own hashed pre-registration; a standalone number is not the slice's fixture, tax or evidence.

## Acceptance criteria

- Every row in the matrix names an owner record, an evidence class and a gate position; a row missing any one is listed as unresolved in the manifest, not silently kept.
- Every owner record's acceptance criteria appear here once, and no criterion appears under two owners.
- The Stage 1 run produces the Track U report, the synthetic-consumer report and the `H-Factory` report as separate documents, each citing the matrix rows it satisfies.
- No tracked text claims a row passed at a position it does not run at; no Phase 1B, Stage 2 or Phase 2 row is cited as a Stage 1 prerequisite.
- The S12 metric table carries the one added line and no Stage 1 metric.
- Pre-gate rows of class `review` name the grep or static check that satisfies them.
- The substitution rules appear in this record and are cited by the benchmark record's interpretation section.
- No row appears under two owners and no row carries two classes or two positions: the Stage 2 streaming-admission test and the Track U re-run each have one row, under Stage 2; U5 byte parity, U5 latency and the slice-channel U5 latency are three rows, the latency ones `benchmark`; the consumption table's `Batch` fallback and `Peer` refusal are separate `post-gate` rows beside the pre-gate capability degrades; and the two `DistillationMod` rows keep their positions in the Position column — in-process and pre-gate, loaded and post-gate. A rule two records state has one row, and the other record cites it.
- The router programme's rows sit once — the ablation, the structural tests, the reported rows, abstention and the standalone SMR probe each under one owner — at post-gate or Phase 1B, never at a Stage 1 position; the Stage 2B adoption of SMR as `H-Narrative` is the transfer record's row under Track H; no router row is an S12 metric, and no model release threshold is a row.

## Risks

- **The matrix duplicates criteria that also live in their owner records.** Kept: the matrix is the index and the owner records are the definitions; a criterion changes in its owner and the row is updated in the same change.
- **Review-class rows are weaker than tests.** Mitigation: each names the identifiers it searches; a review row that could be a test is converted when the mechanism ships.
- **Twenty-one owners make the matrix long.** Mitigation: a new record adds its rows in the same change or its criteria are not acceptance.
- **Recovered-input rows may be mistaken for adopted ones.** Mitigation: they are listed apart, with the one adopted piece named and its owner.
- **Stage 2A and 2B rows have no thresholds.** Kept: definitions precede the slice, thresholds precede the run; both are dated corpus actions.
