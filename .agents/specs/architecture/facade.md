# Architecture: the in-process facade over a Mind

## Scope

The convenience contract of `mindcore_runtime::Mind`, the library's in-process facade over one
Mind: which operations it offers, what each composes, and what it never does. It excludes the
wire contract of the served surface (`serving-seam.md`), per-principal serving routing
(`serving-principal-routing.md`) and the record and storage invariants behind every operation
(`mind-model.md`).

## Current state

### The handle

`Mind::open(store, caller, mind_id)` is one registry read — `minds::get` under the caller's live
grants — and a Mind the caller cannot see answers the registry's own `NotFound`. The handle keeps
the row that read answers — the id, the knowledge collection, the carrier entry id — and nothing
about grants: it caches no grant and acts on no status from the row, so a frozen Mind opens and
every later operation re-reads the live state on its own transaction. The handle is not a grant:
it confers no access beyond what the caller's live grants admit on every operation.

`Mind::open_authenticated(store, principal, mind_id, repos)` resolves the principal's tenant and
requires `store` to name that tenant's authority database before reading the registry. A mismatch
is refused. It opens the registry using the authenticated principal's id and binds the tenant
storage to the handle. The handle caches no grant. Frame assembly on this authenticated handle
uses that composition; ordinary opens have no session and refuse frame assembly with
`CapabilityPortMissing`. The request's Mind must match the handle's Mind.
The authenticated facade and `MindWorkflows` use the same frame assembly and watermark checks.
Their release revalidation is optimistic and does not make the SQLite and Git reads atomic.
The assembled frame is the unified three-layer view: `m1`/`m1_proc` hard rules, `cognition` carrying the registered carrier's derived `MindState` (absent without a current-view judgment), `fact_knowledge` carrying admitted non-carrier, non-spec Knowledge entries ranked by the request's query, `m2` ranked knowledge and memory, and `completeness_flags.retrieval_readiness` reporting lexical-only versus hybrid retrieval channels. An empty query text keeps deterministic `entry_id` order; a non-empty query without matching knowledge vectors ranks lexically, while a query vector and matching-identity knowledge vectors use hybrid reciprocal-rank fusion and report the vector channel `Served`. A query vector with no matching rows never fabricates `Served`. The new soft layers share the request's remaining budget after `m2`; an item that does not fit is named in `completeness_flags.truncated`, and empty optional fields are omitted on the wire so older serialized frames stay byte-identical.

A cell principal's handle is the same authenticated composition over the same store: the Native
Shell client opens it with `openMindAs(mind_id, principal_id)`, which reads the registry under the
cell caller — the open's live grant check, so a principal with no live grant answers the registry's
`NotFound` — and binds a principal fixed for that handle's lifetime. The owning client's principal
and every already-open handle keep their own; no second store opens and no grant is cached, so a
revocation refuses the next operation on the already-open cell handle.

Two inputs are the host's and the handle never invents them, as on the served surface: the journal
publisher record mutations and multi-step `ingest` settle through, supplied with
`with_journal_publisher` (`journal_dir(root)` is the one publisher the crate offers), and the
providers `recall_context`, `absorb`, `consolidate` and `deliberate` work with, supplied with
`with_providers`.
When no publisher is attached, `absorb`, `absorb_pending`, `review`, `review_with_receipt`, `dismiss_candidate`,
`update_record`, `delete_record`, `consolidate` with `ConsolidateTarget::Cognition` and `deliberate`
(feature `deliberation`) run in pure-SQLite mode (below); each fresh settlement stage settles
atomically inside one SQLite transaction and `absorb_pending` settles per candidate in its own
transaction rather than one transaction across the sweep. `create_record`, `promote_record` and
multi-step `ingest` still require a publisher; publisher-bound `absorb` and `consolidate` with
`Knowledge`/`Both` require exclusive `ReadWrite`. `deliberate` without a reasoner is refused with
the workflow's own refusal, while `recall_context` and `absorb` degrade instead (below).
`MindProviders` carries `embedder`, `reasoner`, `judge` (opt-in `Option<Arc<dyn Judge>>`,
defaulting to `None`; see [`judge-capability.md`](judge-capability.md)), `policy_hook`, `lens`
and `prompt_extensions` (populated via `with_prompt_extension` / `with_prompt_extensions` for
validated Layer 3 modular prompt composition alongside `DomainLens`). When a `Judge` is supplied,
qualified write workflows (`absorb` / `absorb_pending`, `consolidate` pre-gate, and `ingest`
review/`Access`) route atomic judgment legs to `Judge` with fail-closed truth-table escalation and
zero-migration provenance while read paths (`recall`, `recall_context`, `search`,
`assemble_mind_frame`, `cognition_read`) perform strictly zero `Judge` calls. When a `Reasoner` is
installed and `policy_hook` is
`None`, `SpiMindWorkflows` defaults to `BoundedAutoPolicy` for both `absorb` and `deliberate`;
hosts wanting human-gated settlement inject `HumanReviewPolicy` explicitly (or compatibility
wrapper `DefaultPolicy`, which delegates to `HumanReviewPolicy`), returning `Pending` (for
`absorb`) or `DeliberateOutcome::NeedsReview` (for `deliberate`) without writing while preserving
`DomainLens`, citation revalidation, and CAS invariants.

A third is the production run's collaborator set, supplied with `with_ingest_providers`: the
extractor and reviewer `Reasoner`s and the settlement `PolicyHook`. Their trait and request types
are re-exported by this crate, so a host implements the collaborators without naming the SPI
beneath it. An ingest run with work left refuses without them, a rebound descriptor or a
publisher, before the first model call.

A fourth is the adoption source, supplied with `with_adoption_route`: the host's
`AdoptionRoute` names the shared source on the wire and describes no destination. A handle
without a route refuses every adoption with the fixed `NOT_AUTHORIZED` before any read, and
`adopt` additionally requires the request's `source_scope_id` to equal the route and its
`destination_scope_id` to equal the opened Mind — a request naming either other value is the same
refusal, so a caller learns nothing about the configured route. The route, the source and the
destination are the host's and the Mind's, never request-selected.

### The operations

| Operation | Composes | Transaction | Grants re-checked |
|---|---|---|---|
| `capture(&Capture)` | the memory adapter's `capture` with the Mind's id as `space_id`; Write Lint over `content.text`, the preserved `content.structured` and `content.cognition` subtrees (secret, control-character and length rules recursively over strings and keys) and typed provenance before the transaction opens; post-commit memory vector auto-fill is best-effort | one `BEGIN IMMEDIATE`, committed | the adapter's own, over the caller-named subject and placement |
| `absorb(&Capture)` / `absorb_with_receipt(&Capture)` | `SpiMindWorkflows::absorb` over the same `MemoryCaptureRequest` `capture` sends, with the Mind's id as `space_id`, the handle's lens, `prompt_extensions` and providers, and its publisher when bound; Write Lint runs over the same capture content, preserved `structured`/`cognition` subtrees and typed provenance before the workflow's capture transaction opens; guards entry with `ensure_settle_writable()`; uses `mindcore-memory-promote-v1` three-layer prompts and hybrid vector neighborhood recall (`absorb_hybrid_snapshot`, falling back lexically when no embedder, identity, or embeddings are available); accepts strictly in-scope `promote \| update \| fragment \| drop \| escalate` (`dismiss` alias for `drop`) and forbids automatic cross-scope `promote_record` | the workflow's own: the capture transaction, outside-tx embedder/reasoner calls, settlement via pure-SQLite single `BEGIN IMMEDIATE` when no publisher is bound (`ReadWrite` and `SharedSqlite`; `ReadOnly` refuses `READ_ONLY_SECONDARY`) or publisher-bound staging + settlement (`ReadWrite`-only), and durable `mindcore.absorb.decision` markers (carrying `pending_candidate_ids` and structured `escalations` when escalated) | the same capture admission `capture` runs, ACL-first admitted neighbor reads (`admitted_live_records`), then each settlement's own |
| `absorb_pending(&AbsorbPendingRequest)` | `SpiMindWorkflows::absorb_pending` sweeping already-pending candidates for one subject (optional `context` filter), bounded to `max_candidates` in `1..=256`, evaluated sequentially with deterministic per-candidate idempotency keys derived from `request.idempotency_key`; accepts optional `cursor` (the opaque keyset cursor a previous report's `next_cursor` answered) and `skip_escalated` (skips candidates that already hold a durable escalation marker), and returns `AbsorbPendingReport { items, has_more, next_cursor }` (`next_cursor` present when `has_more` is set); guards entry with `ensure_settle_writable()`; uses the same three-layer `mindcore-memory-promote-v1` prompt, hybrid vector neighborhood, and `BoundedAutoPolicy` default (`HumanReviewPolicy` opt-in) | the workflow's own: live pending-candidate list read, outside-tx embedder/reasoner calls per candidate, pure-SQLite `BEGIN IMMEDIATE` settlement per candidate when no publisher is bound (each candidate settles in its own write-boundary transaction, not one transaction across the sweep; `ReadWrite`/`SharedSqlite`; `ReadOnly` refuses `READ_ONLY_SECONDARY`) or publisher-bound `ReadWrite`-only settlement, and durable `mindcore.absorb.escalation` markers for escalated candidates only (replayed via `recorded_candidate_escalation` without re-invoking the reasoner; `mindcore.absorb.decision` markers remain owned by the `absorb` capture path) | live grant admission on `list_pending_candidates`, ACL-first neighbor reads per candidate, and each settlement's own admission |
| `consolidate(&ConsolidateRequest)` | explicit-trigger Memory → Knowledge / Cognition consolidation: `SpiMindWorkflows::consolidate` over an ACL-first `consolidate_snapshot` (bounded live subject Memory records, live non-spec non-carrier Knowledge entries, current cognition, derived `MindState`, carrier revision carried through `ConsolidatePlan`, `has_more`), outside-tx hybrid embedding (`consolidate_vectors` plus fresh vectors) and greedy clustering with lexical degrade, closed-schema Reasoner reply validation, `DomainLens::validate_proposal`, and `PolicyHook` settlement (`BoundedAutoPolicy` default, `HumanReviewPolicy` holds each write-producing item as `Escalated`, `Reject` refuses `PolicyRejected`); `ConsolidateRequest` carries an optional `cursor` and the report carries `next_cursor` when `has_more` is set; `Mind::consolidate` applies a target-specific pre-provider write-mode guard, settles each proposal only through the public `knowledge_put`, `knowledge_supersede`, and `cognition_append` boundaries under deterministic per-item keys (no private bypass), and records a top-level `mindcore.consolidate` receipt only after all items settle | the workflow's own: the snapshot read transaction (rolled back), outside-tx embedder and reasoner calls, each settlement write boundary's own `BEGIN IMMEDIATE` (items settle sequentially in separate transactions, not one plan-wide transaction), and the top-level receipt transaction; pre-provider guard: `ReadOnly` refuses `READ_ONLY_SECONDARY` for every target, publisher-less `SharedSqlite` admits `Cognition` only and refuses `Knowledge`/`Both`, publisher-less `ReadWrite` admits all targets, publisher-bound handles stay exclusive `ReadWrite` | snapshot live `recall` coverage for the request's placement plus space-wide `knowledge_read` and `knowledge_write` before any provider call; each settlement's own live `knowledge_write` admission; zero cross-scope widening |
| `list_escalations()` / `dismiss_escalation(escalation_id)` | `Mind::list_escalations` lists the Mind's durable escalation markers that are not dismissed in marker order; `Mind::dismiss_escalation` marks one marker dismissed and answers it, refusing `NOT_FOUND` for an absent or already dismissed marker and hiding markers of fenced subjects | `list_escalations`: one read transaction, rolled back; `dismiss_escalation`: one `BEGIN IMMEDIATE`, committed | live admission; dismissal writes pure SQLite and refuses `READ_ONLY_SECONDARY` under `ReadOnly` |
| `retention_stats()` / `compact_retention(now)` | `Mind::retention_stats` reads settled-receipt, applied-journal and consumed-candidate counts under live admin admission without mutating (available in `ReadOnly`, `SharedSqlite` and `ReadWrite`); `Mind::compact_retention` enforces `ensure_sqlite_writable()` plus live admin admission and the space-freeze gate, computes RFC 3339 cutoffs from `spoke/policy.rs` (`RECEIPT_RETENTION_SECONDS`, `IDEMPOTENCY_RETENTION_SECONDS`), and runs `SqliteMemoryRepository::{compact_settled_receipts, prune_applied_journal, sweep_expired_candidates}` in one `BEGIN IMMEDIATE` transaction | `retention_stats`: one `BEGIN DEFERRED` transaction, rolled back; `compact_retention`: one `BEGIN IMMEDIATE`, committed (`ReadWrite` or publisher-less `SharedSqlite`; `ReadOnly` refuses `READ_ONLY_SECONDARY`) | live admin admission; `compact_retention` additionally enforces the space-freeze gate and never deletes pending receipts, unsettled journal rows, or active escalation markers |
| `review(candidate_id, decision, key)` | the candidate's revision and status read as metadata; `review_candidate` staged in one `BEGIN IMMEDIATE` with Write Lint over new override or fragment content before any record is inserted (already-staged candidate payloads were linted at capture/absorb and are not re-linted); with a bound publisher, the staged intent read on it, publication off the async worker before the staging commits, and `settle_journal` on a second transaction; without a publisher, pure-SQLite atomic settlement inside the same `BEGIN IMMEDIATE` (permitted under both `ReadWrite` and `SharedSqlite`); post-commit memory vector auto-fill is best-effort and an idempotent replay triggers no provider work | the fold below; publisher-bound handles stay exclusive `ReadWrite`-only (`READ_ONLY_SECONDARY` under `SharedSqlite`) | the adapter's own: `review` and `records_write` over the candidate |
| `recall(&Recall)` | the memory adapter's `recall`; `max_items` is that adapter's own page bound (`max_page_size`, `1..=100`), never the Knowledge collection's | one read transaction, rolled back | the adapter's own, over the caller-named selection |
| `recall_context(&Recall, max_tokens)` / `recall_context_with_plan(&Recall, max_tokens, &KnowledgeReadPlan)` | `SpiMindWorkflows::recall_context` over the same `MemoryRecallRequest` `recall` sends, with the Mind's id as `space_id` and the handle's providers; the Knowledge slot is pinned, then released page by page (below) | the workflow's own: the recall snapshot and its vector read, then the projection fill; the release is one transaction that re-reads the page, streams the admitted Knowledge set and verifies the pin before it commits the fills | the recall snapshot's own admission and withhold, rebuilt on each snapshot read, and the release's own re-read of the admitted rows and the covering `knowledge_read` grants |
| `ensure_subject` / `get_subject` / `fence_subject` | the memory adapter's `ensure_subject`, `get_subject` and `fence_subject` with the Mind's id as `space_id` | the writes one `BEGIN IMMEDIATE`, committed; the read one transaction, rolled back | the adapter's own live space and subject grant, fence and freeze gates |
| `list_candidates` / `get_candidate` | the memory adapter's reads | one read transaction, rolled back | the adapter's own, over the caller-named subject |
| `dismiss_candidate` | the adapter's staged `dismiss_candidate`, then the same fold: with a bound publisher, intent read on the staging transaction, publication before it commits, and `settle_journal` on a second transaction; without a publisher, pure-SQLite atomic settlement inside the same `BEGIN IMMEDIATE` (permitted under both `ReadWrite` and `SharedSqlite`) | one `BEGIN IMMEDIATE` (plus a settlement transaction when a publisher is bound); publisher-bound handles stay exclusive `ReadWrite`-only (`READ_ONLY_SECONDARY` under `SharedSqlite`) | the adapter's own: `review` over the candidate |
| `update_record` / `delete_record` | the adapter's staged operation, then the same one fold: with a bound publisher, the staged intent read on it, publication off the async worker before the staging commits, and `settle_journal` on a second transaction; without a publisher, pure-SQLite atomic settlement inside the same `BEGIN IMMEDIATE` (permitted under both `ReadWrite` and `SharedSqlite`); `update_record` runs Write Lint over its supplied `content` before staging, and post-commit memory vector auto-fill is best-effort and an idempotent replay triggers no provider work | one `BEGIN IMMEDIATE` (plus a settlement transaction when a publisher is bound); publisher-bound handles stay exclusive `ReadWrite`-only (`READ_ONLY_SECONDARY` under `SharedSqlite`) | the adapter's own live `records_write` grant, subject, placement, freeze and revision gates; a stale `expected_revision` refuses `RevisionConflict` and a repeated key replays the recorded receipt |
| `create_record` / `promote_record` | the adapter's staged operation, then the same one fold; `create_record` runs Write Lint over its `content` before staging; `promote_record` changes placement only and its request carries no content, so it runs no content lint; post-commit memory vector auto-fill is best-effort and an idempotent replay triggers no provider work | one `BEGIN IMMEDIATE`, then the settlement transaction; a no-op promotion answers `Ready` and commits its own transaction | the adapter's own live grant, subject, placement, freeze and revision gates |
| `get_record` / `list_records` | the memory adapter's reads; a record list's `limit` is that adapter's own page bound (`max_page_size`, `1..=100`) | one read transaction, rolled back | the adapter's own live grant and placement selection, tombstone visibility included |
| `issue_grant` / `revoke_grant` | the memory adapter's `grant` and `revoke_grant` | one `BEGIN IMMEDIATE`, committed | the adapter's live space `admin`, and for issuance its non-amplification rule |
| `list_grants` | the memory adapter's `list_grants` | one read transaction, rolled back | the adapter's live grants: an admin caller sees every grant, any other caller only its own |
| `freeze` / `unfreeze` | the memory adapter's `freeze_space` and `unfreeze_space` under the request's required `idempotency_key`; they answer their own response types outside the `WriteReceipt` set | one `BEGIN IMMEDIATE`, committed | the adapter's live space `admin`; the freeze/unfreeze transitions are the adapter's |
| `knowledge_get(entry_id, revision)` | `read_entry`, or `read_entry_at_revision` when a revision is named, on the row's collection | one read transaction, rolled back | space-wide `knowledge_read` |
| `knowledge_put(entry, expected, key)` | the validated write gate on the row's collection: live admission, the receipt probe under the caller's key, Write Lint, the anchor/CAS checks, the store's `write_entry` — the one cognition validation boundary — and the receipt that binds the write; post-commit knowledge vector auto-fill is best-effort | one `BEGIN IMMEDIATE`, committed | the gate's live space-wide `knowledge_write` admission on that transaction, before the key's receipt is probed |
| `knowledge_put_carrier(entry, expected, key)` | the same gate on the carrier seam: the id must be the row's `carrier_entry_id`, the entry stays unanchored and keeps its stored `entry_type`; Write Lint runs as on `knowledge_put` | one `BEGIN IMMEDIATE`, committed | the gate's live space-wide `knowledge_write` admission on that transaction |
| `knowledge_supersede(entry_id, expected_base_revision, superseding_entry_id, key)` | the gated supersede path on the row's collection: `ensure_writable()`, key validation, live admission, the receipt probe under the caller's key, reserved-document refusal on both source and target, `supersede_entry_in` (carrier, self-supersede, missing/already-retired and `StoredRevisionStale` checks) and the committed receipt, returning `KnowledgeRetireOutcome` | one `BEGIN IMMEDIATE`, committed (exclusive `ReadWrite`-only; `READ_ONLY_SECONDARY` under `SharedSqlite` and `ReadOnly`) | live space-wide `knowledge_write` admission on that transaction, before the key's receipt is probed |
| `knowledge_revoke(entry_id, expected_base_revision, key)` | the gated revoke path on the row's collection: `ensure_writable()`, key validation, live admission, the receipt probe under the caller's key, reserved-document refusal, `revoke_entry_in` (carrier, missing/already-retired and optional `StoredRevisionStale` checks) and the committed receipt, returning `KnowledgeRetireOutcome` | one `BEGIN IMMEDIATE`, committed (exclusive `ReadWrite`-only; `READ_ONLY_SECONDARY` under `SharedSqlite` and `ReadOnly`) | live space-wide `knowledge_write` admission on that transaction, before the key's receipt is probed |
| `knowledge_list()` | `list_entries_in` on the row's collection — the bounded list: over 512 live entries the store's `COLLECTION_OVER_CAPACITY` answers, and `knowledge_list_page` is the separate path past that bound | one read transaction, rolled back | space-wide `knowledge_read` |
| `knowledge_list_page(limit, cursor)` | the store's `knowledge_entry_page` keyset helper on the row's collection — the same live, non-document predicate and `entry_id ASC` order as `knowledge_list`, `1..=512` rows per page | one read transaction, rolled back | space-wide `knowledge_read` |
| `knowledge_list_retired(limit, cursor)` | the store's `knowledge_list_retired` keyset helper on the row's collection — retired (superseded or revoked) non-document rows with `entry_id`, `revision`, `superseded_by`, `revoked_at` and decoded payload, `1..=512` rows per page in `entry_id ASC` order | one read transaction, rolled back (safe under `ReadOnly` and `SharedSqlite`) | space-wide `knowledge_read` |
| `knowledge_history_chain(entry_id)` | the store's `knowledge_history_chain` walk over the row's collection — persisted `superseded_by` / predecessor lineage and retained revision checkpoints per node, bounded at 32 edges with `cycle`/`truncated` flags | one read transaction, rolled back (safe under `ReadOnly` and `SharedSqlite`) | space-wide `knowledge_read` |
| `knowledge_get_many(entry_ids)` | `read_entry` per id on the row's collection, all on one transaction, answering aligned slots: an absent row answers `None`, any other refusal the call's | one read transaction, rolled back; an empty set opens no transaction | space-wide `knowledge_read`, admitted once for a non-empty set; an empty set performs no admission |
| `get_records(record_ids)` | the memory adapter's `get_records` per id on one transaction, under one Mind admission and one live grant projection, answering aligned slots: a record the single read conceals answers `None`, any other refusal the call's | one read transaction, rolled back; an empty set opens no transaction | the adapter's live grant and placement selection per record, against the admission read once for a non-empty set; an empty set performs no admission |
| `search(query, limit)` | the retained port's `layered_read` and `ensure` over the Mind's registered collection, then the served read's admitted search under the handle-bound scope: discovery admits the candidates, ranking admits every section, and every hit is re-authorized. With a host-bound embedder whose `identity()` is `Some`, the query text is embedded via `embed_batch` and the vector channel ranks alongside lexical under that identity; without an embedder, without an identity, or on `EmbeddingsUnavailable`, the read falls back to lexical unchanged. The facade adds no ranking implementation | the served read's own read path and the embedder call outside any transaction; the facade opens no transaction of its own | the port's `layered_read`/`ensure` admission on the registered collection, then the served reader's per-candidate and per-hit live re-authorization |
| `search_with_vector(query, vector, limit)` | the same `layered_read`/`ensure` and admitted search as `search`, with a caller-supplied `mindcore_spi::VectorQuery` ranked alongside lexical without calling the host embedder | the served read's own read path; the facade opens no transaction of its own | the port's `layered_read`/`ensure` admission on the registered collection, then the served reader's per-candidate and per-hit live re-authorization |
| `cognition_read()` | the carrier `read_entry` on the row's collection, derived in the facade; nothing persisted | one read transaction, rolled back | space-wide `knowledge_read` |
| `lint_write(WriteLintRequest)` | the shared deterministic Write Lint engine over Memory, Knowledge, Document (`lint_document` rules over source-document text) or Cognition input; Cognition additionally checks every cited evidence id exists in this Mind and is live-readable by the caller, with missing and unreadable evidence producing the same violation while storage or decoding failures propagate as their own error; writes nothing | read-only: Memory/Knowledge/Document run pure rules, Cognition opens one deferred transaction and rolls it back | none beyond the handle's own admission for the evidence read |
| `cognition_append(CognitionAppendRequest)` | live `knowledge_write` admission, idempotency key validation and receipt replay under operation `cognition.append`, Write Lint, `validate_cognition_record`, cited-evidence existence and live-read check, then `append_cognition` plus the committed receipt in one transaction | one `BEGIN IMMEDIATE`, committed; a refusal rolls back and leaves the store unchanged | live space-wide `knowledge_write` on that transaction |
| `reindex_vectors()` | reads the Mind's live Knowledge entries, projected document sections and live memory records under live admission, embeds them in bounded batches outside any transaction when the handle has a serving embedder identity, and writes the document, Knowledge and memory vector partitions under that identity and current revision; returns `ReindexVectorsReport`; no embedder or no serving identity is a zero-provider, zero-SQL no-op | reads in one deferred transaction that is rolled back before embedding; one `BEGIN IMMEDIATE` writes the fresh rows | live `knowledge_read` and `recall` before provider work |
| `import_documents(&DocumentImport)` | `entry::batch::documents_with_request_digest` — the existing document gate, which also returns the request digest it bound — over the split the authenticated port already holds, one batch per call; each source travels as its canonical source envelope; after live batch admission Write Lint runs over every declared source's bytes, so `import_documents` and `import_source_documents` refuse secrets, blank/placeholder-only text and illegal control characters exactly as `write_document` does | the gate's own, after `batch_context` commits its grant read | the port's `batch_context` (`knowledge_write` and `knowledge_read`) live grant read, before any request byte is interpreted |
| `adopt(&KnowledgeAdoptRequest)` | the existing `AdoptionService` over the host-bound `AdoptionRoute`: one immediate-write transaction covering the grant check, the request key's receipt probe, the registry destination, the retirement terminal, the destination read and the create-only copy | the adoption port's one `BEGIN IMMEDIATE`: every fresh key commits it, `already_present` included, because that answer inserts the `memory_receipts` row the key now holds; only a same-key replay, which wrote nothing, rolls it back | the adoption port's `knowledge_write` and `knowledge_read` on that transaction, after the facade has compared the request's source and destination for equality with the bound route and the opened Mind |
| `write_document(&SourceDocument, expected, request_id)` | one `DocumentItem` shaped exactly as an import item (the reserved label, the canonical source envelope), then the split's one single-put gate; Write Lint runs over the document bytes before the gate and before any source is interpreted; post-commit document vector auto-fill is best-effort and an idempotent replay triggers no provider work; `request_id` is the write's idempotency key | the gate's own, after `batch_context` commits its grant read | the port's `batch_context` (`knowledge_write` and `knowledge_read`), before the source is interpreted |
| `read_document(entry_id, version)` | `MindHistoryReads::history_scoped` on the row's collection — its admission transaction, then the document store's own `log` and `blob` reads — then the envelope is verified and decoded | an admission transaction, committed; then the store's Git reads, no SQLite transaction | scoped `knowledge_read`, re-admitted per read |
| `start_ingest(&StartIngest)` | `write_receipt` on the import's request, one ordered comparison against the receipt's complete committed outcome list, `read_document` per pinned source with a digest check, `ingest::start` journaling the run and its chunks, then one executed pass: extract and review each unfinished chunk, settle accepted and revised claims through capture and review, and persist the report in the statement that marks the run terminal | the receipt and each pinned source are read outside it; the replay read resolves an existing run with no transaction; a new run and all its chunks are written in one `BEGIN IMMEDIATE`; role calls run outside any transaction, and settlement uses the capture/review boundaries' own transactions; the report is written in the terminal statement | the port's `batch_context` (`knowledge_write` and `knowledge_read`), then each settlement's own capture/review admission |
| `ingest_status(run_id)` | `ingest_authority` — the port's `batch_context` grant read — then `ingest::status`: `read_run` selecting this requester's run row and then its chunks and persisted report on one connection lease | an admission transaction, committed by `batch_context`; then two plain reads on that lease, no explicit transaction and nothing rolled back | the port's `batch_context` (`knowledge_write` and `knowledge_read`) |
| `resume_ingest(run_id)` | `ingest_authority`, the same `ingest::status` journal read, the manifest's `write_receipt` re-read, which authorizes again on its own transaction before it looks the intent up, then the same executed pass from its durable checkpoints: a completed role checkpoint is revalidated, never called again | an admission transaction, committed; the journal's two reads with no explicit transaction and nothing rolled back; then the receipt call's own admission transaction, committed, before its lease's reads; role calls outside any transaction and settlement on the boundaries' own | the port's `batch_context` (`knowledge_write` and `knowledge_read`), re-checked by `write_receipt`, then each settlement's own admission |
| `deliberate(&Deliberation)` | `SpiMindWorkflows::deliberate` with no subject, the row's carrier as holder and the Mind's id as assessment context (requires `#[cfg(feature = "deliberation")]`) | the workflow's own | space-wide `recall`, with the space-level withhold |
| `assemble_mind_frame(&FrameRequest)` / `assemble_frame(Value)` | the authenticated `FrameComposition` opened with the handle (including its trusted clock); `assemble_mind_frame` returns the typed frame view and `assemble_frame` returns the canonical raw JSON frame | the frame composition's read path (with release revalidation) | admitted rule reads, scoped retrieval, authorized memory recall, and live `knowledge_read` for carrier cognition and admitted fact knowledge; `fact_knowledge` is query-ranked before the shared budget loop and `retrieval_readiness.vector` reports `Served` only when the vector channel actually ranked |
| `knowledge_view` / `knowledge_view_list` / `knowledge_hydrate` / `knowledge_container_view` / `knowledge_history_get` / `knowledge_delete_document` / `knowledge_write_receipt` | `ScopedKnowledge` over the Mind's own scope (`scoped-knowledge-parity.md`) | per-operation read or write-gate transaction | scoped `knowledge_read` / `knowledge_write` re-admitted per call |

`recall_context` and `absorb` are the workflow operations the facade adds over `recall` and
`capture`: each renders the same request the adapter call renders, so the two entry points cannot
disagree about subject, placement, budget, idempotency or source anchors, and each runs on the
workflow's own transactions instead of a facade one. They read the capabilities `with_providers`
bound and never a runtime default: among `recall_context`, `absorb`, `consolidate` and `deliberate`,
an absent embedder makes `recall_context` rank lexically, an absent reasoner leaves `absorb`'s
fresh candidates pending with a durable decision marker, while `deliberate` and explicit
`consolidate` refuse a missing reasoner.
A production ingest run with work left is the separate provider-dependent path: it refuses without
the `with_ingest_providers` collaborators. The served surface advertises the same two workflows as
`tools.mindcore.recall_context` and `tools.mindcore.absorb` under the same rule, and advertises
`tools.mindcore.deliberate` with the `spoke-judgment` capability only when `ServeFaces.providers`
carries a `Reasoner`; without one the tool and capability are absent from the manifest. When a
`Reasoner` is installed the served manifest also advertises `tools.mindcore.absorb_pending` and
`tools.mindcore.consolidate`; the default no-Reasoner surface omits both. Neither the
runtime nor the daemon supplies a provider default, and the reference daemon sets
`MindProviders::default()`; a host that assembles its own surface may set `ServeFaces.providers`, so
only that reference daemon defaults them absent.

The fleet of lifecycle methods is one shape: each takes the existing SPOKE request DTO, refuses
`InvalidInput` when its `space_id` names another Mind before a transaction opens, writes the opened
Mind's id over it, and answers the existing pinned response DTO. No parallel request or response
schema exists. `ensure_subject` answers the subject's id, `created`, its current status and its
revision — and nothing more — so a repeated ensure resets nothing; the fenced contexts are
`get_subject`'s answer, not the ensure's. `freeze` and `unfreeze` are the adapter's
`freeze_space`/`unfreeze_space` transitions, not a facade state machine. Every mutation's admission
is re-read on its own transaction: a revoked grant, or a freeze, is observed by the next operation
that grant or that freeze still gates on an already-open handle, with no reopen and no cached row
status standing in for live admission. Revocation removes only the named grant, so a caller another
live grant still covers keeps working; a freeze stops fresh freeze-gated mutations but not reads,
the maintenance allowlist or already-authorized maintenance work.

No operation accepts a collection, an `owner` or a `viewpoint` from the caller. `Capture.subject`
and `Recall.subject` are the caller's and are never defaulted; `review` reads its subject from the
candidate's row. No step returns a facade-invented refusal: each is the registry's, the store's, the
adapter's or the gate's own code, and a revision below an entry's floor answers the store's
`HistoryTruncated` and a moved revision its `StoredRevisionStale`.

External content writes run the shared zero-LLM, zero-network Write Lint engine
(`mindcore_base::write_lint`). The covered entry points are `capture` (including recursive
secret, control-character and length scanning of the preserved `content.structured` and
`content.cognition` subtrees; the blank/placeholder floor applies to nonblank `content.text`,
while blank or whitespace-only memory capture follows the existing zero-candidate drop path
without emitting `blank_content`),
`absorb` (the same capture content, preserved subtrees and typed provenance before its workflow
opens), `create_record` and `update_record` content, `knowledge_put`, `knowledge_put_carrier`,
`write_document`, `import_documents` / `import_source_documents`, `cognition_append`, and the
new override or fragment content carried by `review` / `review_with_receipt` (including
workflow settlements that submit override or fragment content). `promote_record` does not
re-lint because its request carries no content — it changes placement only — and `review` does
not re-lint already-staged candidate payloads, because those were linted at capture/absorb; it
lints only the new override or fragment content a decision introduces. A failure answers
`InvalidInput` with `details.code = "WRITE_LINT_FAILED"`,
`details.retry_class = "terminal"` and `details.violations[]` items
`{rule, field, message, hint}` in deterministic order; secrets are never echoed. Document bytes
keep their own length contract: they are not subject to the 64 KiB capture ceiling
(`MAX_TEXT_BYTES` applies to capture and other memory/text content bounds), while Write Lint
still applies its content-floor, secret-leak and illegal-control-character rules to document
text without a length ceiling. `Mind::lint_write` exposes the same rules as a read-only precheck
for Memory, Knowledge, Document and Cognition input, including the Cognition evidence check;
missing or unreadable evidence produces the same violation while storage or decoding failures
propagate as their own error, and `cognition_append` requires cited evidence to exist in the
current Mind and be live-readable without distinguishing missing from unreadable. Post-write
vector auto-fill failures never roll back or misreport a durable write, and an idempotent replay
triggers no provider auto-fill; a miss stays recoverable through `reindex_vectors`.

The source-import operations answer refusal classes of their own on top of that rule, and they are
the composed code's, not a second vocabulary:

- `import_documents` answers the gate's own batch refusals (`BATCH_EMPTY`, `BATCH_IDENTITY_INVALID`,
  `DOCUMENT_LABEL_INVALID`, `REQUEST_DIGEST_MISMATCH`) and `IDEMPOTENCY_CONFLICT` for the same
  identity under other bytes.
- `read_document` answers the scoped history admission's `NOT_AUTHORIZED` and `NotFound`, and
  `InvalidInput` when the pinned version is not the canonical source envelope.
- `start_ingest` answers `InvalidInput` when the run id is outside its 1–128-byte, control-free
  domain, the methodology is unsupported, the concurrency bound is not positive or exceeds the
  supported maximum of 64, the receipt does not commit exactly the declared ordered sources, a
  pinned digest mismatches, or a run with work left has no bound collaborators or journal publisher;
  `IdempotencyConflict` for the same run id under a different manifest; and `NotFound` when a
  pinned committed source cannot be read — the unreadable committed import above. It looks no run
  id up, so an unknown-run `NotFound` belongs to `ingest_status` and `resume_ingest` only.
  `ingest_status` and `resume_ingest` answer the same `InvalidInput` for an out-of-domain run id
  before they read a row; `resume_ingest` also answers `InvalidInput` when the journal's
  collaborators are missing or rebound, its stored methodology is not one this runtime serves, or
  its stored concurrency bound is out of range, all before any role call.

Only the live-grant refusals are blanket: a handle without the authenticated composition, or one
whose grant is gone, answers the one fixed `NOT_AUTHORIZED` in place of the input's own refusal.
Ordering is per write: `adopt` reads the live grant before it judges the caller key, so a revoked
handle learns nothing about the route, the source or the key it named, while every other keyed write
judges its key before the transaction that reads the grant opens. Every source-import entry point
reads that grant before it interprets the run id, the methodology, the import or the bound.

### Explicit cross-layer consolidation

`consolidate` is the only cross-layer Memory → Knowledge / Cognition path, and it is triggered
explicitly — never on `recall`, `recall_context`, `search`, `assemble_mind_frame`, or
`cognition_read`. `ConsolidateRequest { subject_id, context, max_records, target, idempotency_key,
cursor }` bounds the live subject Memory page to `max_records` in `1..=256`, selects
`ConsolidateTarget::{Knowledge, Cognition, Both}`, carries a mandatory caller key of
`1..=128` control-free bytes, and accepts the opaque keyset `cursor` a previous report's `next_cursor`
answered. `Mind::consolidate(&ConsolidateRequest)` answers
`ConsolidateReport { items, settled_knowledge_ids, superseded_knowledge_ids,
settled_cognition_ids, escalations, has_more, replayed, next_cursor }`, where `next_cursor` is
present when `has_more` is set and each `ConsolidateItemOutcome` is
`KnowledgeDistilled { entry_id, cited_record_ids }`,
`KnowledgeSuperseded { entry_id, superseded_entry_id, cited_record_ids }`,
`CognitionAppended { record_id, cited_ids }`, `Escalated { escalation }` (carrying
`ConsolidateEscalation { rationale, cited_ids, proposed_action }`), or `NoChange`.

`SpiMindWorkflows::consolidate` owns the provider phase and writes nothing. Its binding leg
consists of `WorkflowBinding::consolidate_snapshot` — one read transaction under live `recall`
coverage for the request's placement and space-wide `knowledge_read` and `knowledge_write`
admission required before any provider call, serving the
bounded live subject Memory page (one extra record past `max_records` yields `has_more`), live
non-spec non-carrier Knowledge entries, the carrier's current-view cognition records, the derived
`MindState` summary when present, and the carrier revision — and `WorkflowBinding::consolidate_vectors`,
which reads stored `memory_embedding_vectors` rows for that page under the embedder's serving
identity and expected page facts (a moved page refuses `RevisionConflict`). Both have refusing
`CapabilityPortMissing` defaults and are not gated behind the `deliberation` feature. With a
serving embedder identity, record texts are embedded outside any transaction and records are
grouped by greedy cosine clustering, preferring stored `memory_embedding_vectors` rows and falling
back to the fresh embeddings from the same call when stored vectors are absent or unavailable; a
missing embedder, absent serving identity, or `EmbeddingsUnavailable` degrades to deterministic
lexical-overlap clustering.

The Reasoner is called once with the composed three-layer `mindcore-consolidate-v1` system prompt
(`compose_consolidate_prompt`, `builtin_consolidate_modules`) and a `user_payload` carrying the
clusters (record ids, verbatim live text, revisions), live Knowledge summaries and revisions,
current cognition, derived `MindState`, and the request's subject, context, target, and record
bound. The closed reply is `{ "items": [...] }` of 1..=32 items, each strictly one of
`distill_knowledge` (non-empty `canonical_name`/`summary`, `entry_type` `"fact"`, one or more
admitted live record ids in `cited_record_ids`, optional admitted live non-spec non-carrier
`supersedes_entry_id`), `append_cognition` (a complete reasoner-provided `record` whose
`basis.evidence` ids equal non-empty admitted `cited_ids` and which passes
`validate_cognition_record`), `escalate` (non-empty `rationale` plus admitted `cited_ids`), or
`no_change`. Unknown actions, extra properties, missing fields, target-mismatched actions,
unadmitted or fabricated citations, spec/carrier ids, and invalid cognition records fail the
whole reply closed with zero proposals. A distilled entry receives a deterministic
`ke_consolidate_<hash>` id over space, subject, caller key, and item index, status `confirmed`, a
`memory:<first cited record id>` `source_anchor`, and `extensions.mindcore` provenance
(`consolidated_from_record_ids`, `consolidation_methodology`, `consolidation_key`).

Every item passes `DomainLens::validate_proposal` with `ProposalDraft::Consolidate`; write-producing
items pass `PolicyHook::evaluate_settlement` with `SettlementDraft::ConsolidateKnowledge` or
`ConsolidateCognition`. With a `Reasoner` installed and `policy_hook: None`, `BoundedAutoPolicy`
accepts validated items; `HumanReviewPolicy` turns each into an `Escalated` item with
`proposed_action` and writes nothing; `PolicyDecision::Reject` refuses `PolicyRejected` with zero
writes. `escalate` and `no_change` settle nothing and are not policy-held.

`Mind::consolidate` applies a target-specific pre-provider write-mode guard before any embedder or
Reasoner call: `ReadOnly` refuses `READ_ONLY_SECONDARY` for every target; without a bound journal
publisher, `SharedSqlite` admits `ConsolidateTarget::Cognition` (matching `cognition_append`) and
refuses `READ_ONLY_SECONDARY` for `Knowledge` and `Both` (matching `knowledge_put`/
`knowledge_supersede`), while `ReadWrite` admits all targets; with a bound publisher, only
exclusive `ReadWrite` is admitted. It settles each proposal sequentially through the public write
boundaries only: `knowledge_put` for a distilled entry, `knowledge_supersede` for a named stale
entry after its successor commits, and `cognition_append` under `expected_carrier_revision` CAS —
the first append uses the snapshot's `carrier_revision` carried through `ConsolidatePlan` (not
re-read after the Reasoner), each subsequent append uses the revision the prior append returned,
and a stale revision refuses with zero further writes. No private bypass exists: Write Lint,
live-citation checks, live `knowledge_write` admission, and per-write receipts remain those
boundaries' own, and the public `knowledge_put` / `knowledge_supersede` exclusive-`ReadWrite`
guards are unchanged. Per-item keys are deterministic
(`<key>:consolidate:<index>:<leg>`, hashed when the composed key would exceed the key domain),
and items settle in separate transactions rather than one plan-wide `BEGIN IMMEDIATE`. Before any
provider call, the top-level `mindcore.consolidate` receipt is probed under the caller's key and
the JCS SHA-256 digest of `{space_id, subject_id, context, max_records, target}`: a matching
committed receipt replays the recorded report with `replayed: true`, zero provider calls, and
zero writes; a different digest under the same key refuses `IDEMPOTENCY_CONFLICT`. The full
report is recorded as a committed receipt only after all items settle; a mid-plan refusal returns
that refusal without reporting success, and an uncertain receipt commit answers
`OUTCOME_UNCERTAIN`. A same-key retry after an earlier leg committed first reads the committed
per-item leg set (`knowledge_put`, `knowledge_supersede`, `cognition_append` receipts across the
bounded item indices) and compares it with the current plan's leg set before settling any item: if
the plan drops an already-committed leg (including a dropped `knowledge_supersede` or
`cognition_append` leg, or a replacement with a non-writing item), the retry fails closed with
`IDEMPOTENCY_CONFLICT` (`details.reason = COMMITTED_LEG_MISSING`) and writes nothing further. When
the leg set matches, committed legs replay cleanly when the Reasoner output matches (no duplicate
writes); changed record or entry content still fails closed with `IDEMPOTENCY_CONFLICT` (no data
corruption; a new key is required).

### Idempotent writes and receipts

Every receipted export takes the caller's own key: `capture`, `review` and `absorb` carry it as the
request's `idempotency_key`, `adopt` as the adoption request's, `knowledge_put`,
`knowledge_put_carrier` and `write_document` as their third argument or request id, and
`knowledge_supersede` and `knowledge_revoke` as their final argument — one
`1..=128`-byte, control-free domain, refused `InvalidInput` before any transaction opens, so a
refused key writes no receipt, intent or row. The key's identity is the handle's authenticated
principal, the opened Mind, the operation and the key, so one principal's key in one Mind is one
logical write: two principals use one key independently, and the same key in two Minds is two
writes. `ensure_subject` is deliberately outside that set: it is naturally idempotent, takes no
caller key and answers no `WriteReceipt`. `freeze` and `unfreeze` are also outside the
`WriteReceipt` wrapper set, but their SPOKE request DTOs require `idempotency_key` and they answer
their own response types.

A write answers the receipt it settled, not only its record. Inside the write's own transaction the
gate probes its receipt store before writing — `memory_receipts` for the Memory writes and for
`knowledge_put`/`knowledge_put_carrier`/`knowledge_supersede`/`knowledge_revoke` (`knowledge.adopt`
for an adoption), `write_intents` for a document — under the RFC 8785 JCS SHA-256 digest of the
request, reusing the one canonicalization the served surface uses. The same key carrying the same
request replays one record and the receipt it holds (`replayed: true`) and writes nothing; the same
key carrying another request answers `IdempotencyConflict`, with `details.reason =
"REQUEST_DIGEST_MISMATCH"` on the Knowledge paths. `knowledge_supersede` and `knowledge_revoke`
return `KnowledgeRetireOutcome` (`entry_id`, `revision`, `superseded_by`, `receipt` and `replayed`),
run `ensure_writable()` (refusing `READ_ONLY_SECONDARY` under `SharedSqlite` and `ReadOnly`), admit
live space-wide `knowledge_write` before probing the receipt, and refuse reserved document entries
(`spec.` id or `spec` entry type, including a `knowledge_supersede` target), registered carriers,
self-supersede, missing or already-retired entries, and `StoredRevisionStale` without writing. A
Memory write whose receipt is still in flight answers `OutcomeUncertain` (`retry_class: uncertain`),
and a document write that published nothing and holds no receipt answers `RevisionConflict` with
`details.reason = "WRITE_UNSETTLED"`; both are resolved by repeating the same request under the same
key, never by a blind retry, and neither is ever reported as committed.

Every write answers that receipt from the write itself: `capture_with_receipt`,
`review_with_receipt`, `absorb_with_receipt` and `adopt_with_receipt` return the response, the
receipt and the replay flag together, the plain `capture`/`review`/`absorb`/`adopt` delegate to
them, and `write_document_with_receipt` returns the gate's entry with its replay flag while
`write_document` delegates to it. Capture resolves the authorized subject and placement inside the
same immediate-write transaction and reads the committed row back before it commits; review resolves
the candidate inside the staging transaction and reads the settled row back before its settlement
commits; adoption already files its receipt in the write transaction and returns it. The document
gate answers its own flag the same way: the call that wrote the receipt reports `false`, and only
a same-key resend of a terminal receipt that already stood on arrival reports `true`. A resend that
settles its own pending attempt reports `false`. No answer re-probes `memory_write_receipt` or
`document_write_receipt` after the write is durable, so a committed write is never followed by a
refusal for an answer the write itself produced — including a `drop` decision, a capture the
classifier empties, a recovered in-flight settlement and an `OUTCOME_UNCERTAIN` replay.

`memory_write_receipt(operation, key)`, `document_write_receipt(key, digest)` and
`knowledge_write_receipt(key, digest)` read one receipt back under the handle's own Mind and
principal. Each runs the handle's live Mind admission first, so a handle whose last grant is revoked
or missing answers the fixed `NOT_AUTHORIZED` before any receipt row is read, and a plain
`Mind::open` handle, which carries no authenticated frame, answers the same refusal.
`memory_write_receipt` also requires the live capability the queried operation's own write path
requires — `capture`, `review` + `records_write`, `knowledge_write`, or the adoption pair
`knowledge_write` + `knowledge_read` — on the same deferred transaction that reads the row, so a
caller left holding only an unrelated grant in the same Mind reads no receipt, and an operation
name this surface never filed is refused `INVALID_INPUT`. For `memory.capture` and
`memory.candidates.review` a retained receipt's coverage is resolved from the stored result itself:
the capture result's candidate, or the candidate the review consumed (`memory_candidates.consumed_by`
names the receipt), provides the subject and the immutable capture placement, and the lookup admits
a space-wide grant or a live grant on that same subject with the placement's shared and context
coverage — a live grant on another subject never admits it, and a record's later scope never shifts
a review receipt away from its candidate's placement. A retained result that names no resolvable
subject — pending, failed, or a capture that classified nothing — keeps the space-wide requirement,
so it answers no subject-scoped grant rather than guessing a subject. A key with no retained row —
never used by this principal, used by another, or reclaimed — names no subject, so before it answers
`unknown` the lookup requires at least one live grant of this principal carrying the queried
operation's capabilities, whatever its subject: a caller holding only an unrelated grant is refused
`NOT_AUTHORIZED` instead, and existence and digest stay undisclosed either way. A supplied digest
that disagrees with the stored one is the same `IdempotencyConflict`. The Native Shell boundary
(`native-shell-module.md`) projects both stores into one `WriteReceipt` and `WriteProvenance` shape
— `principalId`, `mindId`,
`operation`, `artifactIds`, the committed revision and the authority's timestamps — so a caller reads
the same fields whichever store holds the row.

### Typed provenance on capture

`Capture.extensions` carries the capture anchor under `extensions.mindcore`, typed by an optional
`provenance_kind` (`document_span` when absent, `conversation_ref` or `manual_note`). The capture
path validates it before staging any candidate and refuses `InvalidInput`:

- `document_span`: non-empty `source_id` plus an object `quote_span` with `{start, end}` or
  `{byte_start, byte_end}` unsigned integer coordinates and `start <= end`. Extra members ride
  beside the coordinates (a full document anchor's `document_ref`, `version`, `section_id` and
  `span_digest`, an ingest claim's `as_of` and `facts`), while `{}` or any object without a valid
  coordinate pair is refused with `details.reason = "PROVENANCE_INVALID"`; a missing anchor keeps
  `details.reason = "SOURCE_ANCHOR_REQUIRED"`. The stored anchor is the existing
  `{schema_version, source_id, span, extensions.mindcore.quote_span}` shape with `span` derived
  from the coordinate pair, so earlier document captures stay byte-identical.
- `conversation_ref`: non-empty `conversation_id`, `turn_id` and `message_id`, stored under
  `source_id` `conversation:<conversation_id>` with those three members under
  `extensions.mindcore` and no `span` or byte coordinates.
- `manual_note`: non-empty `author_id` and `note`, stored under `source_id` `manual:<author_id>`
  with those two members under `extensions.mindcore` and no `span` or byte coordinates.

A non-document kind that also names `source_id`, `quote_span`, `start`, `end`, `byte_start` or
`byte_end` in the namespace is refused `InvalidInput`. Batch capture items keep their item-level
`source_id` and `quote_span` and validate the same coordinate pair. Frame anchor verification
treats only `document_span` as a file anchor: `conversation_ref` and `manual_note` records pack
without a source-document read or verifier call, and release revalidation checks their recalled
body, revision and anchor rather than asking a file verifier. The deliberation proposal gate
accepts all three typed kinds as carrying an anchor and still refuses anchor-less or malformed
records.

### Adoption and document write

`adopt` is composition over the served adoption port, not a second copy path. The handle requires
the request's `source_scope_id` to equal its bound route and its `destination_scope_id` to equal the
opened Mind; a mismatch is the one fixed `NOT_AUTHORIZED` before the service is called — the same
refusal the direct port answers `NOT_FOUND` for a mismatched source — so the request is never
rewritten and the caller learns nothing about the configured route. The port then runs the one
transaction that admits the caller, probes the request key's receipt, resolves the registered
destination, walks the retirement chain to its live terminal, applies the create-only occupancy rules
and writes the anchored copy. Source identity, the anchor triple and the repeat answer are the port's
own: the same key replays the recorded adoption, and a distinct key aimed at a copy that already
exists answers `already_present`. A retired source copies from its terminal under that terminal's id
and revision.
A zero `source_revision` is refused as `INVALID_INPUT` only after that transaction's live grant
check, so a handle whose grant was revoked answers the one fixed `NOT_AUTHORIZED` for a bad
revision exactly as for a good one, before any source or destination row is read.

`write_document` is the same gate an import reaches, for one source instead of a batch, and its
request id is the write's idempotency key. Write Lint runs over the document bytes before the
single-put gate, with the same content-floor, secret-leak and illegal-control-character rules as
the batch import; documents are not subject to the 64 KiB capture ceiling. The gate reports
whether this call wrote the receipt or replayed one: `write_document_with_receipt` carries that
flag beside the entry, a first write
answers `false`, and only a same-key resend of a terminal receipt that already stood on arrival
answers `true`. A resend that settles its own pending attempt answers `false`; the flag is never
inferred from a receipt lookup before the write. The source
becomes one `DocumentItem` by the same constructor the import uses — the reserved `spec.` label is
checked first, the exact UTF-8 text travels in the canonical envelope — and then runs the split's
single-put gate on the split the retained port already holds. It calls neither `knowledge_put` nor
raw SQL nor a document-specific writer. The gate's answer carries
`entry.extensions.mindcore.write_receipt`, so the same request id replays the receipt rather than a
second version; an unnamed base is a create and cannot replace an occupied id, and a named base
must be the live version. A document is not a knowledge row, so the live row list keeps its own
contract and does not carry it.

### Admitted search and keyset pagination

The public search signatures are:

```rust
pub async fn Mind::search(&self, query: &str, limit: usize) -> SpokeResult<Vec<SearchHit>>
pub async fn Mind::search_with_vector(
    &self,
    query: &str,
    vector: mindcore_spi::VectorQuery,
    limit: usize,
) -> SpokeResult<Vec<SearchHit>>
```

`search(query, limit)` adds no ranking implementation. The handle takes the retained port's
`layered_read`, resolves the Mind's registered collection, runs the port's `ensure` — the published
heads are adopted and every lagging document is brought current before anything ranks it — and
calls the served read's admitted search under the handle-bound scope. When the handle's
`MindProviders.embedder` is configured and its `identity()` returns `Some`, the query text is
embedded through `embed_batch(&[query.to_owned()])`; the returned vector must be exactly one
vector matching the identity's declared dimension and finite/non-zero components, and the pair
`VectorQuery { vector, identity }` activates the lexical plus vector hybrid ranking. When no
embedder is configured, `identity()` is `None`, or the embedder answers `EmbeddingsUnavailable`,
the same call uses the existing lexical path unchanged; a malformed or failed embedding with a
declared identity refuses as an internal provider failure. `search_with_vector(query, vector,
limit)` supplies the `VectorQuery` explicitly without calling the embedder; a vector whose length,
identity dimension, or components violate the retrieval channel's rules is `INVALID_INPUT`.

Discovery admits the candidate set, the set is pinned before ranking, only admitted sections are
ranked, and every hit is re-derived and re-authorized. Loss of the caller's own grant, a moved
projection or a lagging document keeps the underlying read's own refusal; an already-withheld
document is never admitted, so it is omitted from ranking and the query may answer no hits. A zero
limit is the caller's `INVALID_INPUT` before any read; the facade invents no hit.

Memory pages carry the memory adapter's own bound, not a page size shared with Knowledge: every
memory read's page member — `recall`'s `max_items`, a record list's `limit`, a candidate or grant
list's `limit` — is that adapter's `max_page_size`, `1..=100`, checked by the adapter that answers
it, and the facade neither widens nor re-validates it. The `1..=512` bound below is the Knowledge
collection's.

`knowledge_list_page(limit, cursor)` pages the same live, non-document rows `knowledge_list` lists
— both apply the caller-scoped disclosure predicate, so a withheld row is absent from both — in
`entry_id ASC` order, through the store's one keyset helper on one read transaction. The predicate's
`viewpoint` is the authenticated caller's own principal id, the identifier an `owner-private` row's
`owner` names: the caller's own private rows are disclosed and every other principal's stay absent.
A handle opened without the authenticated composition has no caller, so its list reads
viewpoint-free and withholds every `owner-private` row — the one place the facade's admitted set is
explicitly narrower, never a guessed viewpoint — and the page itself answers `NOT_AUTHORIZED`, since
a bare handle has no cursor identity. It exists because the bounded list keeps its own
contract: the bound counts the collection's live non-document rows before disclosure, so a Mind
holding more than 512 live rows answers `COLLECTION_OVER_CAPACITY` for every caller even when that
caller's admitted set is far smaller; a page is `1..=512` rows and zero or more than 512 is
`INVALID_INPUT`. The cursor is
`{ principal_id, space_id, collection, predicate_digest, after_entry_id, snapshot_digest }`: the
caller, the Mind, its collection and the JCS SHA-256 of the admitted `Scope` it was issued under,
plus the collection's snapshot digest. That digest folds the admitted collection's
`(entry_id, revision)` sequence and the `(grant_id, revision)` pairs of the live grants that cover
`knowledge_read` at the instant admission sampled — the same selection and instant the admission
used, so the cursor binds the authority state it was issued under. That digest is a BLAKE3 digest
truncated to its first 16 bytes and written as 32 lowercase hex characters, the `kp1.` codec's
existing form. Continuing another Mind's or another caller's page, or continuing after a row, the
predicate or the live covering grant selection moved, answers `CURSOR_INVALID` — never a silent
restart or a skipped row. The snapshot digest is retained for exactly that: an entry-id cursor alone
cannot see inserts, deletes or revisions between pages, and a covering grant that expires leaves the
live selection even though its stored row and revision stay put. Document cards are not rows; they
reach search and the view surface, and neither the list nor its page silently adds them.

### Retired rows and supersession history

`knowledge_list_retired(limit, cursor)` pages this Mind's retired non-document rows — rows whose
stored `superseded_by` or `revoked_at` marker is set — in `entry_id ASC` order through the store's
`knowledge_list_retired` helper on one read transaction. Each row carries `entry_id`, `revision`,
`superseded_by`, `revoked_at` and the decoded payload. The predicate is the same caller-bound
disclosure set the live list applies, so a withheld retired row is absent, and a `spec` row is
never listed. `limit` is `1..=512` and outside it is `INVALID_INPUT`. Its opaque cursor is `kr1.`
and names `{ principal_id, space_id, collection, predicate_digest, after_entry_id,
snapshot_digest }`: the caller, the Mind, its collection, the JCS SHA-256 of the admitted `Scope`,
and a BLAKE3 snapshot digest folding the admitted retired `(entry_id, revision)` pairs and the
live covering `knowledge_read` grant revisions. Continuing another caller's, Mind's, collection's
or predicate's page, tampering with the cursor, or continuing after a retired row or covering
grant moved answers `CURSOR_INVALID` — never a restart or skip. Admission is live `knowledge_read`
at the read instant; the transaction writes nothing and is safe under `AccessMode::ReadOnly` and
`AccessMode::SharedSqlite`.

`knowledge_history_chain(entry_id)` walks the persisted lineage of one entry over one read
transaction: reverse `superseded_by` links to its predecessors, then `superseded_by` links to its
successors, oldest first. Each node carries the stored row's `entry_id`, `revision`,
`superseded_by`, `revoked_at`, decoded payload and its retained revision checkpoints (ascending,
with the live revision). At most 32 edges are followed from the requested entry, backward and
forward sharing the one budget; a repeated id sets `cycle` and a walk stopped at the bound with
another edge remaining sets `truncated`. A missing or hidden entry answers
`KNOWLEDGE_ENTRY_NOT_FOUND` and a hidden hop never enters the chain. When several predecessors
point at one entry the walk follows the smallest `entry_id`. Admission is live `knowledge_read`;
the transaction writes nothing and is safe under `AccessMode::ReadOnly` and
`AccessMode::SharedSqlite`.

These are kernel-native in-process reads. The SPOKE wire `HistoryPort` (`history.revisions.get`,
`list`, `diff`) still refuses every superseded or revoked entry row as `NOT_FOUND` and exposes no
retired-list or lineage operation, and `knowledge_list_retired` excludes `spec` document rows;
document deletion tombstones remain reachable only through the document history and
delete-document paths. Tombstone replay parity on the SPOKE wire is therefore documented as
unsupported rather than claimed.

### Pinned knowledge in a context pack

`recall_context`'s Knowledge slot is not the bounded list. Its snapshot pins the caller's admitted
Knowledge set and retains no entry: `RecallSnapshot.knowledge` is a `KnowledgePin` carrying one
snapshot digest and the admitted row a supplied cursor named, never a materialized collection. The
release then runs in one transaction — it re-reads the Memory page, walks the admitted Knowledge
sequence in keyset pages of the plan's size, packs whole entries into the bytes the records left,
and folds the same digest definition the snapshot used. Only after the digests agree does it commit
the fills or answer the pack, so a pin costs `O(1)` retained rows and a release retains at most one
plan page of decoded entries plus the entries the byte budget admits: `O(page_size + max_tokens)`,
independent of how large the collection is. The `ContextPack`'s bytes, its packing rule (whole
items, one token per UTF-8 byte, a non-fitting item skipped, never cut) and its provider-free
ranking are unchanged; only the slot's source moves off the bounded list.

The registered cognition carrier (`minds.carrier_entry_id`) is excluded from the Knowledge slot on
every path — plain, cursor, ranked and their follow-up passes — so its bytes never enter
`KnowledgeSlot.entries` or `tokens_used` and never force a consumer to filter non-fact rows. The
exclusion does not change the snapshot digest: the pin and both release paths still fold every
admitted live non-document row including the carrier, so a `knowledge_list_page` cursor keeps
continuing a pack in both directions and `RevisionConflict` detection stays exact. The carrier
remains readable through `knowledge_get(carrier_entry_id)` and `cognition_read`, and
`knowledge_put_carrier` is unchanged.

`KnowledgeReadPlan { page_size, cursor, knowledge_reserve }` is that read's plan. `page_size` is
the release's page step and is `1..=512`; a size outside the bound is the caller's `InvalidInput`,
refused before any ranking or release — by a binding that takes the plan, at its own boundary, or
by the pin that opens the snapshot. `knowledge_reserve` is an optional byte reserve for Knowledge
(`Option<usize>`, clamped to `max_tokens`): when omitted, the pack allocates a 50/50 split with
bidirectional water-filling so unused bytes on either the Memory or Knowledge side flow back to
the other side. When a non-empty `query` is supplied, Knowledge release tokenizes it with
`mindcore_base::tokenize` (CJK and ASCII, capped at `MAX_QUERY_TERMS = 128`) and selects candidates
with `BoundedRankedSet`, ordered by `(score DESC, entry_id ASC)` for packing; the pin digest always
folds every admitted row in strict `entry_id ASC` order so digest equality stays invariant across
queries. `cursor` is the opaque cursor a previous `knowledge_list_page` answered;
a plan without one starts at the first admitted row, and a plan without a size reads the maximum.
`Mind::recall_context(&Recall, max_tokens)` keeps its signature and runs that default plan;
`Mind::recall_context_with_plan` is the same read under an explicit one. A cursor chooses where
packing starts, never what the pin covers: the digest always folds every admitted row, so the
release re-reads the whole sequence. A page cursor continues a pack after its row; a pack answers a
budget-cut `ContextPack`, not a page, and issues no cursor of its own. The pack's Memory leg keeps
`recall`'s own `max_items` bound (`1..=100`); only the Knowledge page step is `1..=512`.

The plan's cursor is `knowledge_list_page`'s, in both directions: the two reads share one snapshot
digest, one predicate digest and one codec — the page lists the carrier while the pack excludes it
from packing — so a page's `nextCursor` continues a pack and a pack's cursor is one a page issued.
Its bindings and refusals are therefore the page's too — another Mind's, another caller's, another
collection's or a malformed cursor, a changed predicate, or a snapshot whose rows or covering
grants moved answers `CURSOR_INVALID`, never a silent restart or a skipped row. A handle opened
without the authenticated composition has no admitted viewpoint: with a cursor it answers
`NOT_AUTHORIZED`, as its page read does, and without one it packs the viewpoint-free collection,
withholding every `owner-private` row.

Release revalidation is the release's, not the provider's, and it covers the Memory page as well:
the pinned `(entry_id, revision)` page facts and the Knowledge pin are compared on the release
transaction, so a page that moved, an admitted Knowledge row or covering `knowledge_read` grant that
moved, or a knowledge admission that disappeared while providers ran answers `RevisionConflict`
with its retry class rather than a partial or stale pack. The bounded `knowledge_list` is untouched
and keeps its own 512-live-row `CollectionOverCapacity` refusal; `knowledge_list_page` and this
slot are the paths past it.

### The `review` fold

`review` answers the settled receipt, not a stage. Inside one `BEGIN IMMEDIATE` it reads the
candidate's consumption status as metadata and then distinguishes fresh work from a replay.
Fresh work — a pending or absent candidate — reads the candidate through the adapter's
`get_candidate`, whose withhold refuses while any intent of the candidate's subject is
unsettled, the refusal fresh reviews always answered. A consumed candidate can only be a
replay or a retry of a still-pending receipt, and a receipt is not subject content: the
withhold must not gate it, so its `expected_revision` is derived as metadata — exactly one
less than the consumed revision, because consumption is a candidate's only revision bump.
That is what lets a settled key's replay reach the adapter's probe no matter what else in the
space is unsettled, whether another of the same subject's intents or another subject's in the
same space. Admission does not move: `review_candidate` authorizes the write, probes the
receipt first and applies every fresh-work gate on its own, and a replay is digest-identical,
so either path only rebuilds the original `expected_revision`.

When a handle carries **no** journal publisher (`with_journal_publisher` was never called),
`review`, `review_with_receipt`, `dismiss_candidate`, `update_record` and `delete_record` run in
pure-SQLite mode:

- Access-mode gating uses `ensure_sqlite_writable()` instead of `ensure_writable()`, so fresh
  review, dismissal, record update and record deletion execute under both `AccessMode::ReadWrite`
  and `AccessMode::SharedSqlite`
  (serialized through SQLite WAL, `BEGIN IMMEDIATE` and `busy_timeout`), while
  `AccessMode::ReadOnly` still refuses `READ_ONLY_SECONDARY`. On the connection handles
  themselves, `ConnectionLease::ensure_writable` and `ConnectionHandle::ensure_writable` delegate
  to `ensure_exclusive_writer` and admit only exclusive `AccessMode::ReadWrite`;
  `ensure_sqlite_writable` keeps admitting `ReadWrite` and `SharedSqlite` and refuses `ReadOnly`.
- When a handle **does** carry a journal publisher (such as `journal_dir(root)`), all five
  methods keep `ensure_writable()` and refuse `READ_ONLY_SECONDARY` under `SharedSqlite` and
  `ReadOnly`.
- Inside the single `BEGIN IMMEDIATE` transaction, a fresh `JournalPending` stage settles
  immediately via `adapter.settle_journal` — marking the intent `applied`, scrubbing `targets` and
  committing the receipt — and reads the committed receipt back before the transaction commits.
  No external projection file is written, no pending journal intent survives the call, and pending
  candidates remain invisible to `recall` and `recall_context` until reviewed.
- A retained unsettled receipt (for example, one left `deferred` or pending by an earlier
  publisher-bound run) is **never** silently settled without a publisher: it continues to answer
  `OUTCOME_UNCERTAIN` until a publisher-bound `ReadWrite` handle recovers it.
- `create_record`, `promote_record` and multi-step `ingest` stay exclusive `ReadWrite`-only and
  still require a bound publisher. `update_record` and `delete_record` settle fresh work in one
  `BEGIN IMMEDIATE` transaction under live `records_write` admission, preserving
  `expected_revision` (`RevisionConflict` on a stale revision) and idempotent receipt replay.
- Admission is unchanged: a caller with no live grant in the Mind is refused `NOT_AUTHORIZED`; a
  live caller lacking `review` (or `review` + `records_write` for `review`) is concealed as
  `NotFound` on `Coverage::Candidate`; a revoked handle refuses the next call immediately.
- Mixing pure-SQLite `review(promote)`, `update_record` or `delete_record` with a later
  publisher-bound `update_record`, `promote_record` or `delete_record` on that same record hits
  `journal_dir`'s predecessor compare-and-swap check, because no on-disk `records/<id>.md` was
  created by the pure-SQLite write.

The fold reads the staged intent on the same transaction and publishes the owed targets off
the async worker — the publisher writes and fsyncs synchronously, so it runs on the blocking
pool while nothing commits and unrelated executor work stays schedulable. The staging
transaction moves into the blocking task and comes back with the result, so a caller that
drops the review future can never release the writer before the started publication ends: a
same-key retry's transaction queues behind the first one's rollback, and two attempts never
publish side by side — **before the staging is durable**: a refused publication rolls everything back — no record row, no intent,
a pending candidate — and the same idempotency key can be repeated, with the publisher's own
`SpiError::Settlement` refusal traveling unchanged. Only after a successful publication does
the staging commit; settlement then runs on a second transaction, and any failure from there
answers `OUTCOME_UNCERTAIN` because durable work may be outstanding. A receipt already settled
is replayed as it is.

The `OUTCOME_UNCERTAIN` recovery contract: the caller repeats the review with the same
candidate, decision and idempotency key. When the probe meets the key's receipt still
pending, the repeat does not stop at the uncertain answer — it continues the fold: publishes
the intent's targets and runs the settlement leg, so a repeat actually settles the receipt
and answers it committed. `OUTCOME_UNCERTAIN` remains the answer for a settlement that fails
again, and a receipt already committed replays as the settled answer. The ordering differs from the served
surface deliberately: the served caller holds the receipt protocol that resolves
`OUTCOME_UNCERTAIN` over a staged record; the facade's caller does not, so a failed publication
leaves no record to resolve. The cost is an orphan published file when the process dies
between publication and the staging commit.

`journal_dir(root)` confines every target to its canonical root, and the root is the host's:
it must exist — durable — before the first publication, because the entry that names it lives
in its parent and only the host can establish that durability. Creating the root writes an
entry in its parent, so the host makes it durable by syncing the parent, exactly as the
example does. A missing root is refused with
the requirement named, and the publisher never creates it. Everything the publisher creates
is beneath the root. A target path that is absolute or carries `..` is refused before its
first byte; what remains is canonicalized — a parent resolving outside the canonical root
through a symlink below it is refused before anything is created or written. At the target
file itself no symlink can redirect the write: the bytes are written to a temporary file
created exclusively in the same directory and renamed over the target atomically, so a symlink
at the target is replaced rather than followed — refusal applies instead to a symlink at the
temporary name. Durability syncs the target's file, then every directory beneath the root the
publication created or wrote into, deepest first, ending at the canonical root itself — the
chain is computed from the target's resolved parent, because a symlink inside the root can
redirect the write and only the resolved chain carries the real parent of every dirtied entry;
a pure function of the target's path and the tree's symlinks, so a retry can never be weaker
than the attempt that failed. Syncing a
directory opens it for reading, so the host must grant read on the root and everything beneath
it; ancestors above it need only traversal — a write-only journal root cannot be published,
because the sync that must precede settlement would be refused for a reason the write itself
never hit. A residual
window is documented rather than hidden: a hostile writer that replaces a directory beneath
the root with a symlink *after* the canonicalization check but during the write can redirect
that write, because canonicalization is resolution-before-write, not a filesystem lock. The
publisher trusts the host's tree for the duration of one publication; a host that cannot trust
its own journal tree has no filesystem-level defense the publisher could add.

### `deliberate` without a subject

The facade's `deliberate` names a target and evidence only; it takes no `subject_id` and never
chooses one. The request carries no subject, so the snapshot serves no memory page — a verdict can
cite evidence and existing cognition records only, and a `record_ids` entry naming a memory record
is refused as not visible — and the two checks the subject-level path runs over the subject run
over the whole space instead: a space-wide live `recall` grant is required, and any unsettled
intent in the space withholds the commit, whichever subject it belongs to. The record it settles
stamps the Mind's id as `assessment_context.context_id`. The served `deliberate`, which still
carries `subject_id`, takes the subject-level path unchanged.

`create`, `list` and `get` remain the only registry entry points. The facade adds no write path
and moves no validation point: every write still goes through the existing adapter/repository
boundary, and the cognition module keeps its single persistence validation inside `write_entry`.

### `cognition_read`

The carrier is read on the collection the row resolved at open — the read is bound to the
admitted Mind, and nothing the caller says can point it at another collection — and derived in
the facade; nothing is persisted. The derivation runs once: the validated record vector
`derive_mind_state` owns is projected into the wire `MindState` and moved into the answer, so
no second extraction pass copies the carrier's history. A carrier that holds no current-view
record yet — every Mind until its first judgment — answers `None`, not a refusal: a Mind
without a judgment is a state, not an error. After one record, the read answers the carrier's
current-view records and the derived `MindState` named by the Mind's id. The read applies no
disclosure predicate — see "The facade is convenience, not a sandbox" below: an `owner`-private
carrier answers its records here, as `knowledge_get` returns the same carrier verbatim.

### Source import and production runs

`import_documents` is composition over the gate, not a second write path. After live batch
admission, Write Lint runs over every declared source's bytes and refuses a secret, blank or
placeholder-only text or illegal control character with `WRITE_LINT_FAILED` before any declaration
or document is written; `import_source_documents` shares the same boundary. Each source becomes a
`DocumentItem` whose bytes are a canonical source envelope: a deterministic document carrying the
exact UTF-8 source as base64 in one fenced block, so ordinary text, CRLF, lone CR, trailing
whitespace, fence text and non-ASCII never reach the document grammar. The batch is validated and
declared before the gate's one decision point, so an invalid batch publishes nothing and the same
identity and bytes replay from the same receipt. A declaration recorded under the envelope's first
version replays in that version: the facade re-encodes the same sources in the recorded format and
reaches the retained receipt only when that encoding is exactly the recorded digest, so changed
bytes still conflict. The batch binds `request_digest` once — it folds
the item digests it just computed rather than re-encoding any payload — and answers that digest, so
the result names the operation the receipt was written under.

An import is **create-only**: every item carries `base: None`, so a new batch or `correction_round`
cannot replace an occupied `entry_id`. `correction_round` changes the request identity, not the
version fence — the store refuses the create and leaves the existing version alone. Changing a
source therefore means a new id; replaying one means the original identity and bytes.

A source id is refused before any envelope exists when it does not carry the reserved `spec.`
prefix with a nonempty suffix, exceeds 200 bytes, or contains whitespace, a control character, or
a `---` / `~~~` delimiter. The gate's own label rule is unchanged and still answers
`DOCUMENT_LABEL_INVALID`; the envelope domain is checked first, so a stored document is never
written for an id its envelope cannot round-trip.

`read_document` re-admits the caller through the scoped history face, then verifies the envelope
header, its canonical decimal `length`, the base64 payload and UTF-8; any other stored form answers
`InvalidInput`. Both operations refuse a handle without the authenticated composition with the fixed
`NOT_AUTHORIZED`, and the live grant is read before the request is interpreted.

A committed import can be unreadable. The gate commits its receipt and the Git head, then writes
each published document's disclosure row outside the publication fence; when that step fails it
keeps the committed answer, and `read_document` later answers `NotFound` for a source the receipt
calls committed. Replaying the exact original identity and bytes is the repair the gate already
owns: its replay path re-runs the metadata step for the same committed answer, republishes nothing,
and creates no new version. The repair is **best-effort** by construction — the replay answers the
unchanged committed receipt whether or not the row write lands, so a repeated exact import can
answer `Committed` again while the pinned read still refuses. The host therefore confirms the same
pinned versions are readable before continuing, and stops and escalates when they stay unreadable
rather than resending under a new identity. The facade states the state rather than masking it, and
`start_ingest` answers the same `NotFound` until a replay actually repairs it.

`start_ingest` journals a run over documents an import already committed, and the journal is never
evidence. It re-reads the receipt the import named (`request_id` + `request_digest`), requires a
committed receipt, and binds the run to that receipt's **complete ordered** outcome list: the
declared sources must match it one for one, in order, at the same versions. A shortened, reordered,
extended or retargeted projection of the same receipt is a different import and refuses. It then
reads each pinned version back and compares its BLAKE3 digest, and only then writes the run and all
of its chunks in one immediate transaction. The comparison is a single ordered pass over both
lists, so receipt matching stays linear.

A repeated run id is resolved by a plain read before any write transaction opens — the tenant's
writer slot is not taken for an answer it already holds — and the identity is re-checked inside the
transaction, which closes the read-to-insert window. The chunk rows of a new run go in bounded
multi-row inserts inside that same transaction, so a line-dense corpus costs a statement per batch,
not per chunk, and the run stays all-or-none. The manifest is immutable: the same run id with the
same manifest answers the journaled run, a different manifest answers `IDEMPOTENCY_CONFLICT` without
rewriting anything, and a duplicate pinned `(entry_id, version)`, one document pinned at two
versions, or an empty source list refuses before any row is written. The manifest records the
methodology, its `prompt_version` generation, the chunk scheme, both role descriptors, the
settlement policy, the concurrency bound and the exact pinned sources; `prompt_version` defaults to
generation 1 and generation 1 is never serialised, so a manifest written before the field existed
keeps its exact bytes and digest. The persisted report states the manifest's methodology, prompt and
chunk descriptor rather than the values the running build carries, so a rebuilt report reports the
provenance the run was actually produced under.

`resume_ingest` re-reads the receipt its manifest names instead of inferring success from the run
state, so a deleted or non-committed receipt, or a receipt whose committed list no longer matches the
manifest's ordered sources, refuses while the journal keeps its prior state. It writes no document
version and rewrites no run or chunk identity; only the checkpoints and settlement state it already
owns move. Both
`ingest_status` and `resume_ingest` admit through the port's `batch_context` grant read — one
transaction that commits before any row is read — and then read the run and chunk rows on one
connection lease with no explicit transaction and nothing rolled back. `resume_ingest` afterwards
calls `write_receipt`, which authorizes again on its own transaction and commits it before its
lease's intent lookup, so the receipt read is a separate authorization and read, not part of the
journal read. Both answer `NotFound` for a run id this caller never journaled.
`start_ingest` then executes the journaled run under the built-in `mindcore-source-memory-v1`
methodology. The handle must bind the run's extractor and reviewer reasoners and settlement policy
(`with_ingest_providers`), and their descriptors must equal the journaled manifest: a missing,
rebound or unsupported collaborator — or a missing journal publisher — refuses before the first
role call. A fresh start journals its declared run first, so such a refusal leaves that run
`declared` and unadvanced rather than unjournaled; a resume refusal leaves its run exactly as it was.
The journaled manifest is authoritative on resume: a stored methodology this runtime does not serve,
or a stored bound outside the supported range, refuses before any advance. Each unfinished chunk is
extracted and reviewed outside any storage transaction, keeping at most the manifest's concurrency
bound of role calls in flight; every reply is validated against the pinned chunk bytes and
checkpointed as it completes, so a slow later call never withholds an earlier durable one. Accepted
and revised claims settle one at a time through the existing capture, policy and review boundaries.
A policy rejection evaluates the candidate the capture already committed and drops it through that
review boundary, so it consumes the candidate and writes no record; only a model reviewer rejection
bypasses capture. Either refusal is reported with its reason rather than retried into a record.

The report is built only from journal rows and written in the same statement that marks the run
terminal; that statement is the pass's own end marker. `completed` requires complete terminal
accounting, including a durable report; mixed or unresolved work is `partial` or `failed`, never a
success-only projection. A resume that finds every chunk terminal but no report for the ended pass
rebuilds the report from the journal and marks the run terminal, without replaying a provider call or
a settlement. `resume_ingest` continues from the same checkpoints: a completed extractor or reviewer
checkpoint is revalidated and not called again, and an uncertain capture or review reuses its stable
proposal identity and recorded receipt, so no Memory is duplicated. A staged review whose settlement
never committed is finalized by replaying the decision the producer recorded through the existing
`review` operation, which re-checks the caller's live candidate-review and records-write admission and
settles the receipt in place; a revoked caller is refused exactly as a direct review replay refuses.
Produced records are consumed through `recall` and record read. `cognition_read` remains a separate
read of the Knowledge carrier; production writes no Cognition and adds no Memory-to-cognition
projection.

Chunking is a pure function of the pinned bytes under `utf8-lines-v1`: a chunk ends at the first
newline inside the 4096-byte window with the newline kept, and a longer line is cut at the last
code-point boundary at or before the bound. Spans are contiguous half-open ranges with no gap or
overlap, each carries its own BLAKE3 digest, and `chunk_id` is `chunk_` plus the JCS SHA-256 of the
document, version, ordinal, span, digest and chunk version — so reseeding the same source under a
second run reproduces the same chunk identities.

## Non-goals

- The served surface and its many-Mind routing; the wire contract is unchanged — no operation is
  added, removed or renamed and no argument changes.
- The Native Shell module (`native-shell-module.md`), which wraps this facade; the daemon; releases that predate the scoped-knowledge contract.
- Space-level capabilities as a public facade surface; they stay available through the existing
  APIs.
- A second write path, a moved validation point, or any grant widening.
- Subject defaulting: no facade operation chooses a subject for the caller.
- Host provisioning: subject registration, grant administration beyond the `create` row, the
  journal publisher and the model providers are the embedding host's, as on the served surface.

### Admission decisions the spec records

**The facade is convenience, not a sandbox.** An in-process caller already holds the store and
can read any row through it, so the facade does not reproduce the served path's per-principal
routing: a space-wide `knowledge_read` / `knowledge_write` grant reaches the whole Mind collection.
The one disclosure rule the facade does apply is the knowledge list and page's admitted set, under
the authenticated caller's own `viewpoint` (above); `knowledge_get`, the revision read and the
store-level `read_entry`/`write_entry`/`list_entries_in` boundary remain raw, so an entry a
disclosure predicate would withhold is still reachable by id through them. The boundary the facade
composes is the store's own — `read_entry`, `write_entry` and `list_entries_in`, the validation and
revision checks inside them — not the adoption port `put_knowledge_entry`, which is a different
surface.

The same rule binds `cognition_read`. It is a read of the admitted Mind's carrier and applies no
disclosure predicate: an `owner`-private carrier answers its records to a caller the space-wide
`knowledge_read` grant admits, exactly as `knowledge_get` on the same handle returns that carrier
verbatim. The served surface filters the same carrier through
`knowledge_entry_visible_to_viewpoint`; the facade does not, because a predicate on one read of the
carrier while its sibling read returns the same carrier in full would be a claim the facade cannot
keep. Only the list and page bind a viewpoint, and they bind it from the authenticated caller —
never from a request.

**Reflections are off.** Every handle builds its adapter and workflow binding with
`reflections: false` and offers no switch: the reflection surface (§7.25–§7.27 of the SPOKE
spec) is a provider-level capability the facade's convenience contract does not expose, and a
host that needs it embeds the adapter or the served surface directly.

## Invariants

- `open` is the registry's read and nothing more: the handle caches no grant and acts on no status
  from the row.
- Every operation reads the caller's live grants on its own transaction before reading or writing:
  the store and workflow operations admit on that transaction, and the source-ingest operations
  admit through the port's `batch_context` grant read, which commits before any row is read.
- A revoked grant refuses the next operation it alone covered on an already-open handle — one
  another live grant still covers proceeds — and a freeze refuses the next freeze-gated fresh
  mutation: the handle caches no admission, and no row status stands in for the adapter's live read.
  A freeze never refuses a read, and the adapter's maintenance allowlist — `unfreeze`, a grant
  revocation and the replay of an already-committed key — stays available under it.
- Record mutations and candidate dismissal settle through the one fold; a `Ready` answer commits
  its own transaction, so a no-op promotion's receipt is durable before it answers.
- `review`, `review_with_receipt`, `dismiss_candidate`, `update_record`, `delete_record`,
  `absorb` and `absorb_pending` allow `AccessMode::SharedSqlite` (via
  `ensure_sqlite_writable()` inside `ensure_settle_writable()`) if and only if no journal
  publisher is attached, settling fresh
  work atomically inside one `BEGIN IMMEDIATE` transaction under live `review` admission (`review`
  + `records_write` for `review`) or live `records_write` admission for record mutation,
  preserving `expected_revision` (`RevisionConflict` on a stale revision) and idempotent receipt
  replay. When a publisher is attached they keep `ensure_writable()` and refuse
  `READ_ONLY_SECONDARY` under `SharedSqlite`; `AccessMode::ReadOnly` refuses in both cases.
  Retained unsettled receipts from a prior publisher-bound run still refuse `OUTCOME_UNCERTAIN`
  without a publisher. Pending candidates remain invisible to `recall` and `recall_context` until
  reviewed.
- `absorb_pending` settles per candidate: each candidate's decision goes through its own
  write-boundary settlement under a deterministic per-candidate key, so one candidate's refusal does
  not roll back or pre-commit another; `cursor`/`skip_escalated` page the sweep and `next_cursor`
  answers the next page when `has_more` is set.
- `list_escalations` and `dismiss_escalation` expose the Mind's durable escalation markers without
  silent drops; `dismiss_escalation` answers `NOT_FOUND` for an absent or already dismissed marker.
  `retention_stats` reads settled-receipt, applied-journal and consumed-candidate counts without
  writing, and `compact_retention` reclaims over-cutoff settled receipt payloads as content-free
  tombstones, prunes over-cutoff applied journal rows, and sweeps expired pending candidates under
  live admin admission and the space-freeze gate — never pending receipts, unsettled journal rows,
  active escalation markers, consumed candidates, or `history_dedup` rows
  (`docs/storage-compatibility.md`).
- A failed publication leaves no record, no intent and a pending candidate; a failure after a
  durable staging answers `OUTCOME_UNCERTAIN`.
- The keyed exports — `capture`, `review`, `absorb`, `consolidate`, `adopt`, `knowledge_put`,
  `knowledge_put_carrier`, `knowledge_supersede`, `knowledge_revoke` and `write_document` — require
  a caller key of `1..=128` control-free bytes, judged before the write's own transaction opens
  (`adopt` reads the live grant first); the same key and request replay one record with
  `replayed: true`, and another request under that key answers `IdempotencyConflict`. An uncertain
  Memory settlement stays `OutcomeUncertain` and an unsettled document write answers
  `WRITE_UNSETTLED`; both resolve under the same key. `ensure_subject` takes no caller key and
  answers no receipt; `freeze` and `unfreeze` require `idempotency_key` on their request DTOs like
  every other SPOKE space-status operation and answer their own response types outside the
  `WriteReceipt` set.
- `knowledge_supersede` and `knowledge_revoke` answer `KnowledgeRetireOutcome`, run `ensure_writable()`
  (exclusive `ReadWrite`-only; `READ_ONLY_SECONDARY` under `SharedSqlite` and `ReadOnly`), execute
  in one `BEGIN IMMEDIATE` transaction with live space-wide `knowledge_write` admission before the
  receipt probe, and refuse reserved document entries (`spec.` id or `spec` entry type, including a
  `knowledge_supersede` target), registered carriers, self-supersede, missing or already-retired
  entries and `StoredRevisionStale` without writing.
- A receipt lookup runs the handle's live admission before it reads a row: a revoked grant answers
  the fixed `NOT_AUTHORIZED`, and another principal's key — or one used under another Mind — answers
  as unknown without disclosing the record or its digest. No facade step caches a receipt or retries
  an uncertain write on its own.
- `knowledge_put` and `knowledge_put_carrier` reach the one validated gate — admission, the receipt
  probe, the anchor, carrier and CAS checks and the store's `write_entry` in one transaction — and add
  no second writer; a `spec` entry type or a `spec.` id is refused here and belongs to
  `write_document`.
- A cell principal's handle is another authenticated handle over the same store with a principal
  fixed at open: the owner's principal never switches, the open answers `NotFound` without a live
  grant, and a revocation refuses the next operation on the already-open handle.
- No facade operation accepts a caller-supplied collection, owner or viewpoint; the knowledge list
  and page derive the disclosure `viewpoint` from the authenticated caller's own principal id.
- No facade operation selects an adoption route, source or destination: `adopt` compares the
  request's source and destination for equality with the host-bound route and the opened Mind, and
  a request naming either other value is the one fixed `NOT_AUTHORIZED`.
- `write_document` reaches the same single-put gate an import does; it adds no writer, moves no
  validation point and preserves the gate's receipt extension.
- `search` ranks only the caller's currently admitted documents and adds no ranking
  implementation; every candidate set and every hit is re-authorized on live authority. With an
  embedder and serving identity it ranks lexically plus by vector under that identity; without
  them, or on embedding unavailability, it falls back to lexical unchanged. `search_with_vector`
  is the explicit-vector form of the same admitted search and preserves the same refusals.
- `recall_context`'s Knowledge slot is read under one `KnowledgeReadPlan`: the snapshot retains no
  entry, the release retains at most one plan page plus the budget's entries, and a moved admitted
  row or covering `knowledge_read` grant answers `RevisionConflict` rather than a partial pack.
  The registered cognition carrier is never packed into its entries or charged to `tokens_used`.
  A settlement whose `tokens_used` exceeds the Knowledge budget it was granted is refused with an
  internal settlement error, and the pack total (`record_tokens + knowledge.tokens_used`) is
  computed with checked addition so an overflow can only refuse, never wrap. A `1..=512` Knowledge
  page size is the only accepted one, and the plan's cursor is the page's own; the pack's Memory
  leg stays on the adapter's `1..=100` bound.
- A frame's carrier cognition and admitted fact Knowledge are read under live `knowledge_read`
  admission on the trusted host clock; a grant revoked before release revalidation refuses the
  frame `NOT_AUTHORIZED`. Over-budget soft content is named in `completeness_flags.truncated`
  rather than cut, keeping emitted content within the request budget, and empty
  `cognition`/`fact_knowledge`/`retrieval_readiness` serialize as absent so older frames
  round-trip byte-identically.
- `knowledge_list_page` visits every live non-document row of an unchanged collection exactly once
  in `entry_id` order. A cursor is bound to the Mind, its collection, the caller and the predicate
  it was issued under, and a moved snapshot refuses it `CURSOR_INVALID` rather than restarting or
  skipping; the bounded `knowledge_list` keeps its own 512-row contract and refusal.
- `knowledge_list_retired` visits every admitted retired (superseded or revoked) non-document row
  of an unchanged collection exactly once in `entry_id` order; its `kr1.` cursor binds the same
  caller, Mind, collection and predicate plus the retired-row and covering-grant snapshot, and a
  moved retired set refuses `CURSOR_INVALID`. `knowledge_history_chain` follows at most 32
  supersession edges sharing one budget across predecessor and successor walks, reports a cycle or
  truncation instead of looping, and returns each node's retained revisions. Both reads admit live
  `knowledge_read`, write nothing and work under `ReadOnly` and `SharedSqlite`; the SPOKE wire
  `HistoryPort` keeps its own `NOT_FOUND` refusal for retired entries and exposes neither read.
- An adopted copy keeps the port's anchor, retirement terminal and repeat rules; the facade
  re-derives none of them.
- A subjectless `deliberate` settles only on space-level admission and writes its record with the
  Mind's id as the assessment context.
- `consolidate` is explicit-only: no read path consolidates or writes. Its snapshot requires live
  `recall` coverage for the requested placement plus live space-wide `knowledge_read` and
  `knowledge_write` grants before any provider call; each settlement write goes only through the
  public `knowledge_put`, `knowledge_supersede` and `cognition_append` boundaries (Write Lint,
  live-citation checks, grants, receipts, idempotency and CAS stay theirs) and never widens scope
  beyond the request's subject and Mind. Cognition appends CAS on the snapshot's `carrier_revision`
  carried through `ConsolidatePlan` as `expected_carrier_revision`; a stale revision refuses with
  zero further writes. The closed reply is all-or-nothing: any invalid item yields zero proposals.
  Items settle sequentially in separate transactions under deterministic per-item keys, and the
  top-level `mindcore.consolidate` receipt is recorded only after all items settle; replaying a
  committed key returns the recorded report with `replayed: true` and zero provider calls and
  writes; another request under that key refuses `IDEMPOTENCY_CONFLICT`. The pre-provider
  write-mode guard refuses `READ_ONLY_SECONDARY` under `ReadOnly` for every target; without a
  journal publisher, `SharedSqlite` admits `Cognition` only and refuses `Knowledge` and `Both`,
  while `ReadWrite` admits all targets; with a publisher only exclusive `ReadWrite` is admitted.
  A same-key retry after an earlier leg committed verifies the committed per-item leg set against
  the current plan before settling any item: a plan that drops an already-committed leg (including
  `knowledge_supersede` or `cognition_append`) or replaces it with a non-writing item fails closed
  `IDEMPOTENCY_CONFLICT` (`details.reason = COMMITTED_LEG_MISSING`) with zero further writes;
  otherwise a matching leg set and Reasoner output replay committed legs and changed output fails
  closed `IDEMPOTENCY_CONFLICT`.
- `journal_dir` derives its temporary name from a stable hash of the target path, so retries of the
  same target reuse one temporary name and a crashed earlier attempt's leftover is overwritten
  rather than accumulated. A target naming `prior` is compare-and-swap: the current bytes' digest
  must equal it (or already be the target's own bytes, for a retained retry) before the temporary
  file is written and renamed, so a recovered intent cannot republish older bytes over a newer
  projection such as a tombstone. A target under a required `prior` whose final component is
  absent, a symlink or any other non-regular entry is refused before it is read, so a predecessor
  digest always describes a file the publisher confined to the root; a target published without a
  `prior` keeps the rename's symlink protection.
- A tombstone is visible only to a caller the subject's `admin` grant and the applicable read
  coverage both admit, and only through `get_record` or `include_tombstoned: true`; a normal
  `list_records` omits the row whether or not the caller holds `admin`, because the flag rather than
  the grant widens the selection. Without that admin grant the three read forms differ:
  `get_record` answers `NotFound`, a normal `list_records` omits the row, and
  `include_tombstoned: true` refuses the whole list `NOT_AUTHORIZED`. A candidate or grant list
  answers one page and continues through `next_cursor`.
- `capture` never journals: a non-Ready stage is a composition defect answered before any state
  changes — nothing has committed, so the retry class holds.
- A candidate with no row defaults to revision 1; `review_candidate` answers its own `NotFound` for
  a candidate that never existed.
- A run executes only from a committed gate receipt whose complete ordered outcome list is exactly
  the run's declared sources, each at its pinned version; `resume_ingest` re-reads that receipt,
  revalidates the pinned bytes and never infers success from the journal.
- `start_ingest` and `resume_ingest` refuse an unsupported methodology, a missing or rebound
  collaborator or a missing publisher before the first model call. A completed role checkpoint is
  never called again, and an uncertain settlement reuses its stable identity.
- The persisted report accounts for every chunk and every proposal; a run is `completed` only with
  complete terminal accounting. A producer journal row is never evidence of a committed asset.
- A resumed run rewrites no document version, run row or chunk row beyond its own checkpoints and
  settlement state. The receipt resolver it calls may still repair its own receipt row.
- Produced Memory is read through `recall` and record read; production writes no Cognition and does
  not project Memory into the cognition carrier.
- A committed import whose disclosure row never landed answers `NotFound` on read; the repair is a
  replay of the exact original import identity and bytes, not a new import.

## Where it lives

- `crates/mindcore-runtime/src/mind.rs` — the handle, its operations, the `review` fold, `Mind::consolidate` with its top-level `mindcore.consolidate` receipt and per-item settlement, `Mind::absorb_pending`, `Mind::list_escalations`/`Mind::dismiss_escalation`, and `Mind::retention_stats`/`Mind::compact_retention`.
- `crates/mindcore-runtime/src/spoke/workflows.rs` — `MemoryWorkflowBinding::consolidate_snapshot` and `consolidate_vectors`.
- `crates/mindcore-sqlite/src/repository.rs` — `compact_settled_receipts`, `prune_applied_journal` and `sweep_expired_candidates` behind `Mind::compact_retention`.
- `crates/mindcore-runtime/src/providers.rs` — `MindProviders` (including `prompt_extensions`, `with_prompt_extension`, and `with_prompt_extensions`) and `workflow_reject`.
- `crates/mindcore-spi/src/prompts.rs` — three-layer `mindcore-memory-promote-v1`, `mindcore-consolidate-v1`, and `mindcore-deliberate-v1` modular prompt composition and Layer 3 validation; `builtin_consolidate_modules` and `compose_consolidate_prompt`.
- `crates/mindcore-spi/src/workflows.rs` — `WorkflowBinding::consolidate_snapshot`/`consolidate_vectors`, `SpiMindWorkflows::consolidate`, the closed consolidation schema validation, and `Consolidate*` contract types.
- `crates/mindcore-runtime/src/journal.rs` — `journal_dir`, the crate's one journal publisher.
- `crates/mindcore-runtime/src/ingest.rs` — source import/read and the run/status/resume surface.
- `crates/mindcore-consumer-tests/tests/autonomous_memory_promotion.rs` and `fixtures/promotion-eval/stream-v1.json` — the deterministic concept-space synthetic falsifier comparing legacy, lexical-auto, blind auto-promote, and autonomous default arms over public APIs (real-LLM and real-stream baselines remain unverified at this layer).
- `crates/mindcore-consumer-tests/tests/judge_capability.rs`, `fixtures/judge-eval/stream-v1.json`, and `crates/mindcore-runtime/examples/custom_judge.rs` — the zero-network System One `Judge` consumer evaluation harness, offline calibration/safety fixture, and runnable example ([`judge-capability.md`](judge-capability.md)).
- `crates/mindcore-consumer-tests/tests/cross_layer_consolidation.rs` and `fixtures/consolidation-eval/stream-v1.json` — the deterministic concept-space falsifier for explicit `consolidate` over public APIs: distillation, supersession, cognition append, Layer 3 composition, `HumanReviewPolicy` hold, escalation, policy rejection, hallucinated citations, Write Lint failure, replay and conflict, revoked grants, `ReadOnly`, pure reads, lexical degrade, record bounds, and target restrictions (real-LLM reasoning quality and real-stream baselines remain unverified at this layer).
- `crates/mindcore-consumer-tests/tests/f1_bilingual_retrieval.rs` — the hermetic 20-query EN/ZH
  hybrid retrieval journey over documents, Knowledge and memory written through public APIs, with a
  loopback OpenAI-compatible `HttpEmbedder` and `Mind::reindex_vectors`:
  `cargo test --locked -p mindcore-consumer-tests --test f1_bilingual_retrieval`.
- `crates/mindcore-consumer-tests/tests/source_ingest.rs` — the source journey from outside the
  library, over the public API only: `cargo test --locked -p mindcore-consumer-tests --test source_ingest`.
- `crates/mindcore-consumer-tests/tests/knowledge_journey.rs` — the knowledge journey from outside
  the library: adoption, a document write, admitted search and a 515-row exact-once page walk (513
  ordinary rows, the carrier and the adopted copy) across a cold reopen:
  `cargo test --locked -p mindcore-consumer-tests --test knowledge_journey`.
- `crates/mindcore-consumer-tests/tests/material_to_mind.rs` — the material-to-Mind production
  journey from outside the library, mock reasoners included:
  `cargo test --locked -p mindcore-consumer-tests --test material_to_mind`.
- `crates/mindcore-consumer-tests/tests/memory_lifecycle.rs` — the Memory lifecycle journey from
  outside the library, live grant revocation on an open handle included:
  `cargo test --locked -p mindcore-consumer-tests --test memory_lifecycle`.
- `crates/mindcore-consumer-tests/tests/quickstart_sequence.rs` — the quickstart's step 9 snippets
  assembled in one scope and executed in their documented order, plus the step 8 composition run
  beside the step 1–2 bindings with and without its journal publisher:
  `cargo test --locked -p mindcore-consumer-tests --test quickstart_sequence`.
- `crates/mindcore-runtime/examples/mind_facade.rs` — the documented end-to-end example:

  `cargo run --locked -p mindcore-runtime --example mind_facade`.
- Tests: `crates/mindcore-runtime/tests/mind.rs`,
  `crates/mindcore-runtime/src/mind.rs` unit tests (the record-mutation access-mode matrix for
  pure-SQLite and publisher-bound handles and the embedder-aware search, lexical fallback and
  explicit-vector tests), `crates/mindcore-runtime/tests/multiprocess_rw.rs`
  (cross-process `ReadWrite` / `SharedSqlite` / `ReadOnly` coexistence including pure-SQLite
  `review` and `dismiss_candidate`), and
  `crates/mindcore-nshm/tests/write_contract.rs` for the boundary's key, replay, provenance and
  principal-scoped receipt contract.
- `fixtures/native-shell-consumer/mindcore.test.tsx` — the headless Native Shell journey over the
  exported writes, receipts, cell-grant handles and the page and plan bounds:
  `(cd fixtures/native-shell-consumer && nsh check && nsh test)`.

## Multi-surface parity and pre-stable compatibility

`mindcore-cli` exposes the capability-gated `absorb`/`absorb-pending` (`--cursor`, `--skip-escalated`)
and `consolidate` (`--cursor`), the default `escalations list` (`mind_escalations_list`), and the
admin `escalations dismiss --escalation-id`, `retention stats`, and `retention compact [--now
<RFC3339>]` surfaces; `mindcore-nshm` exposes `consolidate`/`consolidateStep`/`consolidateAnswer`,
`absorbPending` with `cursor`/`skipEscalated`/`nextCursor`, `listEscalations`/`dismissEscalation`,
and feature-gated `deliberate` `idempotencyKey`; the served manifest advertises
`tools.mindcore.absorb_pending` and `tools.mindcore.consolidate` when a `Reasoner` is installed.
`apps/mind-viewer` is deliberately an inspection/manual-review surface and does not drive
autonomous promotion or consolidation. The canonical parity matrix lives in
`2026-12-31-autonomous-memory-promotion-and-modular-prompts.md` and
`2026-12-31-cross-layer-consolidation.md`.

Under `019`, the SPI enums `CognitiveTaskKind`, `SettlementDraft`, `ProposalDraft`, `Command`, and
`MindCapabilities` are exhaustive (not `#[non_exhaustive]`), so adding variants or fields is a
pre-stable breaking change downstream exhaustive matches must follow; and `policy_hook: None` on
`SpiMindWorkflows` now defaults to autonomous `BoundedAutoPolicy` when a `Reasoner` is installed,
so callers relying on human-gated defaults must inject `HumanReviewPolicy` (or `DefaultPolicy`).

## Change obligations

- Adding, removing or renaming a facade operation, or changing what one composes, which
  transaction it runs on or which grants it re-checks, updates the operations table and the
  `Current state` narrative in the same change.
- Changing the `review` fold — staging, publication ordering, the `OUTCOME_UNCERTAIN` recovery
  contract or settlement — updates § `The `review` fold` in the same change.
- Changing `journal_dir` confinement, durability or refusal behaviour updates the journal
  paragraphs in the same change; changing what `open` caches or refuses updates § `The handle`.
- Changing `deliberate` subject handling, `cognition_read` derivation, the escalation-marker
  surface, or retention stats/compaction updates their own operations rows and invariants in the
  same change.
- Changing the recall pin, the `KnowledgeReadPlan` bounds or the release's revalidation updates
  § `Pinned knowledge in a context pack`, the `recall_context` operations row and the invariants in
  the same change.
- Changing source import, the run/status/resume surface or the chunk scheme updates § `Source
  import and production runs`, the operations table rows, the invariants and both consumer journeys
  in the same change.
- Changing a write's key domain, receipt identity, digest input or replay/conflict/uncertain answer
  updates § `Idempotent writes and receipts`, the operations table rows and the invariants in the
  same change.
- Changing explicit cross-layer consolidation — its snapshot scope, clustering, closed schema,
  prompt layers, settlement keys, pre-provider write-mode guard, retry replay, top-level receipt
  digest, or target bounds — updates
  § `Explicit cross-layer consolidation`, the `consolidate` operations row and the consolidation
  invariant in the same change.
- Changing the Write Lint rule set, `WRITE_LINT_FAILED` details shape or Cognition evidence check
  updates the operations table rows, the `lint_write`/`cognition_append` narrative and
  `crates/mindcore-base/src/write_lint.rs` together.
- Changing vector reindexing, auto-fill or ranked `fact_knowledge`/`retrieval_readiness` updates the
  operations table rows, the frame narrative and `embedding-vector-store.md` together.
- Moving a listed path or command updates `Where it lives` in the same change; weakening or
  strengthening any invariant updates `Invariants` in the same change.
