# mindcore-runtime

`mindcore-runtime` is the single recommended Rust entry-point crate for Mindcore. It provides the `Mind` facade and the in-process `minds::{create, list, get}` entry points. Most Rust hosts only need to depend on `mindcore-runtime`.

It re-exports the storage, boundary, and service provider interface types that Rust hosts need:

- `MindStore`, `TenantDb`, and `TenantAuthorities`
- `OpenMode` and `AccessMode::SharedSqlite`
- `CallerId`, `MindId`, and `KnowledgeScope`
- `KnowledgeRetireOutcome` (returned by `Mind::knowledge_supersede` and `Mind::knowledge_revoke`)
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

- **Unified three-layer `MindFrame`.** On an authenticated handle, `Mind::assemble_mind_frame` surfaces hard rules (`m1`/`m1_proc`), the carrier's derived `MindState` in `cognition` (`None` when no current-view record exists), admitted non-carrier, non-spec Knowledge entries in `fact_knowledge`, and `completeness_flags.retrieval_readiness` (lexical versus vector channel readiness from the frame's retrieval response, omitted on the wire when absent). The soft layers share remaining budget after `m2` and name over-budget items in `completeness_flags.truncated`. In `recall_context`, the registered carrier is excluded from `KnowledgeSlot.entries` and `tokens_used` while remaining covered by the pin snapshot digest.
- **Kernel-backed retired reads and typed provenance.** `Mind::knowledge_list_retired` (paged superseded/revoked rows) and `Mind::knowledge_history_chain` (bounded lineage plus revision checkpoints) require live `knowledge_read` and run in `ReadOnly` and `SharedSqlite` modes. Capture provenance under `extensions.mindcore.provenance_kind` is typed: `document_span` (default; `source_id` plus `quote_span` coordinates), `conversation_ref` (`conversation_id`, `turn_id`, `message_id`), and `manual_note` (`author_id`, `note`); non-document anchors carry no fabricated byte spans.
- **Embedder-aware search.** `Mind::search(query, limit)` embeds the query through the host-bound `Embedder` (installed with `MindProviders` via `with_providers`) when the embedder has a serving `identity()` and ranks vector results alongside lexical by reciprocal rank; without an embedder, without an identity, or when the embedder answers `EmbeddingsUnavailable`, it falls back to lexical unchanged. `Mind::search_with_vector(query, vector, limit)` ranks a caller-supplied `mindcore_spi::VectorQuery` alongside lexical without calling the host embedder. Both keep per-candidate and per-hit live grant admission on the served read path.

To run a complete program, execute `cargo run --locked -p mindcore-runtime --example mind_facade` from the repository checkout.

## Documentation

- [Quickstart](https://github.com/42ch-dev/mindcore/blob/main/docs/quickstart.md)
- [Concepts and record model](https://github.com/42ch-dev/mindcore/blob/main/docs/concepts.md)
- [Serving a peer](https://github.com/42ch-dev/mindcore/blob/main/docs/serving.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [Apache-2.0 license](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
