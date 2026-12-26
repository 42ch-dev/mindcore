# mindcore-sqlite

`mindcore-sqlite` is an internal foundation crate of Mindcore, published publicly because crates.io requires transitive dependencies in the public dependency graph to be published alongside entry crates — most users should depend on an entry-point crate instead: [`mindcore-runtime`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-runtime/README.md) (Rust), [`mindcore-nshm`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-nshm/README.md) (Native Shell / TypeScript), or [`mindcore-cli`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-cli/README.md) (CLI / stdio MCP).

## What it provides

SQLite WAL storage adapter implementing Mindcore's record, knowledge, cognition, grant, receipt, and vector persistence over one local database file:

- **Single writer, unlimited readers across processes** — writers hold a companion OS lock (`<store-dir>/.<db-file-name>.writer.lock`), while readers open with `PRAGMA query_only = ON`.
- **Open and access modes** — `MindStore::open_with_mode` supports `OpenMode::{ReadWrite, ReadOnly, Auto}` (`MindStore::open` defaults to `OpenMode::ReadWrite`), including `AccessMode::SharedSqlite` for single-transaction atomic writes when another process owns exclusive writes.
- **Immutable append-only migrations and offline SQLx cache** — ships the append-only embedded migration set and offline `.sqlx` query cache so consumers compile without `DATABASE_URL`.

## Cargo features

- `default = []` — neutral storage modules.
- `serving` — adds `spoke-connect` (with `remote-adapter`) for Connect composition and serving builds.
- `test-gates` — dev-dependency-only fault-injection seam; never enabled by hosts.

## Documentation

- [Storage compatibility](https://github.com/42ch-dev/mindcore/blob/main/docs/storage-compatibility.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [License (Apache-2.0)](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
