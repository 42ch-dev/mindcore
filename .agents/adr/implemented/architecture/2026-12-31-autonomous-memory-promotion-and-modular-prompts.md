# ADR: Autonomous Memory promotion boundary and modular Reasoner prompts

Status: implemented — `mindcore-spi`, `mindcore-runtime`, `mindcore-cli`, `mindcore-daemon` (served tools) and `mindcore-nshm` ship Stage 1 autonomous in-scope Memory promotion (`BoundedAutoPolicy` default, hybrid-vector `absorb`, pure-SQLite settlement, `absorb_pending` with cursor/escalation controls, and three-layer modular prompts), explicit-trigger consolidation, escalation listing/dismissal, and retention compaction with explicit human-review escape hatches
Date: 2026-12-31
Class: architecture
Related: `2026-11-20-spi-capability-boundary.md`, `2026-11-21-absorb-decision-log.md`, `2026-12-26-shared-sqlite-pure-review.md`, `../feature/2026-12-27-option2a-record-mutation.md`, `../feature/2026-12-28-unified-mindframe-and-kernel-read-model.md`, `../../../specs/architecture/facade.md`, `../../../specs/architecture/mind-model.md`

## Problem

Three gaps kept MindCore from serving as an autonomous embedded Memory kernel while preserving fail-closed safety guarantees:

1. **Absent-policy friction vs. unguarded automation.** Defaulting `policy_hook: None` to `RequireHumanReview` forced every embedding host to write a boilerplate `PolicyHook` just to settle routine in-scope Memory decisions, while an ad-hoc auto-settle bypass risked weakening citation, lens, grant, and CAS invariants.
2. **Lexical-only `absorb` blindness.** `absorb_snapshot` ranked candidate neighbors using lexical overlap alone. Older zero-overlap paraphrase duplicates fell off the bounded evidence page (`ABSORB_PAGE_ITEMS`), causing duplicate promotions instead of `drop`, `update`, or `escalate`.
3. **Publisher coupling and monolithic prompts.** `MemoryWorkflowBinding::review_candidate` and `MemoryWorkflowBinding::update_candidate` required an external journal publisher even on publisher-less handles that already support pure-SQLite `review` and record mutation. In addition, the `absorb` prompt was a single flat string with no separation between immutable contract invariants, built-in methodology guidance, and validated third-party extensions.

Without an explicit autonomy boundary matrix, future work could also blur automatic in-scope Memory promotion with cross-scope elevation (`promote_record`) or cross-layer consolidation into Knowledge and Cognition.

## Decision

MindCore adopts a staged autonomy model anchored by the six-stage boundary matrix and owner rulings `OD-001` through `OD-005` below.

### 1. Six-stage MindCore Autonomy Boundary Matrix

| Stage | External input | MindCore autonomous default | Preserved explicit escape hatch |
|---|---|---|---|
| **1. Capability & Governance** | Host installs `Embedder`, `Reasoner`, optional `PolicyHook`, optional `DomainLens`, `PromptExtension`s, and live SQLite grants | Enforces live grants, Write Lint, citation revalidation, CAS, receipts, and `ReadOnly` / publisher-bound access-mode guards on every operation | Host can omit any capability (`NoEmbeddings` / lexical degrade, absent `Reasoner` leaving fresh `absorb` candidates pending), revoke grants, or freeze a Mind |
| **2. Experience Intake** | Caller invokes `absorb` / `absorb_with_receipt` (or sweeps staged backlog with `absorb_pending`) carrying typed provenance | Validates Write Lint and typed provenance, stages the candidate, runs hybrid-vector neighborhood recall, and invokes the Reasoner outside any transaction | `capture` remains a pure deterministic stage-only primitive with zero Reasoner calls |
| **3. Candidate → Memory Promotion** | Reasoner returns a structured in-scope action over the admitted evidence page | With a `Reasoner` installed and `policy_hook: None`, `BoundedAutoPolicy` settles validated in-scope `promote`, `update`, `fragment`, and `drop` (`dismiss` alias) and holds `escalate` with a durable marker; publisher-less handles settle atomically in one SQLite transaction | Inject `HumanReviewPolicy` (or compatibility wrapper `DefaultPolicy`) to return `Pending` / `DeliberateOutcome::NeedsReview` without writing; invoke explicit `review` / `dismiss_candidate` on staged candidates |
| **4. Scope Elevation** | Caller explicitly invokes `promote_record` across placement scopes | **Forbidden automatically.** `absorb` operates strictly inside the candidate's own subject and placement scope and never emits or implies `promote_record` | Explicit caller-initiated `promote_record` on an exclusive `ReadWrite` publisher-bound handle under live grants |
| **5. Memory → Knowledge / Cognition Consolidation (Stage 2)** | Explicit caller-triggered `consolidate` over stable subject Memory records, and Cognition `deliberate` | `Mind::consolidate` (companion ADR `2026-12-31-cross-layer-consolidation.md`) settles validated Knowledge/Cognition proposals under `BoundedAutoPolicy` when a `Reasoner` is installed and `policy_hook` is `None`, with per-target `SharedSqlite`/`ReadWrite` admission; `deliberate` settles validated cognition proposals under the same default | Explicit `HumanReviewPolicy` holds write-producing consolidation items as `Escalated` and returns `DeliberateOutcome::NeedsReview` without writing; `knowledge_put`, `knowledge_put_carrier`, and `cognition_append` remain explicit gated writes |
| **6. Recall & Frame Assembly** | Caller invokes `recall`, `recall_context`, `search`, or `assemble_mind_frame` | Performs ACL-first admitted retrieval, hybrid lexical+vector ranking when a serving embedder identity is available, budget-bounded packing, and release revalidation | Explicit `search_with_vector`, `KnowledgeReadPlan` cursor/reserve overrides, and zero-embedder lexical-only mode |

### 2. Owner rulings (`OD-001`..`OD-005`)

- **`OD-001` (Staged roadmap).** Establish this Autonomy Boundary ADR alongside Stage 1 autonomous in-scope Memory promotion (`absorb`, `absorb_pending`, hybrid neighborhood, pure-SQLite settlement, modular prompts). Defer Stage 2 cross-layer `consolidate` (Memory → Knowledge / Cognition) and CLI/NSHM exposure of the new Stage 1 APIs to Wave 2. (Wave 2 and Wave 3 delivered both: consolidation is recorded in the companion ADR and surface exposure is declared in the parity matrix below.)
- **`OD-002` (Default settlement policy).** When a `Reasoner` is installed and `MindCapabilities::policy_hook` is `None`, `SpiMindWorkflows` defaults to `BoundedAutoPolicy` for **both** `absorb` and `deliberate` (orchestrator boundary ruling `2026-12-31`). `BoundedAutoPolicy` returns `PolicyDecision::AutoSettle` only after closed-schema parsing, citation revalidation, and `DomainLens::validate_proposal` checks pass, while storage writes continue to enforce live grants, CAS, and receipts. `HumanReviewPolicy` is the explicit opt-in that returns `PolicyDecision::RequireHumanReview`, leaving `absorb` candidates `Pending` and returning `DeliberateOutcome::NeedsReview` without writing while preserving `DomainLens`, citation revalidation, and CAS invariants. `DefaultPolicy` is retained as a compatibility wrapper delegating every call to `HumanReviewPolicy`.
- **`OD-003` (Primary autonomous intake).** `Mind::absorb` (and `absorb_with_receipt`) is the primary autonomous intake surface, complemented by `Mind::absorb_pending` for sweeping already-pending candidates. `Mind::capture` remains the pure deterministic stage-only primitive and `Mind::review` remains the explicit review escape hatch.
- **`OD-004` (Allowed in-scope actions).** `absorb` accepts strictly in-scope `promote | update | fragment | drop | escalate` (with `dismiss` accepted only as a legacy wire alias for `drop`). `promote` creates one record, `update` replaces one cited live record and dismisses the candidate, `fragment` splits a multi-fact candidate into two or more atomic anchored records, `drop` consumes noise or duplicates with a rationale, and `escalate` leaves the candidate pending with a structured escalation record. Automatic cross-scope `promote_record` is forbidden.
- **`OD-005` (Three-layer modular prompts).** `crates/mindcore-spi/src/prompts.rs` separates Reasoner prompts under `mindcore-memory-promote-v1` (and `mindcore-deliberate-v1` for `deliberate`) into three ordered authority layers:
  - **Layer 1 (`PromptLayer::BaseContract`)** — immutable contract skeleton carrying the methodology id, closed output grammar, citation rules, strict in-scope invariant, and explicit layer-precedence statement.
  - **Layer 2 (`PromptLayer::ProductMethodology`)** — built-in deterministic MindCore methodology modules for `absorb` under the reserved `mindcore.` prefix (`builtin_absorb_modules`): three-layer state discipline, semantic deduplication and contradiction handling, atomicity and fragmentation, salience and noise filtering, and escalation criteria. (`deliberate` currently ships an empty Layer 2 module list.)
  - **Layer 3 (`PromptLayer::HostExtension`)** — validated caller-supplied `PromptModule` / `PromptExtension` entries carried on `MindCapabilities::prompt_extensions` (and `MindProviders::prompt_extensions` via `with_prompt_extension` / `with_prompt_extensions`), rendered beneath a precedence banner alongside backward-compatible `DomainLens` guidance (`## Domain guidance`). Validation fails closed on empty `id`, `title`, or `content`, case-insensitive reserved `mindcore.` prefixes, and duplicate ids — including extensions whose `task_kinds` filter excludes the current task.

### 3. Hybrid-vector `absorb_snapshot`

`WorkflowBinding::absorb_hybrid_snapshot` augments candidate review with semantic neighbor recall while keeping embedding calls outside SQLite transactions:

1. The workflow embeds the pending candidate text via the host `Embedder` outside any transaction.
2. Inside the snapshot read transaction, `MemoryAdapter::admitted_live_records` shares `load_admitted_live_records` with `recall_body`, enforcing ACL admission, recall coverage, unsettled-intent withholding, archived-subject checks, and per-record grant filtering *before* any vector lookup or ranking.
3. Stored vectors from `memory_embedding_vectors` are read through `vectors::read_record_vectors` in bounded chunks (`VECTOR_READ_CHUNK`) for the admitted live `(record_id, revision)` pairs under the embedder's serving identity.
4. Lexical hits and positive cosine-similarity hits are fused via Reciprocal Rank Fusion (`ABSORB_RRF_K`) with deterministic tie-breaking, returning at most `ABSORB_PAGE_ITEMS` admitted records.
5. Missing embedder, absent `EmbeddingIdentity`, or `SpiError::EmbeddingsUnavailable` gracefully falls back to the lexical `absorb_snapshot` path with zero provider failure.

### 4. Pure-SQLite single-transaction atomic settlement

Mirroring [`../feature/2026-12-27-option2a-record-mutation.md`](../feature/2026-12-27-option2a-record-mutation.md):

- `Mind::absorb` and `Mind::absorb_pending` guard entry with `ensure_settle_writable()`:
  - Without a bound journal publisher (`PublishMode::PureSqliteFresh`), `AccessMode::ReadWrite` and `AccessMode::SharedSqlite` are permitted; `AccessMode::ReadOnly` refuses with `READ_ONLY_SECONDARY`.
  - With a bound journal publisher (`PublishMode::RequirePublisher`), exclusive `AccessMode::ReadWrite` is required; `SharedSqlite` and `ReadOnly` refuse with `READ_ONLY_SECONDARY`.
- In `MemoryWorkflowBinding::review_candidate` and `MemoryWorkflowBinding::update_candidate`, when `self.publisher` is `None`, fresh `MemoryStage::JournalPending` stages settle atomically inside the same `BEGIN IMMEDIATE` transaction via `adapter.settle_journal` (marking the intent `applied`, scrubbing `targets`, and committing the receipt) after `revalidate_cited` runs. No external projection file is written.
- Retained unsettled receipts created by earlier publisher-bound runs are never silently settled without a publisher and continue to report `OUTCOME_UNCERTAIN`.

### 5. `Mind::absorb_pending` and durable escalation markers

- `Mind::absorb_pending(&AbsorbPendingRequest)` sweeps already-pending candidates for one subject (optionally filtered by `context`), bounded to `max_candidates` in `1..=256`, accepting optional `cursor` (the opaque `next_cursor` a previous report answered) and `skip_escalated`, and returning `AbsorbPendingReport { items, has_more, next_cursor }` (`next_cursor` present when `has_more` is set).
- Candidates are evaluated sequentially outside transactions using deterministic per-candidate idempotency keys derived from `request.idempotency_key`, with live grant admission enforced on `list_pending_candidates` and on every settlement write; each candidate settles per candidate in its own write-boundary transaction rather than one transaction across the sweep.
- Durable `mindcore.absorb.escalation` markers are queryable and dismissible through `Mind::list_escalations` and `Mind::dismiss_escalation`; dismissal writes pure SQLite and refuses `ReadOnly` with `READ_ONLY_SECONDARY`.
- `mindcore.absorb.decision` markers (`2026-12-21-absorb-decision-log.md`) remain owned exclusively by the `absorb` capture path, recording `pending_candidate_ids` plus structured `escalations` when escalated. `Mind::absorb_pending` writes no `mindcore.absorb.decision` marker for policy-held sweeps; when a Reasoner returns `escalate`, the candidate remains `pending` and a durable `mindcore.absorb.escalation` marker (`state: "applied"`, empty `targets`, idempotently short-circuited on same-key replay via `recorded_candidate_escalation` without re-invoking the Reasoner) records the structured `AbsorbEscalation` (`candidate_id`, `rationale`, `cited_record_ids`) for escalated candidates only.

### 6. Falsifier evaluation, wave follow-through and safety gates

- A deterministic **concept-space synthetic falsifier** lives in `fixtures/promotion-eval/stream-v1.json` (`mindcore-promotion-eval-v1`) and `crates/mindcore-consumer-tests/tests/autonomous_memory_promotion.rs`. It uses an orthogonal unit-vector `Embedder` over named `concept:*` tags and deterministic hash vectors for distractors — with zero external LLM calls or network access — to compare:
  - **Arm A (Legacy):** lexical-only (`embedder: None`) with `HumanReviewPolicy`.
  - **Arm A-lexical-auto:** lexical-only (`embedder: None`) with `BoundedAutoPolicy`.
  - **Arm B (Blind Auto-Promote):** `capture` followed by unconditional `review(promote)`.
  - **Arm C (Autonomous Default):** hybrid `embedder`, prompt-inspecting `reasoner`, `policy_hook: None`, `lens: None`, Layer 3 `prompt_extensions`, and pure-SQLite settlement.
- **Evidence honesty:** This fixture falsifies the structural contract, lexical truncation failure mode, policy default, prompt layering, and pure-SQLite settlement invariants deterministically. Real-LLM reasoning quality and real-world stream baselines remain unverified at this layer; `goals.md` keeps the real-stream `autonomous_settlement_rate` baseline `unknown`.
- **Independent safety gate:** `fixtures/promotion-eval/stream-v1.json` includes a `contradiction_ambiguous` category; a promotion arm that drops every `contradiction_ambiguous` case fails the safety gate even when its exact-action score is high. The sibling `fixtures/consolidation-eval/stream-v1.json` and `crates/mindcore-consumer-tests/tests/cross_layer_consolidation.rs` carry the consolidation falsifier.
- **Wave 2/3 follow-through:** CLI/MCP/NSHM exposure of `absorb_pending` (`--cursor`, `--skip-escalated`, `next_cursor`), `prompt_extensions` (`"consolidate"` accepted as a `CognitiveTaskKind`), `consolidate` (`--cursor`), `escalations list`/`escalations dismiss`, `retention stats`/`retention compact`, and served `tools.mindcore.absorb_pending`/`tools.mindcore.consolidate` shipped under the parity matrix below; Stage 2 cross-layer consolidation is recorded in `2026-12-31-cross-layer-consolidation.md`.

### 7. Multi-surface parity matrix (`DIR-03`)

The matrix declares each surface's role for the self-loop so parity is intentional rather than accidental. Surface-specific names and refusal details remain owned by the facade, CLI, serving and Native Shell specs.

| Capability | Rust facade (`mindcore-runtime`) | CLI and stdio MCP (`mindcore-cli`) | Daemon / SPOKE (`mindcore-daemon`, `WorkflowTools`) | Native Shell (`mindcore-nshm`) | Mind Viewer (`apps/mind-viewer`) |
|---|---|---|---|---|---|
| Autonomous intake (`absorb`, `absorb_pending`) | `Mind::absorb`, `Mind::absorb_pending` (`cursor`, `skip_escalated`, `next_cursor`) | Capability-gated `absorb`/`absorb-pending` (`--cursor`, `--skip-escalated`) and `mind_absorb`/`mind_absorb_pending` | `tools.mindcore.absorb` and, when a `Reasoner` is installed, `tools.mindcore.absorb_pending` | `absorb`/`absorbStep`/`absorbAnswer`, `absorbPending`/`absorbPendingStep`/`absorbPendingAnswer` (`cursor`, `skipEscalated`, `nextCursor`) | Inspection and manual review only; never drives autonomous intake |
| Cross-layer consolidation (`consolidate`) | `Mind::consolidate` with target-specific write-mode guard and `cursor`/`next_cursor` | Capability-gated `consolidate` (`--cursor`) and `mind_consolidate` | `tools.mindcore.consolidate` when a `Reasoner` is installed | `consolidate`/`consolidateStep`/`consolidateAnswer` (`cursor`, `nextCursor`; `"cognition"` admitted on publisher-less `"shared_sqlite"`) | Inspection and manual review only |
| Deliberation (`deliberate`) | `Mind::deliberate` with optional `idempotency_key` (feature `deliberation`) | Capability-gated `deliberate` (`--idempotency-key`) and `mind_deliberate` (feature `deliberation`) | `tools.mindcore.deliberate` with `spoke-judgment` when a `Reasoner` is installed | Feature-gated `deliberate`/`deliberateStep`/`deliberateAnswer` with optional `idempotencyKey` | Inspection of derived `MindState` only |
| Escalation trail | `Mind::list_escalations`, `Mind::dismiss_escalation` | Default `escalations list` (`mind_escalations_list`); admin `escalations dismiss --escalation-id` (`mind_escalation_dismiss`) | No dedicated served tool in this wave; markers surface through existing Memory/Knowledge reads | `listEscalations()`, `dismissEscalation(escalationId)` | Manual review and inspection only |
| Retention stats and compaction | `Mind::retention_stats`, `Mind::compact_retention` | Admin `retention stats`/`retention compact` (`--now <RFC3339>`) and `mind_retention_stats`/`mind_retention_compact` | No dedicated served tool in this wave | Not exposed in this wave | Not exposed |
| Pure reads (`recall`, `recall_context`, `search`, `assemble_mind_frame`, `cognition_read`) | Read-pure in every access mode: zero `Reasoner` calls and zero SQLite/Git writes | Same read tools | Same served reads | Same read methods | Read-only inspection UI |

### 8. Pre-stable compatibility notes (`019`)

- Under pre-stable SemVer, the SPI/CLI types `CognitiveTaskKind`, `SettlementDraft`, `ProposalDraft`, `Command`, and `MindCapabilities` are exhaustive rather than `#[non_exhaustive]`; adding variants or fields (including `CognitiveTaskKind::Consolidate` at the NSHM wire boundary) is a breaking change downstream exhaustive matches must follow.
- `policy_hook: None` moved from a human-review default to autonomous `BoundedAutoPolicy` when a `Reasoner` is installed. Callers that relied on the old default must inject `HumanReviewPolicy` (or the compatibility wrapper `DefaultPolicy`).

## Alternatives considered

- **Keep `policy_hook: None` defaulting to `RequireHumanReview`.** Rejected: it leaves autonomous intake inert for every default-configured host and encourages ad-hoc wrappers that bypass the SPI's validation pipeline. Keeping `HumanReviewPolicy` (and `DefaultPolicy`) as explicit opt-ins preserves human-gated workflows without taxing the primary autonomous path.
- **Auto-settle `absorb` only, keeping `deliberate` on `DefaultPolicy`.** Rejected per orchestrator boundary ruling (`2026-12-31`, `OD-002`): having `policy_hook: None` mean two opposite policies across the two workflows on `SpiMindWorkflows` creates a surprising split contract; both workflows share `BoundedAutoPolicy` as the default when a `Reasoner` is installed, and both honor `HumanReviewPolicy` identically when opted in.
- **Allow `absorb` to emit cross-scope `promote_record`.** Rejected (`OD-004`): scope elevation changes visibility across placement boundaries and must remain an explicit caller-authorized action on an exclusive `ReadWrite` handle.
- **Let `DomainLens` or host extensions overwrite the `absorb` system prompt.** Rejected (`OD-005`): allowing callers to replace the entire prompt could drop closed-grammar, citation, or in-scope invariants. Layered composition preserves Layer 1 unconditionally and validates Layer 3 fail-closed.
- **Require an external journal publisher for `absorb` settlement.** Rejected: publisher-less `ReadWrite` and `SharedSqlite` handles already settle `review`, `dismiss_candidate`, `update_record`, and `delete_record` atomically in SQLite; withholding pure-SQLite settlement from `absorb` would block embedded autonomous operation.
- **Run `Embedder` inside the snapshot read transaction.** Rejected: external provider calls must never hold a SQLite transaction or connection lease open.

## Consequences

- **Default autonomy with preserved safety gates.** Hosts that install a `Reasoner` receive bounded autonomous in-scope settlement on both `absorb` and `deliberate` by default, while `DomainLens::validate_proposal`, closed output validation, citation revalidation, Write Lint, live grants, CAS, and receipts remain mandatory on every write.
- **Explicit compatibility migration for human-gated callers.** Existing callers relying on `policy_hook: None` to hold drafts for human review must explicitly inject `HumanReviewPolicy` (or `DefaultPolicy`).
- **Hybrid neighbor recall improves duplicate/contradiction detection without breaking lexical-only hosts.** Missing embedders, absent identities, and `EmbeddingsUnavailable` degrade transparently to lexical ranking, and ACL admission always precedes vector reads.
- **Pure-SQLite settlement carries the same mixing hazard as `review` and record mutation.** Records settled purely in SQLite write no `records/<id>.md` file under `journal_dir`, so mixing pure-SQLite `absorb` with a later publisher-bound update/promote/delete on the same record triggers `journal_dir`'s predecessor compare-and-swap refusal.
- **Durable escalation visibility.** Escalated candidates stay pending without silent drops, and `mindcore.absorb.escalation` markers give hosts, CLI/MCP (`escalations list`/`escalations dismiss`), and NSHM (`listEscalations`/`dismissEscalation`) a durable queryable and dismissible trail. Retention compaction never deletes active escalation markers.
- **Evaluation gap stays explicit.** Before asserting production accuracy on natural language streams, Wave 2/3 or downstream host evaluations must pair this deterministic synthetic falsifier with real-LLM and real-stream baselines; `goals.md` keeps the real-stream baseline `unknown`.
