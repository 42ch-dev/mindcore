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

## Identity-partitioned vectors

Vector caches are partitioned by canonical `identity_hash` so embeddings from different models or providers coexist in one database:

- `vectors` stores document section embeddings with primary key `(collection, entry_id, section_id, identity_hash)`. A row is usable only when its 32-character `section_fingerprint` matches the current `sections.fingerprint`. `vectors` also has the `vectors_identity` index on `identity_hash`.
- `knowledge_vectors` stores Knowledge entry embeddings with primary key `(collection, entry_id, identity_hash)`. Freshness is checked by `revision`, and the `knowledge_vectors_identity` index covers `identity_hash`.
- `memory_embedding_vectors` stores Memory record embeddings with primary key `(record_id, identity_hash)`, `record_revision` freshness, and the `memory_embedding_vectors_identity` index on `identity_hash`.

[`0028_knowledge_vectors.sql`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-sqlite/migrations/0028_knowledge_vectors.sql) drops and rebuilds `vectors` with `section_fingerprint` and `identity_hash` in its key, and creates `knowledge_vectors`. The earlier derived section vectors are disposable and are not migrated.

`vectors::identity_hash(provider_id, model_id, model_version, dim)` computes the 64-character lowercase hex SHA-256 of the RFC 8785 JCS JSON object `{"dim":...,"model_id":...,"model_version":...,"provider_id":...}`. Strings are hashed as exact bytes with no trimming, case folding, or Unicode normalization. It rejects `dim == 0`, dimensions beyond the canonical JSON safe-integer range, and dimensions whose `4 * dim` blob length overflows `usize`. `mindcore-runtime` also re-exports this function as `identity_hash`.

An upsert replaces the row for the same business key and identity and leaves other identities untouched. Section vector search joins on both `identity_hash` and the current `section_fingerprint`. Hybrid ranking fuses lexical and vector hits by reciprocal rank, and vector readiness is `served` only when an admitted row matches the exact identity and ranks.

`vectors` provides identity and record delete helpers:

- `delete_identity_vectors(executor, identity_hash)` deletes `memory_embedding_vectors` rows for one hash.
- `delete_document_identity_vectors(executor, identity_hash)` deletes `vectors` rows for one hash.
- `delete_knowledge_identity_vectors(executor, identity_hash)` deletes `knowledge_vectors` rows for one hash.
- `delete_record_vectors(executor, record_id)` deletes all of one Memory record's vector rows across identities inside its tombstone transaction.

For whole-identity retirement across all three tables, hosts call [`MindcoreSurface::retire_embedding_identity`](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-runtime/README.md) on `mindcore-runtime`'s `MindcoreSurface` (with the `serving` feature) instead of running these helpers by hand. It clears the matching cached query vector and deletes the three partitions' rows for that hash in one transaction. It does not drain recalls or fills already in flight, so a fill that commits later can recreate rows.

## Cargo features

The crate defines these Cargo features:

- `default = []` provides neutral storage modules.
- `serving` adds `spoke-connect` with `remote-adapter` for Connect composition and serving builds.
- `test-gates` is a dev-dependency fault-injection feature. Hosts must never enable it.

## Documentation

- [Storage compatibility](https://github.com/42ch-dev/mindcore/blob/main/docs/storage-compatibility.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [Apache-2.0 license](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
