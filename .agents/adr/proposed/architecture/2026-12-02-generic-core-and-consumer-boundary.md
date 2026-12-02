# ADR: The core speaks no consumer's language — consumer-neutral Layer A and B primitives, an anti-corruption rule, and a second synthetic consumer that conforms without a core change

Status: proposed — the first consumer's vocabulary has already reached the edge of the core (an allowlisted `host_ext` key named after its work orders; its mechanisms named in a core record's exclusion list), no record fixes the neutral vocabulary or the rule that keeps consumer verbs out, and the synthetic second consumer does not exist; Stage 2A and Stage 2B remain the real transfer tests
Date: 2026-12-02
Scope: The consumer-neutral vocabulary and primitives Layers A and B speak; the rule that no consumer's verb enters a core signature, data model, allowlist, flag, refusal code or algorithm, and how it is enforced; the core-facing generic-to-consumer mapping table this record owns and every Host Profile cites; the extension points a consumer composes through; and the synthetic second consumer that proves composability before the gate without being read as transfer
Related: `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`, `2026-12-02-quarantined-restore-and-external-forgetting.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-stage-2-transfer-validation.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-11-25-create-default-grant-set.md`, `2026-11-25-three-delivery-forms.md`, `2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-routing-trajectory-data-sovereignty.md`, `2026-12-02-dual-speed-recall-orchestration.md`, `2026-12-02-action-oriented-evidence-rendering.md`

## Problem

The product is a generic mind core. The first consumer — the factory — is also the Stage 1 validation surface, which makes it the surface every Phase 1A record is written against. That is the risk: a core written in its first consumer's words is that consumer's product with a generic name. The product direction's own lineage records the failure — the first consumer's governance rules written into the universal layer, judged a fatal architectural deviation — and the answer was the three-layer split. The split moves *mechanisms* into Layer C. It does not fix the *vocabulary* Layers A and B speak.

The leak started at the edge: the initial Phase 1A draft of the assembly record named its `host_ext` allowlist's non-decision key `workorder_id`, and this record replaces it with `correlation_id`. The initial kernel boundary draft's exclusion list and disposition sentence named the first consumer's mechanisms; that record now cites the Profile and hardening records for them. None of these is a mechanism inside the core; each is a word, and a word in a signature or an allowlist is how a consumer's model enters a core.

Nothing defines the generic concepts a consumer maps onto — what the core calls an outcome, an approval, a settlement, an admission, a state update — so each Profile invents its own bridge, and the core grows a branch per consumer the first time two bridges disagree.

And the transfer claim has one kind of test: Stage 2A and 2B, both after the gate, both on real surfaces. Nothing cheap proves before then that a second consumer can compose the core without changing it.

## Proposal

**Layers A and B speak a closed, consumer-neutral vocabulary.** The rows below are the only words a Layer A or Layer B signature, data model, allowlist, flag, refusal code or algorithm may use for the concepts a consumer cares about. Each names the primitive it denotes.

| Generic concept | Core primitive | What the core does | What it never does |
|---|---|---|---|
| Frame | `MindFrame`, `completeness_flags`, `watermark` | returns structure; refuses by name | render text for a model; decide |
| Halt | `overflow_halt`, `conflict_pending` | detects and stops; names the ids and the budget gap | resolve; dispose |
| Outcome | an attributed Memory record (an episode) through `capture` and `review` | stores it with a receipt | classify it; read it at rank time |
| Settlement key | the boundary's idempotency key — `(principal_id, request_id)` for a document write, the memory idempotency key | answers a replay from the record | define finality or reversal |
| Approval | a `rule.waivable` section waived by the host, Phase 1B, host-side; the core stores nothing | loads the rule whole | store, grant or check an approval |
| Admission | two shapes — direct through the gate; candidate then review | admits under live grants before any read | choose a shape per asset class |
| State update | an explicit `now` and `watermark` per call | answers the same frame for the same watermark, or refuses | pin, freeze or stream |
| Correlation | the `host_ext` allowlist: `correlation_id`, `timestamp` | records the keys; reads no value for a decision | interpret a consumer's identifier |
| Capability | `Reasoner`, `Embedder`, `Batch` present or absent | degrades explicitly — a channel readiness flag; a sequential batch mode | know a deployment |
| Egress | an egress grant and `egress_rev` (Phase 1B) | compares a revision at settlement and release | know a provider |
| Forgetting | a marker plus the external list entry (Phase 1B) | hides as absent; refuses a quarantined instance | delete |
| Routing hint | `DomainLens::describe(CognitiveTaskKind::Route)` returning `LensOutput` text (post-gate) | places host-authored text in the fixed routing prompt skeleton | store, interpret or branch on a hint |
| Routing intent | `ActiveRecallDecision.intent` carried back on a `RoutedPack` (post-gate) | returns model text about the turn to the caller | record, store or act on it |

**A verdict is not a core concept.** The core returns a frame; a consumer decides. No Layer A or Layer B type, field, flag or function carries the word decision for a verdict. The write entry's "decision point" — the one atomic step that decides a related-document batch — is the store's delivered publication term and stays; it decides whether heads move, never what anything means.

**Routing intent is not a verdict.** A route's `intent` is model text about the turn, handed back to the consumer on the `RoutedPack`; the kernel records no judgement from it, no write path accepts it, and a consumer decides what to do with it as it does with a frame (`2026-12-02-active-recall-router-capability.md`, `2026-12-02-write-path-delta-sensor.md`). **A routing hint is host text through the lens.** `CognitiveTaskKind` gains a `Route` variant and the host's `DomainLens::describe(Route)` returns text fragments only; the lens never replaces the prompt skeleton, the schema, the validator or authorization (`2026-12-02-recall-envelope-short-id-validation.md`).

**No consumer identifier or LoRA key enters Layer A or B.** No `domain_id`, `DomainLensHeader`, `routing_hints` field, `profile_id` or per-consumer LoRA routing key appears in a signature, data model, allowlist, flag, refusal code or algorithm. A router is named by the consumer-neutral `RouterIdentity` — `provider_id`, `model_id`, `model_version`, `contract_digest` — which the kernel reads to record and compare, never to branch on. Which model or LoRA adapter serves a consumer is host serving configuration, outside the core (`2026-12-02-active-recall-router-capability.md`).

**The anti-corruption rule.** No consumer's verb enters a Layer A or Layer B signature, data model, allowlist, flag, refusal code or algorithm. The first consumer's verbs are the test case: work order, `MERGED_ACCEPTED`, `HUMAN_ACCEPTED`, `ACCEPTANCE_REVOKED`, `ROLLED_BACK`, `acceptance_settlement_id`, `WAITING_HUMAN`, `OUTCOME_UNKNOWN`, the action guard, `state_pin`, the terminal ledger, and CI, merge and rollback in their settlement-evidence sense. A consumer's layer-model nouns are banned by the same rule and this record owns the list: `OpenLoop`, `RelationState`, `storyworld`, `relationship.*`, `L4 Delta` and `nexus` belong to a Host Profile's content and reach the core, if at all, as ordinary anchored records and host-named groups — never as a field, a key, a tier or an algorithm (`2026-12-02-recall-envelope-short-id-validation.md`). They appear only in that consumer's Host Profile record, the benchmark record that validates on it, the hardening record that owns its Phase 1B mechanisms, and the host shell. A core-level record names a consumer only as "the first consumer" or by citing the Profile record; the bare consumer name is banned with its verbs. The mapping table below is the one exception inside this record — it is the bridge itself, and it is consumer vocabulary by purpose.

**Enforcement.** A grep over the kernel crates — `mindcore-base`, `mindcore-spi`, `mindcore-runtime`, `mindcore-sqlite`, `mindcore-knowledge`, `mindcore-spoke`, `mindcore-binding`, `mindcore-daemon` — for the banned identifiers returns nothing, and runs with Track U. The two words with delivered generic uses — `merge` as a Git merge, `rollback` as a transaction rollback — are a review check in their settlement-evidence sense, with the benchmark and Profile records as the only places that sense may appear. The same grep, case-insensitive, covers the bare consumer name — `factory` outside the metric name `H-Factory` — and `work order`, `work-order` and `workorder`, over the body of every core-level record (all proposed records except the Host Profile, hardening, benchmark and generic-core records) and over the acceptance matrix, which names surfaces and metrics but no consumer's verb.

**What changes now.** The `host_ext` allowlist's non-decision key is `correlation_id`, not `workorder_id`; the first consumer passes its work-order id as the correlation id. The assembly and kernel boundary records carry the change (`2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`), and their disposition sentences cite the Profile record instead of naming a consumer's disposition.

**The mapping has one home: this table.** It is the core-facing mapping — generic concept to each consumer's spelling — and this record owns it; each Host Profile owns its consumer's values and policy over it and cites the table rather than restating it (`2026-12-02-host-profile-contract.md`). No other record carries a second copy of the bridge.

| Generic | First consumer | Game NPC (Stage 2A) | Narrative (Stage 2B) |
|---|---|---|---|
| Verdict from a frame | a first verdict on a work order | a line of dialogue or an action | the next beat |
| Outcome | a terminal state of a work order | the session's record of an interaction | a chapter's finalization |
| Approval | `WAITING_HUMAN`; a single waiver | the engine's safe line | the author's confirmation |
| Policy | autonomy level 0–2 with the guard's checks | engine-state grounding | author disclosure pacing |
| Settlement | the single-reversal ledger and its settlement id | the session record | the chapter record |
| Admission | `ManualGate` for habits (the delivered Memory review); `ManualGate` for specs from Phase 1B, a host-staged composition over the direct document gate — Knowledge is direct through the gate in Phase 1A | `AutoAdmit` for in-session memory | `ManualGate` for settings |
| State update | `PinnedSnapshot` inside a work order | `ContinuousStream` | timeline versioning |

The first consumer's column is this record's only consumer vocabulary, and it is a mapping, not a mechanism: the policy is the Profile record's (`2026-12-02-host-profile-contract.md`) and the mechanism is the hardening record's (`2026-12-02-production-hardening-and-data-control.md`).

**Generic extension points.** A consumer composes the core through exactly these and nothing else:

1. the frame operation — `assemble_mind_frame` on `MindWorkflows` and the facade; the binding and the tool after the gate;
2. the four write boundaries with their receipts, singly or as a batch (`2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-batch-production-and-capability-degrade.md`);
3. the lifecycle operations — supersede, revoke, tombstone — through the same boundaries;
4. `host_ext` with its two allowlisted keys;
5. the `RetrievalMod` seam in Phase 1A, and the Mod slots after the gate (`2026-12-02-mod-lifecycle-and-data-sovereignty.md`);
6. the grants, `admin`-issued, and the egress grant in Phase 1B;
7. the capability inputs — `query_vec`, and an `Embedder` and `Reasoner` for `recall_context` only.
8. after the gate, the deep read — `route_recall`, a separate provider-backed operation over the frame's deterministic substrate with its `ActiveRecallRouter` capability input and a `DomainLens` over `CognitiveTaskKind::Route`; not a mode of `recall_context`, which stays unchanged (`2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`).

The core calls no consumer code except through the declared seams — the pure `RetrievalMod` and the delivered workflow capabilities `Embedder`, `Reasoner` and `PolicyHook` (`MindCapabilities`, `crates/mindcore-spi/src/lib.rs`) — and none of those carries a consumer verb in its signature. Everything else a consumer wants — a guard, a ledger, a human wait, a pin — is built in the host shell over these points, never added to the core.

After the gate the declared seams gain one: `ActiveRecallRouter`, a host-injected provider reachable only from `route_recall` and never from `assemble_mind_frame`, which takes no `MindCapabilities` (`2026-12-02-active-recall-router-capability.md`).

**The second synthetic consumer.** A minimal, synthetic second consumer is composed from the extension points alone — no kernel change, no new allowlist key, no new flag — and run against the Phase 1A kernel before the gate as a Track U companion. It must assemble a frame under its own correlation id; write one item of each family through the boundaries, singly and as a batch; supersede and revoke; feed an outcome back as an ordinary write and read it in a later frame's `M_delta`; dispose of a halt and a conflict in its own way with no core branch; and run the anti-corruption grep clean. Its result is reported as composability and never as transfer.

**Stage 2A and Stage 2B remain the real transfer tests.** The synthetic consumer proves the boundary holds; it says nothing about whether the five candidate invariants help a second consumer. That is measured only by the two slices, after Branch B, with their `H-` definitions frozen first (`2026-12-02-stage-2-transfer-validation.md`).

## Alternatives considered

- **Let the first consumer's vocabulary stand, because it is the only consumer.** Pragmatic. Rejected: the product is a generic core by the owner's constraint; a core in one consumer's words is that consumer's product, and the cost of removing words grows with every record written in them.
- **Fix the leak by review alone.** No tooling. Rejected: a review misses an allowlist key — it already did; the banned-identifier grep is mechanical and runs with Track U.
- **Rename the words, keep the assumptions in core prose.** Cheaper. Rejected: a renamed assumption is still an assumption; the vocabulary table fixes what each generic word means so that a consumer maps onto it instead of the core mapping onto the consumer.
- **A `Consumer` trait the core calls.** Typed extension. Rejected: a trait the core invokes is a core branch per consumer; the extension points are operations and data, and the only callbacks are the declared seams.
- **A `HostProfile` contract interface in `mindcore-spi`.** The earlier design's layout. Rejected as a kernel trait: it would put every consumer's policy shape into the core's contract crate; the Profile stays host-side, and the recovered idea is kept only as the mapping table above.
- **A `DomainLensHeader { domain_id, routing_hints }` request field, a `profile_id` capability key or a LoRA key keyed on a profile (the router inputs).** Self-describing; version pinning by profile. Rejected: a consumer identifier the capability layer reads is a Profile switch by data — the same leak as the interface above; hints ride the lens seam and a provider is named by `RouterIdentity` (`2026-12-02-recall-envelope-short-id-validation.md`).
- **A consumer-to-generic registry in core data.** Lookups at runtime. Rejected: a registry is a core data model carrying consumer verbs, which is the leak in a table.
- **Allow `workorder_id` in the allowlist as "just a correlation key".** Already written. Rejected: the key's name is the consumer's model; `correlation_id` carries the same value and names no consumer.
- **Make the second consumer a real second surface before the gate.** Stronger evidence. Rejected: Stage 2A and 2B are after the gate by decision; a synthetic consumer proves the boundary now without thickening the layer under test.
- **Read the synthetic consumer's pass as transfer evidence.** Free claim. Rejected: composability is not utility — Track U's own lesson — and the transfer tests are the slices.
- **Ban the words `merge` and `rollback` mechanically.** Simpler grep. Rejected: both have delivered generic uses; their settlement-evidence sense is a review check with a named home.
- **Keep the first consumer's mechanisms in the core exclusion list by name.** Greppable. Rejected: the exclusion list names what the core must not contain in consumer-neutral terms, and the anti-corruption grep covers the verbs.

## Acceptance criteria

- A grep over the kernel crates for the banned identifiers returns nothing, and runs with Track U before the gate.
- The assembly and kernel boundary records name `correlation_id`, not `workorder_id`; no core-level record names a consumer, a consumer's disposition or a consumer's mechanism except as "the first consumer", by citing the Profile or hardening record, or in this record's mapping table; the grep for the bare consumer name over the core-level drafts returns nothing outside `H-Factory`.
- Every generic concept a Profile maps has one row in the vocabulary table; the Profile record cites this table and adds no mapping row of its own.
- The synthetic second consumer is composed from the extension points alone, and the kernel diff between the build without it and the build with it is empty.
- The synthetic consumer's run assembles a frame under its own `correlation_id`, writes each family singly and as a batch, supersedes and revokes, feeds an outcome back and reads it in a later `M_delta`, and disposes of a halt and a conflict without a core change.
- The synthetic consumer's result is reported as composability; no tracked text claims transfer before Stage 2A and Stage 2B run.
- Every seam the core invokes — `RetrievalMod`, `Embedder`, `Reasoner`, `PolicyHook` — carries no consumer verb in its signature (static check).
- The seam-signature check also covers `ActiveRecallRouter` and the consumer-neutral `RouterIdentity` once the router lands: neither carries a consumer verb, a profile key or a LoRA key, and no Layer A or B signature, data model, allowlist, flag, refusal code or algorithm carries a `domain_id`, a `routing_hints` field or a profile key (static check and grep).
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner — at position pre-gate, except the router seam-signature row, which is post-gate.

## Risks

- **A generic vocabulary can be too abstract to use.** Mitigation: each word names one primitive and the Profile mapping is concrete; a word no consumer maps onto is removed.
- **The banned list is the first consumer's.** Mitigation: a new consumer adds its verbs to the grep in the same change as its Profile record.
- **The synthetic consumer may pass while the core is still shaped by its first consumer in ways the test does not exercise.** Stated: it proves composability, not transfer; Stage 2A and 2B are the real tests and are not replaced.
- **Review must judge the settlement-evidence sense of two common words.** Mitigation: the sense is named, and the benchmark and Profile records are the only places it may appear.
- **Consumer-neutral wording reads as vaguer than the concrete first-consumer wording it replaces.** Kept: precision about a consumer belongs in that consumer's Profile record, where it is exact.
