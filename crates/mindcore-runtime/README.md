# mindcore-runtime

`mindcore-runtime` is the single recommended Rust entry-point crate for Mindcore. It provides the `Mind` facade and the in-process `minds::{create, list, get}` entry points. Most Rust hosts only need to depend on `mindcore-runtime`.

It re-exports the storage, boundary, and service provider interface types that Rust hosts need:

- `MindStore`, `TenantDb`, and `TenantAuthorities`
- `OpenMode` and `AccessMode::SharedSqlite`
- `CallerId`, `MindId`, and `KnowledgeScope`
- `KnowledgeRetireOutcome` (returned by `Mind::knowledge_supersede` and `Mind::knowledge_revoke`)
- `WriteLintRequest`, `WriteLintReport`, and `WriteLintViolation` for Write Lint prechecks
- `CognitionAppendRequest` and `CognitionAppendOutcome` for `Mind::cognition_append`, `ReindexVectorsReport` for `Mind::reindex_vectors`, and `identity_hash` for canonical vector partition hashes
- `SpokeResult` and the workflow and provider traits

## Single-source rule

Take the whole Mindcore crate family from one source: use matching published crates.io versions for stable builds, or pin one Git revision with `{ git = "https://github.com/42ch-dev/mindcore" }` for unreleased or prerelease changes. Do not mix registry crates and Git crates across the family, or your build can load two incompatible copies of the same types.

## Cargo features

The default feature set is `default = ["spoke", "deliberation"]` and has no transport. Narrow or expand the build by setting `default-features = false`:

| Feature | What it enables |
| --- | --- |
| `knowledge` | Document grammar, compiler, and bare-Git store only. Omits SQLite and the SPOKE protocol adapter. |
| `spoke` | Implies `knowledge`. Adds the `Mind` facade, the SPOKE protocol adapter, and the in-process entry points without transport. |
| `deliberation` | Implies `spoke`. Adds the reasoner-driven settlement step `Mind::deliberate` and forwards `mindcore-spi/deliberation`. |
| `serving` | Opt-in Connect serving support. Implies `deliberation` and `spoke`, enables `mindcore-sqlite/serving`, adds `tokio-completion`, and adds `spoke-connect` with `remote-adapter`. |
| `tokio-completion` | Host-selected async executor adapter, off by default. |

`test-gates` is a dev-dependency fault-injection feature. Hosts must never enable it.

## Quick usage

This example opens a store, creates a Mind, and opens a `Mind` handle:

```rust
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{CallerId, Mind, MindStore, SpokeResult};

async fn open_and_create(db_path: &std::path::Path) -> SpokeResult<Mind> {
    let store = MindStore::open(db_path).await.expect("open store");
    let owner = CallerId::new("caller_wren");
    let created = match minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Wren".to_string()),
            owner: owner.clone(),
        },
    )
    .await
    {
        SpokeResult::Ok(mind) => mind,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };

    Mind::open(&store, &owner, &created.id).await
}
```

For multi-process access, call `MindStore::open_with_mode` with `OpenMode::{ReadWrite, ReadOnly, Auto}`, such as `MindStore::open_with_mode(db_path, OpenMode::Auto)`. Under `OpenMode::Auto`, a secondary process may open in `AccessMode::SharedSqlite` when another process holds the companion writer lock. In `SharedSqlite` mode, journal-less (publisher-less) `review`, `review_with_receipt`, `dismiss_candidate`, `update_record`, and `delete_record` also run concurrently in one SQLite transaction (gated by live `review` or `records_write` grants, `expected_revision` compare-and-set, and idempotency keys); attaching a `journal_dir` publisher keeps two-phase projection `ReadWrite`-only. `create_record`, `promote_record`, multi-step `ingest`, `Mind::knowledge_supersede`, and `Mind::knowledge_revoke` still require exclusive `ReadWrite` ownership (`KnowledgeRetireOutcome`).

Shipped Mind facade and frame capabilities (contract details in [`facade.md`](https://github.com/42ch-dev/mindcore/blob/main/.agents/specs/architecture/facade.md)):

- **Unified three-layer `MindFrame`.** On an authenticated handle, `Mind::assemble_mind_frame` surfaces hard rules (`m1`/`m1_proc`), the carrier's derived `MindState` in `cognition` (`None` when no current-view record exists), admitted non-carrier, non-spec Knowledge entries in `fact_knowledge`, and `completeness_flags.retrieval_readiness` (lexical versus vector channel readiness from the frame's retrieval response, omitted on the wire when absent). `fact_knowledge` is ranked for the query by BM25 plus reciprocal-rank fusion with vector ranks when a query vector and matching Knowledge vectors exist, and in deterministic `entry_id` order for an empty query. The soft layers pack after `m2` and `cognition` from remaining budget and name over-budget items in `completeness_flags.truncated`. `retrieval_readiness.vector` is `served` only when an admitted section row or a `fact_knowledge` candidate matches the exact identity and ranks; a query vector with no matching rows never reports `served`. In `recall_context`, the registered carrier is excluded from `KnowledgeSlot.entries` and `tokens_used` while remaining covered by the pin snapshot digest.
- **Kernel-backed retired reads and typed provenance.** `Mind::knowledge_list_retired` (paged superseded/revoked rows) and `Mind::knowledge_history_chain` (bounded lineage plus revision checkpoints) require live `knowledge_read` and run in `ReadOnly` and `SharedSqlite` modes. Capture provenance under `extensions.mindcore.provenance_kind` is typed: `document_span` (default; `source_id` plus `quote_span` coordinates), `conversation_ref` (`conversation_id`, `turn_id`, `message_id`), and `manual_note` (`author_id`, `note`); non-document anchors carry no fabricated byte spans.
- **Embedder-aware search.** `Mind::search(query, limit)` embeds the query through the host-bound `Embedder` (installed with `MindProviders` via `with_providers`) when the embedder has a serving `identity()` and ranks vector results alongside lexical by reciprocal rank; without an embedder, without an identity, or when the embedder answers `EmbeddingsUnavailable`, it falls back to lexical unchanged. `Mind::search_with_vector(query, vector, limit)` ranks a caller-supplied `mindcore_spi::VectorQuery` alongside lexical without calling the host embedder. Both keep per-candidate and per-hit live grant admission on the served read path.

To run a complete program, execute `cargo run --locked -p mindcore-runtime --example mind_facade` from the repository checkout.

## Write Lint and cognition append

External writes run the pure, zero-network rules from `mindcore_base::write_lint` (see the [`mindcore-base` README](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-base/README.md)). They cover `capture`, `absorb`, `create_record`, `update_record`, `knowledge_put`, `knowledge_put_carrier`, `review` (only new `content_override` and fragment content; staged candidate payloads were already linted at capture or absorb), `write_document`, `import_documents` and `import_source_documents`, and `cognition_append`. `promote_record` writes no content and skips lint. Documents are not subject to the 64 KiB `MAX_TEXT_BYTES` text ceiling.

A lint refusal is `SpokeResult::Reject` with `SpokeRejectCode::InvalidInput` and message `"write failed lint checks"`. Its `details` carry `"code": "WRITE_LINT_FAILED"`, `"retry_class": "terminal"`, and `"violations": [...]`, where each violation holds `rule`, `field`, `message`, and `hint`. Secret values are never echoed.

`Mind::lint_write(request: WriteLintRequest) -> SpokeResult<WriteLintReport>` is a read-only precheck that writes nothing. Rule violations come back in `SpokeResult::Ok(WriteLintReport { ok: false, violations })` rather than `SpokeResult::Reject`:

- `WriteLintRequest::Memory { subject, context, content, extensions }` (`subject` and `context` are ignored by lint) and `Knowledge { entry }` and `Document { text }` run pure rules only.
- `Cognition { record }` also runs record shape validation and, when the record cites evidence, opens a deferred SQLite transaction to check cited references and rolls it back. Cited evidence must exist in this Mind and be live-readable by the caller; a missing or unreadable reference produces the `evidence_unavailable` violation, and storage or decoding failures propagate as `SpokeResult::Reject`. A cognition record that passes the pure lint rules but fails shape validation returns a validation `SpokeResult::Reject`.

`Mind::cognition_append(CognitionAppendRequest { record, expected_carrier_revision, idempotency_key })` returns `SpokeResult<CognitionAppendOutcome { record_id, carrier_revision, append_seq, receipt, replayed }>`. After checking writable mode and validating the idempotency key, it opens one transaction that checks live `knowledge_write` admission, replays a matching receipt for operation `"cognition.append"`, runs Write Lint, validates the cognition record, checks cited evidence for existence and live readability, and fences on `expected_carrier_revision`. A replay returns the recorded outcome before lint and record validation. Any refusal rolls back the transaction, and a committed append triggers no vector auto-fill.

## Vector auto-fill, reindex, and identity retirement

When the handle's serving embedder has an `EmbeddingIdentity`, post-write best-effort auto-fill embeds vectors after Memory writes (`create_record`, `update_record`, `promote_record`, and `review`), Knowledge writes (`knowledge_put` and `knowledge_put_carrier`), and `write_document`. Auto-fill failures never roll back or misreport the durable write, and an idempotent replay triggers no provider work. Batch document imports do not auto-fill document vectors; call `reindex_vectors` to recover them.

`Mind::reindex_vectors() -> SpokeResult<ReindexVectorsReport { document_sections, knowledge_entries, memory_records, batches }>` backfills missing vectors:

- Without a serving embedder identity, it returns an all-zero report with zero SQL and zero provider work, before authorization checks.
- With one, it requires live `knowledge_read` and `recall` grants, reads live non-spec non-retired Knowledge entries, ready projected document sections, and live non-tombstone non-archived Memory records, and embeds them in batches of 32 outside any transaction.
- It writes fresh rows only after re-checking entry revision or section fingerprint, inside one `BEGIN IMMEDIATE` transaction. Stale items are skipped, a provider or storage failure writes no rows, and rows belonging to other identities or stale rows are left in place.

`identity_hash` at the crate root computes the canonical partition hash for an `EmbeddingIdentity` (see the [`mindcore-sqlite` README](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-sqlite/README.md)).

To retire an embedding model across all vector partitions, call `MindcoreSurface::retire_embedding_identity(&self, identity: &EmbeddingIdentity) -> SpokeResult<u64>` on `MindcoreSurface` from runtime serving, which requires the `serving` feature. It is not a method on `Mind` and not an SPI trait. It clears the cached query vector when it belongs to `identity` and deletes rows from `memory_embedding_vectors`, `vectors`, and `knowledge_vectors` for that `identity_hash` in one transaction, returning the total rows deleted. It does not drain recalls or fills already in flight for that identity, and a fill that commits afterwards can recreate rows. Call it between recalls.

## Documentation

- [Quickstart](https://github.com/42ch-dev/mindcore/blob/main/docs/quickstart.md)
- [Concepts and record model](https://github.com/42ch-dev/mindcore/blob/main/docs/concepts.md)
- [Serving a peer](https://github.com/42ch-dev/mindcore/blob/main/docs/serving.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [Apache-2.0 license](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
