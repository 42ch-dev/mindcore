# ADR: Cross-layer consolidation (Stage 2 Memory → Knowledge and Cognition)

Status: implemented — `mindcore-spi`, `mindcore-runtime`, and `mindcore-cli` ship explicit-trigger `consolidate` (Memory → Knowledge / Cognition) under three-layer `mindcore-consolidate-v1` prompts, a closed Reasoner output schema, hybrid-vector clustering with lexical degrade, single write boundaries, top-level idempotency receipts, and zero cross-scope widening
Date: 2026-12-31
Class: architecture
Related: `2026-12-31-autonomous-memory-promotion-and-modular-prompts.md`, `../../../specs/architecture/facade.md`, `../../../specs/architecture/mind-model.md`, `../../../specs/applications/mindcore-cli.md`

## Problem

Stage 1 (`2026-12-31-autonomous-memory-promotion-and-modular-prompts.md`) made in-scope Memory intake autonomous but deliberately left cross-layer consolidation deferred (`OD-001`). That left four gaps:

1. **Convergent Memory had no sanctioned path to durable Knowledge or Cognition.** Hosts that wanted facts distilled from stable Memory records and beliefs synthesized over cited evidence had to orchestrate `knowledge_put` / `knowledge_supersede` / `cognition_append` themselves, duplicating prompt construction, citation validation, supersession discipline, and settlement policy.
2. **No cross-layer methodology or closed output contract.** Memory promotion prompts govern candidate-to-record decisions; they do not define how to distill one durable fact per entry, when to supersede a stale Knowledge entry, how to synthesize Cognition with evidence ids, or when to escalate instead of guessing.
3. **Naive grouping loses paraphrase convergence.** Reading records in recency order or lexical buckets causes duplicate distillations of paraphrased records and misses supersession candidates.
4. **Unbounded or bolted-on consolidation would weaken the kernel's boundaries.** Running consolidation implicitly on reads, letting a Reasoner name arbitrary entry ids, writing outside the existing single-writer paths, requiring a journal publisher or a boilerplate `PolicyHook`, or allowing cross-scope `promote_record` would each break the autonomy, read-purity, and safety invariants established by the earlier ADRs.

## Decision

MindCore adds an explicit-trigger `consolidate` workflow from Memory into Knowledge and Cognition, layered on top of the existing settlement, validation, and receipt boundaries.

### 1. Explicit-trigger-only `consolidate`

- `Mind::consolidate(&ConsolidateRequest)` is the only cross-layer consolidation entry point. `ConsolidateRequest { subject_id, context, max_records, target, idempotency_key }` names the subject whose live Memory records are consolidated, an optional context filter, a record bound (`1..=256`), a `ConsolidateTarget` (`knowledge`, `cognition`, or `both`), and a mandatory caller key.
- `ConsolidateReport { items, settled_knowledge_ids, superseded_knowledge_ids, settled_cognition_ids, escalations, has_more, replayed }` summarizes outcomes in reasoner order. Each `ConsolidateItemOutcome` is one of `KnowledgeDistilled`, `KnowledgeSuperseded`, `CognitionAppended`, `Escalated { escalation }`, or `NoChange`; `ConsolidateEscalation` carries a `rationale`, admitted `cited_ids`, and an optional `proposed_action`.
- Every read path — `recall`, `recall_context`, `search`, `assemble_mind_frame`, and `cognition_read` — remains strictly read-only. Nothing is consolidated on read, at capture, or on a timer.
- Live admission is required before any provider call: the snapshot transaction demands live `recall` coverage for the request's placement plus space-wide `knowledge_read` and `knowledge_write` grants, refusing before any embedder or Reasoner call; each settlement leg re-admits inside its public write boundary. No operation widens scope: consolidation operates solely within the request's subject and Mind (`OD-004` preserved; automatic cross-scope `promote_record` remains forbidden).

### 2. Three-layer modular prompt architecture (`mindcore-consolidate-v1`)

`compose_consolidate_prompt(lens, extensions)` reuses the same layer composer as `absorb` and `deliberate`:

- **Layer 1 (`PromptLayer::BaseContract`)** — immutable `CONSOLIDATE_BASE_CONTRACT`: methodology id (`CONSOLIDATE_METHODOLOGY = "mindcore-consolidate-v1"`), closed JSON reply shape, citation rules (admitted live ids only; never invented, spec, or carrier ids), fixed identifiers/revisions/provenance, strict in-scope invariant, and the precedence statement that Layer 3 may specialize but never weaken Layer 1.
- **Layer 2 (`PromptLayer::ProductMethodology`)** — four built-in modules under the reserved `mindcore.` prefix from `builtin_consolidate_modules()`, in deterministic order: distillation and supersession discipline, Cognition synthesis criteria, atomicity and non-duplication, and escalation criteria. Each module is scoped to `CognitiveTaskKind::Consolidate`.
- **Layer 3 (`PromptLayer::HostExtension`)** — validated caller-supplied `PromptExtension` / `PromptModule` entries (via `MindProviders::prompt_extensions`) and backward-compatible `DomainLens` guidance. The existing fail-closed validation (empty fields, reserved `mindcore.` prefix, duplicate ids) is unchanged.

### 3. Closed Reasoner output schema

The Reasoner replies with `{ "items": [ ... ] }` of 1..=32 items, each strictly one of:

- `distill_knowledge`: non-empty `canonical_name` and `summary`, `entry_type` exactly `"fact"`, `cited_record_ids` with at least one admitted live subject Memory record id, and optional `supersedes_entry_id` naming an admitted live non-spec, non-carrier Knowledge entry. The workflow stamps a deterministic `entry_id` (`ke_consolidate_<hash>` over space, subject, caller key, and item index), `status: "confirmed"`, a `memory:<first_cited_record_id>` `source_anchor`, and `extensions.mindcore.consolidated_from_record_ids` / `consolidation_methodology` / `consolidation_key`. The Reasoner never supplies an entry id.
- `append_cognition`: a complete `record` carrying `record_id` and a `basis.evidence` array whose ids exactly equal non-empty `cited_ids` (admitted live Memory record or Knowledge entry ids), and a record that passes `validate_cognition_record`. Reasoner-provided fields are preserved.
- `escalate`: non-empty `rationale` and admitted `cited_ids`; settles nothing.
- `no_change`: nothing durable remains.

Unknown actions, extra properties, missing required fields, target-mismatched actions (`distill_knowledge` under `target: cognition`; `append_cognition` under `target: knowledge`), unreadable or hallucinated citations, and invalid cognition records fail the whole reply closed with zero proposals and zero writes. `DomainLens::validate_proposal` receives `ProposalDraft::Consolidate` for every item; `PolicyHook::evaluate_settlement` receives `SettlementDraft::ConsolidateKnowledge` / `ConsolidateCognition` for write-producing items. With a `Reasoner` installed and `policy_hook: None`, `BoundedAutoPolicy` settles validated items; `HumanReviewPolicy` converts each write-producing item into a structured `Escalated` outcome with `proposed_action` and writes nothing; `PolicyDecision::Reject` returns `PolicyRejected` with zero writes. `escalate` and `no_change` already carry no write and are not policy-held.

### 4. ACL-first snapshot and hybrid-vector clustering with lexical degrade

- `WorkflowBinding::consolidate_snapshot` reads, on one transaction, live `recall` coverage for the request's placement plus space-wide `knowledge_read` and `knowledge_write` admission before any provider call, then a bounded live subject Memory page (one extra record past `max_records` to compute `has_more`), live non-spec, non-carrier Knowledge entries, the carrier's current-view cognition records, the derived `MindState` summary when present, and the carrier revision. `WorkflowBinding::consolidate_vectors` returns stored record vectors for the same page under a supplied `EmbeddingIdentity` and expected page facts; a moved page refuses `RevisionConflict`. Both methods have refusing defaults (`CapabilityPortMissing`) and are not gated behind the `deliberation` Cargo feature.
- With an `Embedder` that reports a serving identity, record texts are embedded outside any transaction and stored `memory_embedding_vectors` rows are read in a separate transaction, preferring stored vectors and falling back to fresh vectors from the same call per row. Records are grouped by greedy cosine clustering against cluster representatives. Without an embedder, without a serving identity, or on `EmbeddingsUnavailable`, grouping degrades to lexical token-overlap clustering; both paths assign every record to exactly one cluster deterministically.
- `user_payload` carries the clusters (each with `cluster_id`, `record_ids`, and each record's verbatim live text and revision), the live Knowledge summaries and revisions, current cognition, derived `MindState`, and the request's `subject_id`, `context`, `target`, and `max_records`.
- `SpiMindWorkflows::consolidate` validates and returns a `ConsolidatePlan` carrying the snapshot's `carrier_revision` without writing storage.

### 5. Single write boundaries and settlement guards

- `Mind::consolidate` settles each validated proposal sequentially through the existing public write boundaries only: `Mind::knowledge_put` for a distilled entry, `Mind::knowledge_supersede` for a named stale entry after its successor is committed, and `Mind::cognition_append` under an `expected_carrier_revision` compare-and-swap. No private bypass exists: Write Lint, live-citation checks, live-admission checks, idempotency, and per-write receipts stay inside those public boundaries, and the public `knowledge_put` / `knowledge_supersede` exclusive-`ReadWrite` guards are unchanged.
- The first cognition append uses the snapshot's `carrier_revision` carried through `ConsolidatePlan` as `expected_carrier_revision` (never re-read after the Reasoner); each subsequent append uses the revision the prior append returned. A stale revision refuses with zero further writes.
- Each settlement write uses a deterministic per-item key derived from the caller's key, item index, and leg (`knowledge_put`, `knowledge_supersede`, `cognition_append`); a key that would exceed the caller-key domain is replaced by a hashed key over the same identity. The items settle one after another in separate transactions; the plan is never one `BEGIN IMMEDIATE` transaction.
- `Mind::consolidate` applies a target-specific pre-provider write-mode guard: `ReadOnly` refuses `READ_ONLY_SECONDARY` for every target (`Knowledge`, `Cognition`, `Both`) before any provider call; without a bound journal publisher, `SharedSqlite` admits `ConsolidateTarget::Cognition` (matching `cognition_append`) and refuses `READ_ONLY_SECONDARY` for `Knowledge` and `Both` before any provider call (matching `knowledge_put`/`knowledge_supersede`), while `ReadWrite` admits all targets; with a bound publisher, only exclusive `ReadWrite` is permitted.
- A failure in a settlement leg returns that leg's refusal without reporting success and before the top-level receipt is written. If an earlier leg already committed, a same-key retry whose Reasoner output matches replays that committed leg cleanly (no duplicate writes), while a changed Reasoner output fails closed with `IDEMPOTENCY_CONFLICT` (no data corruption; a new key is required).

### 6. Top-level idempotency receipt

- Before any provider call, `Mind::consolidate` probes `memory_receipts` under operation `mindcore.consolidate`, the caller's key, and a JCS SHA-256 digest of `{space_id, subject_id, context, max_records, target}`. A matching committed receipt replays the recorded `ConsolidateReport` with `replayed: true` and zero provider calls and zero writes. The same key over a different digest refuses `IDEMPOTENCY_CONFLICT`.
- Only after all proposals settle is the full report recorded as a committed receipt under that operation and key. A receipt write failure refuses without claiming success; an uncertain commit answers `OUTCOME_UNCERTAIN`.

### 7. Surfaces and falsifier

- `mindcore-runtime` re-exports `ConsolidateRequest`, `ConsolidateTarget`, `ConsolidateReport`, `ConsolidateItemOutcome`, `ConsolidateEscalation`, `CONSOLIDATE_METHODOLOGY`, `builtin_consolidate_modules`, and `compose_consolidate_prompt` under the `spoke` feature.
- `mindcore-cli` adds the capability-gated `consolidate` subcommand and `mind_consolidate` MCP tool, advertised and callable only when a `Reasoner` is installed; the default binary hides both and refuses them (`CAPABILITY_UNAVAILABLE` / `Unknown tool`). Arguments: `--subject` / `subject`, optional `--context` / `context`, optional `--max-records` / `max_records` (default `32`, range `1..=256`), optional `--target` / `target` (`knowledge`, `cognition`, `both`; default `both`), and a mandatory `--idempotency-key` / `idempotency_key`. The report shape matches `ConsolidateReport`.
- A deterministic concept-space falsifier lives in `fixtures/consolidation-eval/` (`mindcore-consolidation-eval-v1`) and `crates/mindcore-consumer-tests/tests/cross_layer_consolidation.rs`, covering autonomous distillation, supersession and cognition append, Layer 3 composition, `HumanReviewPolicy`, structured escalation, policy rejection, hallucinated citations, Write Lint failure, replay and conflict, revoked grants, `ReadOnly`, pure reads, lexical degrade, record bounds, and target restrictions.

## Alternatives considered

- **Consolidate automatically during `recall` / `recall_context` / frame assembly.** Rejected: read purity is a hard invariant; consolidation invokes a provider and writes rows. Explicit trigger keeps reads deterministic and side-effect free.
- **Extend `absorb` with cross-layer actions.** Rejected: `absorb` is a candidate-to-Memory workflow with its own pending/review lifecycle. Merging cross-layer writes into it would blur the Stage 1 boundary and complicate candidate settlement semantics.
- **Let the Reasoner return complete `KnowledgeEntry` objects including ids.** Rejected: identifiers, revisions, provenance, and status are kernel-owned; accepting caller-side ids would allow collisions, fabricated provenance, and supersession of unrelated entries. Stamping deterministic identity from the request key and item index keeps writes idempotent and auditable.
- **One flat prompt or one monolithic built-in module.** Rejected (`OD-005`): the three-layer split keeps immutable schema/citation/provenance invariants separate from MindCore methodology and host extensions, and allows Layer 3 specialization without weakening Layer 1.
- **Recency-only or lexical-only clustering.** Rejected: zero-overlap paraphrase duplicates would be split into separate clusters. Hybrid vector clustering with lexical degrade keeps embedder-free and unavailable-embedding hosts functional while improving convergence when vectors exist.
- **Settle all items in one storage transaction or require a journal publisher.** Rejected: each write boundary already owns its transaction, validation, and receipt; consolidation must not reopen a single multi-write transaction or require `--journal-dir` boilerplate. Per-item deterministic keys make a retry after a mid-plan failure idempotent.
- **Skip a top-level receipt and rely only on per-item keys.** Rejected: a replay must return the complete `ConsolidateReport` with zero provider calls; without the top-level receipt a replay would re-invoke the Reasoner.
- **Allow cross-scope promotion as part of consolidation.** Rejected (`OD-004`): scope elevation remains an explicit caller action on an exclusive `ReadWrite` handle.

## Consequences

- **Durable cross-layer promotion stays explicit and bounded.** Hosts install a `Reasoner` (and optionally an `Embedder`) and call `Mind::consolidate` or the CLI/MCP surface; no `PolicyHook` or journal directory is required for default autonomous consolidation, while `HumanReviewPolicy` holds every write-producing item as `Escalated` with zero writes.
- **Read paths remain pure.** Consolidation never runs on `recall`, `recall_context`, `search`, `assemble_mind_frame`, or `cognition_read`.
- **Retry semantics are per-item idempotent, not one atomic transaction across a plan.** A failure after some items settle leaves earlier writes committed with their per-item receipts, and the top-level receipt is recorded only after the whole plan settles. A same-key retry invokes the Reasoner again but replays a committed cognition or supersede leg cleanly when the output matches (no duplicate writes); if the Reasoner output changed, the retry fails closed with `IDEMPOTENCY_CONFLICT` rather than corrupting state, so a host that wants the changed plan uses a fresh key.
- **Write-mode admission mirrors the public boundaries per target.** `ReadOnly` refuses every consolidation, publisher-less `SharedSqlite` admits only `Cognition`, publisher-less `ReadWrite` admits all targets, and a bound journal publisher keeps the exclusive `ReadWrite` requirement.
- **Policy-held reports replay as recorded outcomes.** Once a held report's top-level receipt is committed, repeating the same key returns the same escalations without re-invoking the Reasoner; a fresh key is how a host later retries under changed policy.
- **Health of the vector channel affects clustering only, not availability.** Missing embedders, absent serving identities, and `EmbeddingsUnavailable` all degrade to lexical clustering, while absent or unavailable stored vectors fall back to fresh vectors from the same call; ACL admission always precedes any snapshot or vector read.
- **Evaluation gap stays explicit.** The deterministic fixture falsifies the structural contract — closed schema, citation validation, supersession, policy hold, idempotency replay, grant/read-mode refusals, lexical degrade, and prompt layering — over synthetic concept vectors. Real-LLM reasoning quality and real-stream consolidation baselines remain unverified at this layer and need downstream evaluation before production accuracy claims.
