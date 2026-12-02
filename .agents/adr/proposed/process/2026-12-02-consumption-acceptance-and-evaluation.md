# ADR: Consumption acceptance is one matrix — every row has one owner, one evidence class and one gate position — and no evidence substitutes for another

Status: proposed — Track U, `H-Factory`, Track M and the S12 lifecycle evaluation each have an owner, but no tracked matrix binds every production-side, consumption-side, Mod, generic-core, Phase 1B and Stage 2 acceptance row to one owner, one evidence class and one gate position; none of the post-gate rows can run before the gate; and three substitutions that are recorded failures stay easy
Date: 2026-12-02
Scope: The acceptance matrix for the generic core, Track U, production, batch, consumption, Mod lifecycle, the end-to-end loop, soft procedures, Host Profile, Track H, Track M, the Phase 1B mechanisms and the Stage 2 slices — each row's evidence, owner record, evidence class and gate position; the rules that keep one kind of evidence from substituting for another; the instruments; and the recovered-input rows this matrix does not adopt
Related: `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-soft-procedure-slot.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`, `2026-12-02-quarantined-restore-and-external-forgetting.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-stage-2-transfer-validation.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-11-27-spoke-knowledge-protocol-gaps.md`

## Problem

Acceptance evidence is scattered. The assembly record owns Track U, the benchmark record owns `H-Factory` and Track M, the gated lifecycle owns the S12 metrics, and each mechanism record carries its own criteria. Nothing says which of those criteria are gates and which are reports, which run before the Stage 1 gate and which cannot, or that the production, consumption, Mod, batch and generic-core records' criteria belong to a track at all.

Three substitutions are easy, and each one is a recorded failure: Track U passing read as utility on the first consumer's surface; that utility read as transfer; S12's recall numbers read as the Stage 1 gate. The benchmark record forbids the first two and the gated lifecycle the third. A matrix makes the prohibition structural.

The scope expansion adds records whose criteria have no track — production refusals and receipts, the consumer's read order and watermark use, Mod isolation, batch receipts, the anti-corruption grep, the synthetic consumer, the Phase 1B mechanisms, the Stage 2 slices, soft procedures. Without assignment they are "criteria" that no run executes.

## Proposal

**One matrix; every row has one owner, one evidence class and one gate position.** A row without all three is not acceptance; it is listed as unresolved in the manifest, never silently kept.

**Columns.** *Owner* — the record whose proposal the row verifies. *Class* — `test` (deterministic, in the suite, scoped to the change), `benchmark` (a Stage 1, Stage 2 or S12 run), `drill` (a restore), `review` (a grep-level or static check that names the identifiers it searches). *Position* — `pre-gate` (blocks Stage 1 from being meaningful), `gate` (the Stop-or-Go fork reads it), `post-gate` (S6–S12; blocks the release), `Phase 1B` (Branch B hardening), `Stage 2A`, `Stage 2B` (transfer slices), `Phase 2` (the long-context engine).

**The generic core (pre-gate; owner `2026-12-02-generic-core-and-consumer-boundary.md`).**

| Row | Evidence | Class |
|---|---|---|
| Anti-corruption | a grep over the kernel crates for the banned identifiers returns nothing; runs with Track U | review |
| Consumer-neutral allowlist | the assembly and kernel boundary records name `correlation_id`, not a consumer's identifier | review |
| Seam signatures | `RetrievalMod`, `Embedder`, `Reasoner`, `PolicyHook` carry no consumer verb (static check) | review |
| Synthetic second consumer | composes from the extension points alone; empty kernel diff; assembles, writes each family singly and as a batch, supersedes, revokes, feeds an outcome back, disposes of a halt and a conflict; reported as composability only | test |

**Track U — kernel correctness (pre-gate; owner `2026-12-02-mind-frame-deterministic-assembly.md`).**

| Row | Evidence | Class |
|---|---|---|
| U1 provenance and K/M/C fidelity | every packed item anchored and domain-labelled | test |
| U2 read-path non-contradiction | no suppressed item packed; every undecidable case flagged — each pointer case and one declared-key case, seeded as an admitted read-set fixture of two live rows with one key and different digests, not through the write gate | test |
| U3 retrieval-time revocation | zero leaks under the one-in-flight definition, including a Fact revoked mid-frame and revocation on the halted path | test |
| U4 reserve and overflow | halt with no `M2`; fitting rules byte-complete | test |
| U5 byte parity | byte-identical across two processes; a re-presented watermark answers the same frame or the revision-conflict code | test |
| U5 assembly latency | local p99 below 15 ms under the named conditions | benchmark |

**Production (pre-gate; owner `2026-12-02-knowledge-production-and-admission.md`, with the provenance and supersession records).**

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
| Ablation state recorded | a dated corpus action per surface; a rejected Mod absent from that surface's default pack | review | gate (Arm 3) |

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
| `H-Narrative` | definitions, thresholds and sample frozen in the slice's pre-registration; adoption-tax decision recorded even when none | benchmark | Stage 2B |

**Track M — Mod ablation (owner the benchmark record with the Mod lifecycle record; position per row).**

| Row | Evidence | Class | Position |
|---|---|---|---|
| `Delta_M` at least `tau_mod` on the named surface | the Arm 3 run | benchmark | gate |
| No safety or false-block regression | Arm 3 against Arm 2 | benchmark | gate |
| Split-half reliability for numeric-extraction Mods | cosine above 0.90 or MAE below 0.08 | benchmark | gate |
| `REJECTED_FOR_SURFACE` bars the default pack | pack contents after the run | review | post-gate |

**Phase 1B — egress (owner `2026-12-02-egress-policy-and-late-result-revocation.md`; position Phase 1B).**

| Row | Evidence | Class |
|---|---|---|
| Read without egress | a frame assembles in-process; any model call on the caller's behalf refused by name | test |
| Late result discarded | an older `egress_rev` is discarded before settlement; no content anywhere; counted with its reason | test |
| Revision moves on tightening only | a grant or policy tightening moves it; a loosening does not | test |
| Private datum refused for a cloud class | a frame whose shared rich prefix would carry a private datum is refused before any model call | test |
| Embedding request gated | an embedding request for a private datum is refused unless the embedding provider is an allowed model class | test |
| Audience absence | export, log and derived view answer the same absence | test |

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
| Empty kernel diff | over a slice's run; a needed change records a failed transfer | review | Stage 2A, Stage 2B |
| Track U re-run | U1–U4 and U5 byte parity on the slice's own fixtures | test | Stage 2A, Stage 2B |
| U5 latency on the slice channel | assembly p99 under the U5 conditions, re-measured on the slice as a component of the end-to-end figure; reported, not asserted | benchmark | Stage 2A, Stage 2B |
| Streaming admission, both halves | an unauthenticated `AutoAdmit` composition refused before any stream hit; an admitted one visible in the next frame after release re-verification | test | Stage 2A |
| Surface-only claim | neither slice cites the other; the synthetic consumer appears in neither | review | Stage 2A, Stage 2B |

**Post-gate lifecycle evaluation (owner `2026-12-02-gated-knowledge-lifecycle-after-s5.md`; position post-gate).** Its metric table stands unchanged — cost per accepted task, Recall and MRR, Section Recall, drift precision, write-gate and catch-up latency, rebuild, rank invariance, old-client bytes, restore, and the reported rows. This record adds one line to it: none of those metrics is a Stage 1 gate, and none of Stage 1's is an S12 metric.

**Substitution rules.**

1. Track U evidence never substitutes for `H-Factory`: correctness is not utility.
2. `H-Factory` evidence never substitutes for `H-Game` or `H-Narrative`: utility on the first consumer is not transfer.
3. The synthetic consumer's pass never substitutes for a slice: composability is not transfer (`2026-12-02-generic-core-and-consumer-boundary.md`).
4. Stage 1 evidence never substitutes for S12 evidence: decision quality is not cost, recall or restore.
5. A pre-gate row cannot be waived by a post-gate pass, and no Phase 1B or Stage 2 row runs before the gate's Branch B.
6. A `reported` metric is published without blocking; a `mandatory` one blocks its stage or the release (the gated lifecycle's classes).
7. A row's evidence is reused only with its original scope and an applicability reason; a later HEAD does not force a rerun of an unaffected row.

**Instruments.** Stage 1's instrument is the pre-registration document hashed by digest (benchmark record). S12's retrieval and cost rows use `.agents/specs/testing/eval-contract.md`. Track U is the kernel's own scoped suite with the U5 latency benchmark. Each Stage 2 slice has its own pre-registration. No row runs the whole suite locally; CI owns the suite.

**Recovered-input rows this matrix does not adopt.** The earlier design's five-level acceptance is not a 2.1.1 structure: levels 1–4 — silhouette, counterfactual suppression, predictive validity G0–G3, per-dimension ablation — are psychological-Mod validation that belongs to a Mod's own ablation if a surface wants them, and none is a row here; the split-half reliability gate is the one piece 2.1.1 adopts, and it is Track M's. Level 5's seventeen journeys are adopted only as the pilot's scope candidate, pending owner confirmation (hardening record).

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
- **Adopt the earlier design's five-level acceptance as rows.** Complete acceptance. Rejected: levels 1–4 are not 2.1.1 decisions (coverage matrix X-05); the split-half gate is already Track M's.
- **Count the synthetic consumer as the Stage 2 pre-check.** Early transfer signal. Rejected: composability is not transfer; it is a pre-gate generic-core row and nothing more.
- **Give the Phase 1B and Stage 2 rows positions of "later".** Vague. Rejected: "later" without a position is the untracked deferral the lifecycle rules forbid; every row names Branch B, a stage or a slice.

## Acceptance criteria

- Every row in the matrix names an owner record, an evidence class and a gate position; a row missing any one is listed as unresolved in the manifest, not silently kept.
- Every owner record's acceptance criteria appear here once, and no criterion appears under two owners.
- The Stage 1 run produces the Track U report, the synthetic-consumer report and the `H-Factory` report as separate documents, each citing the matrix rows it satisfies.
- No tracked text claims a row passed at a position it does not run at; no Phase 1B, Stage 2 or Phase 2 row is cited as a Stage 1 prerequisite.
- The S12 metric table carries the one added line and no Stage 1 metric.
- Pre-gate rows of class `review` name the grep or static check that satisfies them.
- The substitution rules appear in this record and are cited by the benchmark record's interpretation section.
- No row appears under two owners and no row carries two classes or two positions: the Stage 2 streaming-admission test and the Track U re-run each have one row, under Stage 2; U5 byte parity, U5 latency and the slice-channel U5 latency are three rows, the latency ones `benchmark`; the consumption table's `Batch` fallback and `Peer` refusal are separate `post-gate` rows beside the pre-gate capability degrades; and the two `DistillationMod` rows keep their positions in the Position column — in-process and pre-gate, loaded and post-gate.

## Risks

- **The matrix duplicates criteria that also live in their owner records.** Kept: the matrix is the index and the owner records are the definitions; a criterion changes in its owner and the row is updated in the same change.
- **Review-class rows are weaker than tests.** Mitigation: each names the identifiers it searches; a review row that could be a test is converted when the mechanism ships.
- **Thirteen owners make the matrix long.** Mitigation: a new record adds its rows in the same change or its criteria are not acceptance.
- **Recovered-input rows may be mistaken for adopted ones.** Mitigation: they are listed apart, with the one adopted piece named and its owner.
- **Stage 2A and 2B rows have no thresholds.** Kept: definitions precede the slice, thresholds precede the run; both are dated corpus actions.
