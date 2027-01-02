# Concepts

Agent systems often blur observation, adopted knowledge, and current belief into one mutable table. Mindcore separates those three kinds of state because each answers a different question and changes on a different trigger. The normative contract lives in [`.agents/specs/architecture/mind-model.md`](../.agents/specs/architecture/mind-model.md).

![Mindcore architecture: daemon, Native Shell module, and CLI call mindcore-runtime over mindcore-spi and the spoke feature, backed by mindcore-sqlite and mindcore-base](assets/architecture.svg)

Mind Viewer (`apps/mind-viewer`) is a Native Shell host of the `"mindcore"` module rather than a separate kernel. `mindcore-sqlite` enforces one cross-process `ReadWrite` writer under a companion lock while `ReadOnly` readers share the file and `SharedSqlite` handles run single-transaction pure-SQLite writes concurrently. Settlement without a journal publisher — `review`, `absorb`, `absorb-pending`, `update_record`, and `delete_record` — also commits in SQLite transactions, while `consolidate` settles per item through its public write boundaries (`SharedSqlite` admits only `cognition` targets), as described in [Storage compatibility](storage-compatibility.md).

## Three records, three questions

The table shows the three record layers, the question each answers, and what changes it.

| Record | Answers | Changes when |
| --- | --- | --- |
| Memory record | What did the agent hear or observe? | A candidate is reviewed into a record |
| `KnowledgeEntry` | What did the agent adopt for itself, and from where? | An explicit create, update, adoption, or consolidation runs |
| Cognition record | What does the agent judge true now, and on what basis? | An explicit carrier append or consolidation runs |

Each layer cites the layer above instead of copying it. A belief cites memory records, and an adopted entry cites a source scope, entry, and revision. Nothing is inferred at read time.

Reads never promote state. Reading a memory does not create knowledge. Reading a shared entry does not modify an adopted copy. Reading a carrier does not derive a stored judgment. Only an explicit write moves data between layers.

## Memory

### Candidates and records

`memory.capture` stages a **candidate** under a space, subject, and placement. A candidate is pending state. Recall does not read it, and it is not yet a record.

Review consumes a candidate exactly once, with one of four outcomes:

- `promote` projects one retained record.
- `fragment` projects several retained records.
- `drop` projects no records.
- `dismiss` consumes the candidate without creating a record.

A retained record keeps the candidate's placement (`space`, `subject`, and context) and the caller's attribution. Recall reads live records only. When `query` is supplied, recall ranks records by deterministic CJK and ASCII lexical score descending (using `mindcore_base::tokenize`), with `created_at DESC, record_id ASC` tie-breaking. When `query` is omitted, recall uses `created_at DESC, record_id ASC`.

### Idempotency and replay

Keyed writes carry a caller key of `1..=128` control-free bytes: `capture`, `review`, `absorb`, `adopt`, `knowledge_put`, `knowledge_put_carrier`, `knowledge_supersede`, `knowledge_revoke`, and `write_document`. Sending the same key with the same request replays the recorded outcome and receipt (`replayed: true`) instead of repeating the effect. Sending a different request under that key returns `IDEMPOTENCY_CONFLICT`. Receipt resolution runs only under the handle's own principal and Mind after re-reading the live grant. An uncertain settlement stays `OUTCOME_UNCERTAIN` and resolves when repeated under the same key. A second review of a consumed candidate is refused.

`ensure_subject` takes no caller key and is naturally idempotent. `freeze` and `unfreeze` are SPOKE space-status operations whose request DTOs require `idempotency_key`, and they answer their own response types outside the facade's `WriteReceipt` set. See [Idempotent writes and receipts](../.agents/specs/architecture/facade.md#idempotent-writes-and-receipts).

A replayed failure returns its original code, message, and retry class. An unrecognized recorded code becomes one generic terminal `InternalError`. Because the same key can only replay that failure, it never implies that a second attempt could produce a different result.

### Autonomous settlement and prompt extensions

Capture stages candidates and `review` settles them explicitly. With a `Reasoner` bound, `absorb` settles one capture through it and `absorb_pending` sweeps already-pending candidates for a subject in bounded pages (`max_candidates`, answered with `has_more`). Each swept item is settled, left pending, dropped, or escalated with a `rationale` and the record ids it cited. The workflow contract lives in [`facade.md`](../.agents/specs/architecture/facade.md).

The host's settlement policy decides what happens to a validated draft:

- `BoundedAutoPolicy` is the default when no policy hook is bound: it answers `AutoSettle` for every validated draft, after schema, citation, and domain-lens validation and under the usual live grants, compare-and-swap, receipts, and Write Lint.
- `HumanReviewPolicy` answers `RequireHumanReview`, so candidates stay `Pending` for a person to decide. A custom `PolicyHook` can replace either.

Hosts can attach Layer 3 `PromptExtension` modules (`id`, `title`, `content`, optional `task_kinds`). Built-in methodology layers stay immutable; extensions are validated and appended after them, so a host guides the reasoner without forking the built-in prompt. Modules are guidance text only and never bypass validation, admission, or the policy hook. The CLI and Native Shell surfaces are specified in [`mindcore-cli.md`](../.agents/specs/applications/mindcore-cli.md) and [`native-shell-module.md`](../.agents/specs/architecture/native-shell-module.md).

Hosts may also bind an opt-in System One `Judge` (`MindProviders::judge`) alongside or without a `Reasoner`. Qualified write-side judgment legs route through `Judge` first using structured typed criteria and probability-band / redline escalation rules; generative or uncertain legs escalate to `Reasoner` (or hold `Pending` / return `ReasonerUnavailable` when no `Reasoner` is installed). Judge failures never coerce to `"no"` or `drop`, and read paths stay strictly zero-`Judge`. The normative contract lives in [`judge-capability.md`](../.agents/specs/architecture/judge-capability.md); an optional HTTP adapter ships in [`mindcore-judge`](../crates/mindcore-judge/README.md).

### Explicit cross-layer consolidation

`absorb` turns external input into Memory. `consolidate` is the separate, explicitly triggered step that turns stable Memory into Knowledge and Cognition for one subject; no read path runs it. `Mind::consolidate(&ConsolidateRequest)` takes a subject, optional context, a record bound in `1..=256`, a target (`knowledge`, `cognition`, or `both`), and a mandatory idempotency key, and returns `ConsolidateReport` item outcomes for distilled Knowledge, superseded Knowledge, appended Cognition, structured escalations, and no-change items.

The workflow uses three-layer `mindcore-consolidate-v1` prompts and a closed `{ "items": [...] }` Reasoner reply: `distill_knowledge` cases must cite admitted live Memory record ids and are stamped with kernel-owned provenance, `append_cognition` cases must preserve a validated record whose `basis.evidence` ids equal their cited ids, and invalid replies fail closed with zero writes. Records are clustered with embedding vectors when the handle has a serving embedder identity and fall back to lexical overlap otherwise. Writes go only through the public `knowledge_put`, `knowledge_supersede`, and `cognition_append` boundaries under deterministic per-item keys, so Write Lint, live grants, CAS, and receipts stay in force; the pre-provider guard refuses `ReadOnly` for every target and refuses publisher-less `SharedSqlite` for `knowledge`/`both` while allowing `cognition`. `BoundedAutoPolicy` is the default, while `HumanReviewPolicy` holds each write-producing item as `Escalated` without writing. Repeating the same caller key and request replays the recorded report with zero provider calls, and the same key over a different request returns `IDEMPOTENCY_CONFLICT`; after a partial failure, a same-key retry replays an already-committed leg when the Reasoner output matches and fails closed `IDEMPOTENCY_CONFLICT` when it changed. The normative contract is [`facade.md`](../.agents/specs/architecture/facade.md#explicit-cross-layer-consolidation); the ADR is [`2026-12-31-cross-layer-consolidation.md`](../.agents/adr/implemented/architecture/2026-12-31-cross-layer-consolidation.md).

### Provenance is typed

Every capture declares a source anchor under `extensions.mindcore`, typed by `provenance_kind` (`document_span` when the key is absent, `conversation_ref`, or `manual_note`). The anchor is persisted in the record's `provenance.anchors`; a capture that omits or misdeclares it is refused before staging, so no candidate exists without provenance.

- A `document_span` anchor names a `source_id` and a byte range (`quote_span` with `{start, end}` or `{byte_start, byte_end}`, `start <= end`). It is the only kind that points at file bytes, and frame verification asks the source document verifier only for it.
- A `conversation_ref` anchor names `conversation_id`, `turn_id`, and `message_id`, and stores `source_id` prefixed with `conversation:`.
- A `manual_note` anchor names `author_id` and `note`, and stores `source_id` prefixed with `manual:`.

The two non-document kinds are attribution proof with no byte range. They refuse `source_id`, `quote_span`, and byte-offset members rather than fabricating offsets. See [Typed provenance on capture](../.agents/specs/architecture/facade.md#typed-provenance-on-capture) and [`mind-model.md`](../.agents/specs/architecture/mind-model.md) for the normative rules.

### Recall is a budget

`memory.recall` walks the ranked remaining records once. When `max_bytes` is set, it charges each emitted record's serialized `content` object against that budget. `max_items` bounds the record count.

A record is never split. Where an overflow happens determines the response:

- If the first record does not fit, the page serves it whole and advances the cursor.
- If a later record overflows, the page stops before that record and consumes nothing. The cursor resumes at that record, and `overflow_record_id` names it.

## Knowledge

### Collections and scope

A `KnowledgeEntry` lives in a **collection**. A port is built for one collection (for example, `MindStore::knowledge(KnowledgeScope::new("wren"))`), and every write binds that collection. No API accepts a caller-supplied collection, `owner`, or `viewpoint` as a selector. Two collections may hold the same raw `entry_id` and remain resolvable only through their own ports.

`CallerId` is attribution (`requester` and `updated_by`), not mental state and not admission. It is a plain string supplied by the embedding adapter.

### Revisions

A create passes `expected_base_revision = None` and succeeds only when the entry is absent. An update passes `Some(revision)` and succeeds only when the stored revision equals that value. The adapter writes `1` on create and `stored + 1` on update into both the column and the payload. A refused write leaves the row untouched.

### History and retirement

`history_floor_revision` is the persisted replay floor. It names the first revision above the newest deleted preimage and defaults to `1`, so a fresh row reports that nothing has been pruned. Replay checks that floor before selecting a checkpoint, so a pruned preimage never returns current content. Any positive request below the floor fails with `HISTORY_TRUNCATED`.

Retirement is a marker, not a deletion. `knowledge_supersede` marks a live entry superseded by another live entry, and `knowledge_revoke` withdraws a live entry without a successor (both return `KnowledgeRetireOutcome`). Both refuse registered carriers and reserved `spec.` document entries, and they enforce `expected_base_revision` when provided. A retired entry resolves to its live terminal through the retirement chain, bounded at 32 edges. When a chain cannot resolve (because of a cycle, an ambiguous merge, a missing hop, or too many edges), the call refuses with `SOURCE_RETIRED` and `details.retirement_chain`.

Because retirement keeps its markers, the kernel-native facade reads `Mind::knowledge_list_retired` and `Mind::knowledge_history_chain` can page retired non-document rows and walk one entry's persisted supersession lineage with retained revision checkpoints. Both require live `knowledge_read` and run in one read-only transaction that rolls back without writing, so they work under `ReadOnly` and `SharedSqlite`. The SPOKE wire `HistoryPort` exposes neither operation and still refuses retired rows as `NOT_FOUND`; see [Retired rows and supersession history](../.agents/specs/architecture/facade.md#retired-rows-and-supersession-history).

### Adoption and provenance

Adoption copies an entry from a shared collection into the collection served by the knowledge port. The copy carries an **adoption anchor** naming the source scope, entry, and revision. That anchor is immutable. A put that would detach a stored anchor fails with `ADOPTION_ANCHOR_IMMUTABLE`.

Adoption resolves the source through its retirement chain before writing, so the anchor always names the live terminal. A repeated adoption returns `already_present` with the stored copy only when the anchor names the same source revision. A copy adopted at a different revision returns `REVISION_CONFLICT` with `details.adopted_revision`. The copy inherits the source's governance. The contract's `owner` and `disclosure` reset is not applied.

### Search

`Mind::search` ranks admitted document sections lexically, adding a vector channel when the handle has a bound `Embedder` with a serving identity. It embeds the query outside any transaction and validates the returned vector count, dimension, and values before ranking. Without an embedder, without an identity, or when the embedder answers `EmbeddingsUnavailable`, it falls back to lexical ranking unchanged. `Mind::search_with_vector(query, vector, limit)` ranks under a caller-supplied `VectorQuery` without calling the host embedder.

Both preserve live admission and `SearchHit` semantics: the candidate set is pinned before ranking, only admitted sections are ranked, and every hit is re-derived and re-authorized on live authority. A zero `limit` returns `INVALID_INPUT` before any read. See [Admitted search and keyset pagination](../.agents/specs/architecture/facade.md#admitted-search-and-keyset-pagination) for the normative contract.

## Cognition

### The carrier

Current judgment is a set of per-record rows under one holder `KnowledgeEntry`, called the **carrier**. `cognition_records` stores one validated record per row, keyed by `(collection, entry_id, append_seq)`. The carrier header's `cognition_head_seq` is the single pointer to current judgment. `NULL` means the carrier has no records yet. Appending inserts one row and advances both the head and the outer revision in the caller's transaction.

Every present cognition module is validated at the single persistence boundary (`put_knowledge_entry`) before the write reservation. Every appended record is validated by the storage append inside the caller's transaction. No path can commit an invalid carrier. A present `order` value must be a JSON integer, because the pinned `BeliefOrder` type reads `i64` only, and the generic IR codec is not narrowed.

### `MindState` is derived

`derive_mind_state` projects the carrier into `MindStateView`. Records are reconstructed from one SQLite snapshot in `append_seq` order. An absent module stays absent, and a present empty array stays empty. The projection is never stored as a second copy, so it cannot drift from the records.

The deliberation workflow turns one attempt into a SPOKE `Judgment` and validates it with the released validator before returning it. Its `judgment_id` is `jd_` followed by the JCS SHA-256 of the attempt's identity and verdict. Equal attempt content yields an equal id, and another branch yields a different id.

### Controlled append

`Mind::cognition_append(CognitionAppendRequest { record, expected_carrier_revision, idempotency_key })` appends one cognition record to the Mind's registered carrier without rebuilding the whole carrier payload. It requires `ReadWrite` or `SharedSqlite` access (`ReadOnly` refuses `READ_ONLY_SECONDARY`) and runs everything inside one `BEGIN IMMEDIATE` transaction under live `knowledge_write` admission:

1. Validate the caller key (`1..=128` control-free bytes) and probe the receipt under operation `cognition.append`. A matching replay returns the recorded outcome with `replayed: true` before lint or validation runs, and the same key with different request bytes refuses `IDEMPOTENCY_CONFLICT`.
2. Run Write Lint and `validate_cognition_record`, then check cited evidence. Each cited item must exist in this Mind and be live-readable by the caller. A missing or unreadable item is refused as a Write Lint failure with rule `evidence_unavailable` rather than by exposing why it could not be read.
3. Fence on the carrier revision and append. The stored carrier `revision` must equal `expected_carrier_revision`, and the record's `holder` must match the carrier entry with `view: "current"`. A fresh append inserts into `cognition_records` at the next `append_seq`, advances `cognition_head_seq` and the outer `revision`, and writes its committed receipt in the same transaction.

Any refusal rolls back the transaction and leaves the carrier and receipts unchanged. The call returns `CognitionAppendOutcome` (`record_id`, `carrier_revision`, `append_seq`, `receipt`, `replayed`) and triggers no vector auto-fill. `knowledge_put_carrier` remains the path for replacing whole-carrier state. `cognition_append` adds one record to the existing carrier under optimistic concurrency. The normative steps live in [`facade.md`](../.agents/specs/architecture/facade.md#the-operations) and [`cognition-record-storage.md`](../.agents/specs/data/cognition-record-storage.md).

### The unified frame

`MindFrame` is the assembled three-layer view a host reads. `m1` and `m1_proc` carry hard rules and soft-procedure sections, `cognition` carries the registered carrier's derived `MindState` (absent without a current-view judgment), and `fact_knowledge` carries admitted non-carrier, non-spec `KnowledgeEntry` items ranked by the request's query before packing. An empty or whitespace-only query text keeps deterministic `entry_id` order. A non-empty query ranks lexically with BM25 over the shared tokenizer, fused by reciprocal-rank fusion with cosine vector similarity when the query vector is valid and at least one candidate carries a vector under the query identity. Without matching knowledge vectors, ranking is lexical only.

Ranked retrieval fills `m2`, while `completeness_flags.retrieval_readiness` reports `lexical` and `vector` channel readiness (`served` or `unavailable`) plus `retrieval_readiness.truncated`, the count of admitted candidates removed by the per-document cap. The vector channel is `served` only when the document-section vector channel actually ranked or at least one `fact_knowledge` candidate matched the query vector under a matching identity. A query vector with no matching rows never fabricates `served`, and channel readiness stays separate from whether a query returned hits. The `cognition` and `fact_knowledge` layers draw from the remaining budget after `m2`, in that order, and an item that does not fit is named in `completeness_flags.truncated` rather than cut. Empty optional fields are omitted on the wire so older frames round-trip unchanged. Frame layers read under live `knowledge_read` admission alongside rule, retrieval, and Memory read admission. The normative contract is [`facade.md`](../.agents/specs/architecture/facade.md#the-handle) and [`knowledge-layered-read-contract.md`](../.agents/specs/architecture/knowledge-layered-read-contract.md).

The same carrier is excluded from `recall_context`'s Knowledge slot: its bytes are never packed into `KnowledgeSlot.entries` or charged to the Knowledge budget, though the snapshot digest still folds every admitted live non-document row so page cursors continue packs and revalidation stays exact. Read it through `cognition_read` or `knowledge_get`.

## Semantic retrieval and vectors

Semantic retrieval uses three derived SQLite caches partitioned by canonical embedding identity: `vectors` for projected document sections, `knowledge_vectors` for Knowledge entries, and `memory_embedding_vectors` for Memory records. `identity_hash` (re-exported as `mindcore_runtime::identity_hash`) is the SHA-256 of the RFC 8785 canonical JSON of the four `EmbeddingIdentity` fields (`dim`, `model_id`, `model_version`, `provider_id`), with exact string matching and no trimming or case folding. Rows under different identities coexist. A stored vector serves only when its `identity_hash` matches the query's identity and its freshness marker matches the current section fingerprint, Knowledge revision, or Memory record revision. A vector hit never crosses identity or freshness boundaries. See [`embedding-vector-store.md`](../.agents/specs/data/embedding-vector-store.md) for the table schemas, codec, and freshness invariants.

`Mind::reindex_vectors()` rebuilds those caches for live content admitted to the caller: non-spec, non-retired Knowledge entries, index-ready projected document sections, and non-tombstone, non-archived Memory records. It returns `ReindexVectorsReport` (`document_sections`, `knowledge_entries`, `memory_records`, `batches`) and behaves as follows:

- Without a bound embedder or a serving `EmbeddingIdentity`, it returns an all-zero report with zero SQL statements and zero provider calls, before authorization checks.
- With a serving identity, it checks live `knowledge_read` and `recall` grants before provider work, embeds in batches of 32 outside any SQLite transaction, and writes fresh rows only inside one `BEGIN IMMEDIATE` transaction. It re-reads each source's revision or section fingerprint at write time and skips anything that moved while embedding.
- It upserts rows for its own identity only and leaves other identities' rows and stale rows alone. A provider or storage failure returns a typed refusal without committing partial rows.

Single-row durable writes (`create_record`, `update_record`, `promote_record`, `review`, `knowledge_put`, `knowledge_put_carrier`, and `write_document`) also warm their vector after commit on a best-effort basis when a serving embedder identity is bound. Auto-fill runs outside the settlement transaction, so a cache failure never rolls back or misreports the durable write, and an idempotent replay triggers no provider work. Batch document import (`import_documents`) does not auto-fill document vectors. Call `reindex_vectors` to recover them.

`Mind::search` ranks admitted document sections lexically and adds a vector channel when the handle has a bound `Embedder` with a serving identity, falling back to lexical ranking on `EmbeddingsUnavailable`. `Mind::search_with_vector` ranks with a caller-supplied `VectorQuery` and never calls the host embedder. Both share the admission and live re-authorization rules in [Search](#search).

## Write Lint

Write Lint is Mindcore's deterministic pre-write gate. Its engine, `mindcore_base::write_lint`, runs pure rules over JSON and text with zero LLM calls, zero network access, and zero I/O. Each violation carries `rule`, `field`, `message`, and a remediation `hint`. A `WriteLintReport` sorts violations by `(field, rule, message)`, deduplicates them, and sets `ok` to `true` exactly when `violations` is empty.

The rules catch credential-shaped text (`secret_leak`), blank or placeholder content and empty-shell Knowledge entries (`blank_content`, `placeholder_content`, `empty_shell_knowledge`), runaway text (`text_too_long` above `MAX_TEXT_BYTES` of 65,536 bytes, which does not apply to source documents), fields owned by the facade rather than the caller (`unauthorized_field` for top-level collection, owner, or viewpoint members), illegal control characters (`illegal_control_char`), invalid typed provenance (`provenance_invalid`), and unavailable cited evidence (`evidence_unavailable`). For Memory `content.text`, blank and placeholder checks apply only to nonblank text, because missing or whitespace-only `content.text` is the capture zero-candidate drop path. Messages never echo secret values.

Write Lint runs on external writes: `capture`, `absorb`, `create_record`, `update_record`, `knowledge_put`, `knowledge_put_carrier`, `write_document`, `import_documents` / `import_source_documents`, `cognition_append`, and `review` for new override or fragment content (payloads already staged by capture or absorb were linted then). `promote_record` changes placement only and carries no content to lint. A refused write returns `SpokeRejectCode::InvalidInput` with message `"write failed lint checks"` and details shaped as follows:

```json
{
  "code": "WRITE_LINT_FAILED",
  "violations": [
    { "rule": "placeholder_content", "field": "bytes", "message": "...", "hint": "..." }
  ],
  "retry_class": "terminal"
}
```

`Mind::lint_write(WriteLintRequest)` runs the same rules as a read-only precheck. It takes `Memory { subject, context, content, extensions }`, `Knowledge { entry }`, `Cognition { record }`, or `Document { text }`. Memory, Knowledge, and Document inputs run pure rules and touch no tables. Cognition input opens a deferred SQLite transaction, checks that every cited evidence id exists in this Mind and is live-readable by the caller, and rolls the transaction back. A missing id and an unreadable id produce the same `evidence_unavailable` violation, while storage or decoding failures propagate as their own error. Rule violations come back inside `SpokeResult::Ok(WriteLintReport { ok: false, violations })`, not as a `SpokeResult::Reject`. A structurally malformed cognition record whose pure lint rules pass is still refused by record validation. The normative rules and error contract live in [`facade.md`](../.agents/specs/architecture/facade.md#the-operations), [`mind-model.md`](../.agents/specs/architecture/mind-model.md), and [`mindcore-cli.md`](../.agents/specs/applications/mindcore-cli.md#zero-glue-subcommands).

## Trust boundary

These invariants define the trust boundary between a host and Mindcore:

- **The host authenticates.** Mindcore never reads a principal from the wire. Host admission maps an authenticated peer to a `Principal`. A served call names its own Mind, never a collection.
- **Admission precedes existence.** A call admits one Mind before reading any state. Three cases all return `NOT_AUTHORIZED` with no details: an unknown Mind id, a Mind without a live grant, and a frozen Mind without a live grant. The refusal cannot reveal whether the Mind exists.
- **Ports refuse instead of filtering.** No result mixes two Minds. A call reads and writes only the collection named by its admitted Mind's registry row, and a refusal names nothing outside it.
- **One `ReadWrite` owner per canonical file.** Within one process, `OwnerRegistry` allows one `ReadWrite` owner per canonical database file. A conflicting independent `ReadWrite` open fails with `StoreError::AlreadyOpen`, and clones share the existing owner. Across processes, a companion writer lock enforces one `ReadWrite` owner. `SharedSqlite` and `ReadOnly` secondary opens share the file safely. See [Storage compatibility](storage-compatibility.md#one-owner-per-process).
- **Mutating operations reserve writes first.** `BEGIN IMMEDIATE` precedes any claim or revision read.

`Mind::open` performs one registry read, and every later operation re-reads live state in its own transaction. The handle caches no grant and confers no grant, and `minds::list` and `minds::get` read the registry under the caller's live grants. `capture`, `recall`, and `review` call the memory adapter, and the lifecycle operations send one request each to that adapter. `knowledge_get`, `knowledge_put`, and `knowledge_list` call the scoped store on the row's collection, while `cognition_read` and `deliberate` reach the current judgment and its workflows. The [facade operation table](../.agents/specs/architecture/facade.md#the-operations) lists each call's composition and transaction.

## What Mindcore does not do

The facade and `MindcoreSurface` expose Mind-level operations only. Space-level capabilities beneath them form an advanced API that Mindcore does not expose on the facade, and operations not served per Mind are not composed (see [facade non-goals](../.agents/specs/architecture/facade.md#non-goals)).

Mindcore opens no listener, transport, or identity provider. Mind Viewer is the application UI. Mindcore does not move existing data between stores or providers, and it ships no data migration or upgrade tool. Listeners, transports, identity, and data movement belong to the host, and the runtime refuses to invent them.
