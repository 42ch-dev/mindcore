# mindcore-runtime

`mindcore-runtime` is the single recommended Rust entry-point crate for Mindcore: it provides the `Mind` facade, the in-process `minds::{create, list, get}` entry points, and re-exports the storage, boundary, and SPI types Rust hosts need (`MindStore`, `TenantDb`, `TenantAuthorities`, `OpenMode`, `AccessMode::SharedSqlite`, `CallerId`, `MindId`, `KnowledgeScope`, `SpokeResult`, and the workflow/provider traits). Most Rust hosts only need to depend on `mindcore-runtime`.

## Single-source rule

Take the whole Mindcore crate family from one source: use the registry only when a supported family release exists, otherwise use one Git revision (`{ git = "https://github.com/42ch-dev/mindcore" }`). Do not mix registry crates and Git crates across the family, or your build can load two incompatible copies of the same types.

## Cargo features

`default = ["spoke", "deliberation"]` (transport-free). Narrow or expand the build with `default-features = false`:

| Feature | What it enables |
| --- | --- |
| `knowledge` | Document grammar, compiler, and bare-Git store only — no SQLite and no SPOKE protocol adapter. |
| `spoke` | Implies `knowledge`; adds the `Mind` facade, SPOKE protocol adapter, and in-process entry points (transport-free). |
| `deliberation` | Implies `spoke`; adds the reasoner-driven settlement leg (`Mind::deliberate`) and forwards `mindcore-spi/deliberation`. |
| `serving` | Opt-in Connect serving surface; implies `deliberation` and `spoke`, enables `mindcore-sqlite/serving`, and adds `spoke-connect` (with `remote-adapter`) plus `tokio-completion`. |
| `tokio-completion` | Host-selected async executor adapter (off by default). |

`test-gates` is a dev-dependency-only fault-injection seam and must never be enabled by hosts.

## Quick usage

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

For multi-process access, use `MindStore::open_with_mode` with `OpenMode::{ReadWrite, ReadOnly, Auto}` (for example, `MindStore::open_with_mode(db_path, OpenMode::Auto)` — under `OpenMode::Auto`, a secondary process may open in `AccessMode::SharedSqlite` when another process holds the companion writer lock).

For a complete runnable program, run `cargo run --locked -p mindcore-runtime --example mind_facade` from the repository checkout.

## Documentation

- [Quickstart](https://github.com/42ch-dev/mindcore/blob/main/docs/quickstart.md)
- [Concepts and record model](https://github.com/42ch-dev/mindcore/blob/main/docs/concepts.md)
- [Serving a peer](https://github.com/42ch-dev/mindcore/blob/main/docs/serving.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [License (Apache-2.0)](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
