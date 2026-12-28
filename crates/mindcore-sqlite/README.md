# mindcore-sqlite

`mindcore-sqlite` is an internal foundation crate of Mindcore. Because crates.io requires public transitive dependencies on the registry, Mindcore publishes this crate with the entry-point crates. Most users should depend on an entry-point crate instead:

- [`mindcore-runtime`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-runtime/README.md) for Rust hosts.
- [`mindcore-nshm`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-nshm/README.md) for Native Shell and TypeScript hosts.
- [`mindcore-cli`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-cli/README.md) for the command-line tool and stdio MCP server.

## What it provides

This crate provides a SQLite Write-Ahead Logging storage adapter over one local database file. It implements Mindcore's record, knowledge, cognition, grant, receipt, and memory embedding persistence:

- One writer and unlimited readers share the database across processes. Writers hold a companion operating system lock file at `<store-dir>/.<db-file-name>.writer.lock`, and readers open with `PRAGMA query_only = ON`.
- `MindStore::open_with_mode` accepts `OpenMode::{ReadWrite, ReadOnly, Auto}`, and `MindStore::open` defaults to `OpenMode::ReadWrite`. `AccessMode::SharedSqlite` supports single-transaction atomic writes and, on publisher-less handles (no `journal_dir`), pure-SQLite `review`, `dismiss_candidate`, `update_record`, and `delete_record` when another process owns exclusive writes. The runtime's shared `ensure_settle_writable` fold settles these fresh stages inside the same `BEGIN IMMEDIATE` transaction (`PublishMode::PureSqliteFresh`) via the adapter's `settle_journal`, preserving `records_write` admission, `expected_revision` compare-and-set, and receipt replay.
- Knowledge release in `recall_context` ranks admitted entries with deterministic CJK and ASCII lexical scoring from `mindcore_base::tokenize` when a query is supplied, and excludes the registered cognition carrier (`exclude_entry_id`) from Knowledge packing and token accounting without removing it from the pin digest.
- Retired Knowledge storage helpers back `knowledge_list_retired` (keyset pages of superseded or revoked non-document rows) and `knowledge_history_chain` (bounded `superseded_by` / predecessor lineage with retained revision checkpoints, cycle and truncation flags); both are pure read transactions safe under `ReadOnly` and `SharedSqlite`. Hybrid lexical-plus-vector section retrieval fuses both channels by reciprocal rank (`retrieval::search`) over one admitted visible candidate set.
- The crate ships immutable, append-only embedded migrations and an offline `.sqlx` query cache so consumers compile without `DATABASE_URL`.

## Cargo features

The crate defines these Cargo features:

- `default = []` provides neutral storage modules.
- `serving` adds `spoke-connect` with `remote-adapter` for Connect composition and serving builds.
- `test-gates` is a dev-dependency fault-injection feature. Hosts must never enable it.

## Documentation

- [Storage compatibility](https://github.com/42ch-dev/mindcore/blob/main/docs/storage-compatibility.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [Apache-2.0 license](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
