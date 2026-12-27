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

For multi-process access, call `MindStore::open_with_mode` with `OpenMode::{ReadWrite, ReadOnly, Auto}`, such as `MindStore::open_with_mode(db_path, OpenMode::Auto)`. Under `OpenMode::Auto`, a secondary process may open in `AccessMode::SharedSqlite` when another process holds the companion writer lock. In `SharedSqlite` mode, journal-less `review`, `review_with_receipt`, and `dismiss_candidate` also run concurrently (gated by live `review` grants); attaching a `journal_dir` publisher keeps two-phase projection `ReadWrite`-only. `Mind::knowledge_supersede` and `Mind::knowledge_revoke` retire live Knowledge entries with `KnowledgeRetireOutcome` and require exclusive `ReadWrite` ownership.

To run a complete program, execute `cargo run --locked -p mindcore-runtime --example mind_facade` from the repository checkout.

## Documentation

- [Quickstart](https://github.com/42ch-dev/mindcore/blob/main/docs/quickstart.md)
- [Concepts and record model](https://github.com/42ch-dev/mindcore/blob/main/docs/concepts.md)
- [Serving a peer](https://github.com/42ch-dev/mindcore/blob/main/docs/serving.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [Apache-2.0 license](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
