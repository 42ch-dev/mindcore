# Storage compatibility

`MindStore::open` and the mode-aware open functions in `mindcore-sqlite`, `mindcore-runtime`, and `mindcore-nshm` each own one SQLite file, one connection, and one embedded migration set (`crates/mindcore-sqlite/migrations/`, compiled in by `sqlx::migrate!`). This page defines the compatibility contract for those files from the first published release onward, and it lists every database state that `open` accepts or refuses.

## One owner per process

Within one process, a single `OwnerRegistry` tracks database ownership for both `MindStore` and `TenantDb`. A canonical database file allows at most one `ReadWrite` owner: a second independent `ReadWrite` open is refused with `StoreError::AlreadyOpen` while an active `ReadWrite` owner holds the file. `ReadOnly` and `SharedSqlite` secondary opens share the file safely with a live `ReadWrite` owner and with one another.

`MindStore::from_tenant` reuses an already-opened `TenantDb` connection handle instead of claiming the file a second time. A conflicting independent `ReadWrite` open returns `StoreError::AlreadyOpen` and leaves both the existing owner and the file untouched. Clones of the store's connection handle share that one connection and owner. Calling `close` releases the claim so a later open can reopen the file. One connection serves every operation, and the store opens no second connection for an accepted file.

### Multi-process single-writer and unlimited readers

Across processes, Mindcore extends the Route B single-writer and unlimited-readers model with Route A-lite (`AccessMode::SharedSqlite`) and append-only migrations in `crates/mindcore-sqlite/migrations/` (tracked by `tooling/migrations/migrations.lock.json`, for example `0027_memory_extensions.sql`). For design rationale, read the decision records for [multi-process single-writer and readers](../.agents/adr/implemented/architecture/2026-12-25-multiprocess-single-writer-readers.md), [concurrent SQLite Route A-lite](../.agents/adr/implemented/architecture/2026-12-25-concurrent-sqlite-route-a-lite.md), and [pure-SQLite review in `SharedSqlite`](../.agents/adr/implemented/architecture/2026-12-26-shared-sqlite-pure-review.md), and the pattern note on [shared lock space on macOS](../.agents/knowledge/architecture-patterns/a-process-lock-shares-the-databases-lock-space.md).

These lock and file checks apply across processes:

- **Per-database companion writer lock.** Exclusive `ReadWrite` owners take a non-blocking exclusive advisory lock on `<store-dir>/.<db-file-name>.writer.lock`. They never call `flock` on the `.sqlite3` file itself, because macOS shares `flock` with SQLite's lock space and deadlocks reads and opens. Naming the lock after the canonical database leaf lets independent databases coexist in one directory. The lock file opens with `O_NOFOLLOW | O_NONBLOCK` and owner-only permissions (`0o600` on Unix). Symlinks, FIFOs, directories, other non-regular files, and hard links (`nlink() > 1`) are refused without following, unlinking, or truncating them. Normal teardown unlocks the file on drop. On `SIGKILL`, the kernel releases the lock.
- **Hard-linked databases.** Opening a database with `nlink() > 1` fails with `StoreError::HardLinkRefused` on both read-write and read-only paths. Hard links bypass name-derived locks and split SQLite's name-keyed WAL.
- **Initialization lock.** `<canonical database directory>/.mindcore-open.lock` serializes the short classification, WAL setup, and migration window across cooperating openers. It is not a lifetime lock.

### Read-only mode, `SharedSqlite`, and writer promotion

Callers open with `OpenMode::{ReadWrite, ReadOnly, Auto}` and observe the effective `AccessMode::{ReadWrite, SharedSqlite, ReadOnly}`:

- `ReadWrite` (the default) requires the companion writer lock and returns `StoreError::WriterLocked` when another process holds it.
- `ReadOnly` never takes the writer lock, runs no migrations, and leaves the main database bytes, `-wal` frames, journal mode, and directory entries untouched. On a live WAL database, SQLite may create or update the rebuildable `-shm` sidecar: `ReadOnly` relies on `PRAGMA query_only = ON` as its write barrier rather than `SQLITE_OPEN_READONLY`, because live WAL readers (notably on macOS) need write access to map and coordinate `-shm` without failing with `SQLITE_BUSY` or `SQLITE_READONLY_DBMOVED`.
- `Auto` tries `ReadWrite` first, claiming `OwnerRegistry` before the companion writer lock. It falls back to `SharedSqlite` on either an in-process `ReadWrite` claim conflict (`StoreError::AlreadyOpen`) or the cross-process companion writer lock held by another process (`StoreError::WriterLocked`).

`SharedSqlite` (Route A-lite) uses `initialize_shared_sqlite` to validate the existing database under `OpenLock::acquire_shared_if_exists` and `PRAGMA query_only = ON`. Validation refuses symlinks, hard links (`nlink() > 1`), missing or empty databases (`NotInitialized`), lagging schemas (`MigrationRequired`), and incompatible schemas. Validation creates no files, does not take `.<db-file-name>.writer.lock`, runs no migrations, and does not change journal mode. After validation succeeds, it sets `PRAGMA query_only = OFF` so concurrent SQLite writes serialize through `BEGIN IMMEDIATE`, WAL, and `busy_timeout`. See the [concurrent SQLite Route A-lite ADR](../.agents/adr/implemented/architecture/2026-12-25-concurrent-sqlite-route-a-lite.md).

In `SharedSqlite` mode, single-transaction pure SQLite writes are admitted by `ConnectionHandle::ensure_sqlite_writable()` (and `ConnectionLease::ensure_sqlite_writable()`). On a `Mind` handle with no journal publisher bound, candidate and record mutations also settle in publisher-less pure-SQLite mode (`PublishMode::PureSqliteFresh`): each fresh stage settles inside the same `BEGIN IMMEDIATE` transaction through the adapter's `settle_journal`, writes no external projection file, and reads the committed receipt back before commit. The [Option 2a record mutation ADR](../.agents/adr/implemented/feature/2026-12-27-option2a-record-mutation.md) extends this publisher-less single-transaction mode to `update_record` and `delete_record` alongside review and dismissal. `ReadOnly` handles still refuse `READ_ONLY_SECONDARY`, a publisher-bound handle keeps two-phase projection exclusive to `ReadWrite`, and retained unsettled receipts from a prior publisher-bound run still return `OUTCOME_UNCERTAIN` until a publisher-bound `ReadWrite` handle recovers them. See the [pure-SQLite review ADR](../.agents/adr/implemented/architecture/2026-12-26-shared-sqlite-pure-review.md) and [the review fold in `facade.md`](../.agents/specs/architecture/facade.md#the-review-fold):

- In Rust: `capture`, `ensure_subject`, `fence_subject`, `issue_grant`, `revoke_grant`, and publisher-less `review`, `review_with_receipt`, `dismiss_candidate`, `update_record`, `delete_record`, `absorb`, `absorb_pending`, `consolidate` with `ConsolidateTarget::Cognition`, `deliberate` (feature `deliberation`), and `compact_retention`. Settlement re-checks the adapter's live grants (`review`/`records_write` for review, `records_write` for `update_record` and `delete_record`) plus subject, placement, and freeze gates. `update_record` and `delete_record` preserve `expected_revision` optimistic concurrency (a stale revision refuses `RevisionConflict`) and idempotent receipt replay. `delete_record` empties content, retains the tombstone row, and deletes its vectors in the same transaction, with no second settlement transaction or `OUTCOME_UNCERTAIN` window. `cognition_append` also runs in `SharedSqlite`: it checks `ensure_sqlite_writable()` and commits the append, carrier header update, and receipt in one `BEGIN IMMEDIATE` under live `knowledge_write` with no journal publisher. `reindex_vectors` embeds outside any SQLite transaction and writes its fresh vector cache rows in one `BEGIN IMMEDIATE`, which also runs under `SharedSqlite` when a serving embedder identity is bound. Publisher-less `absorb` and `absorb_pending` settle fresh candidates through the same pure-SQLite write boundaries; `absorb_pending` evaluates candidates sequentially and settles per candidate in its own write-boundary transaction, never one transaction across the sweep. Publisher-less `consolidate` admits only `ConsolidateTarget::Cognition` in `SharedSqlite` (matching `cognition_append`); `Knowledge` and `Both` refuse `READ_ONLY_SECONDARY` before any provider call (matching `knowledge_put`/`knowledge_supersede`), while `ReadWrite` admits every target. `deliberate` commits its cognition record in one pure-SQLite transaction. `compact_retention` runs in one `BEGIN IMMEDIATE` under live admin admission and the space-freeze gate, and reclaims over-cutoff settled receipt payloads as content-free tombstones, prunes over-cutoff applied journal rows, and sweeps expired pending candidates — never pending receipts, unsettled journal rows, active escalation markers, or consumed candidates. A bound journal publisher requires exclusive `ReadWrite` for `absorb` and for every `consolidate` target, refusing `SharedSqlite` with `READ_ONLY_SECONDARY`.
- In `mindcore-nshm`: `capture`, `ensureSubject`, `issueGrant`, `revokeGrant`, `review`, `updateRecord`, `deleteRecord`, and `absorbPending` when `journalDir` is omitted. `consolidate` with `target: "cognition"` is admitted on a publisher-less `"shared_sqlite"` handle while `"knowledge"` and `"both"` refuse `READ_ONLY_SECONDARY` (`"read_only"` refuses every target); `absorbPending` settles per candidate in separate write-boundary transactions. `listEscalations` is a read available in every mode, and `dismissEscalation` writes pure SQLite and refuses `"read_only"` with `READ_ONLY_SECONDARY`. `cognitionAppend` also runs in `"read_write"` and `"shared_sqlite"` through `sqlite_writable_writer`, and `reindexVectors` runs in both modes through `sqlite_writable_live` for its cache backfill. Both refuse `"read_only"` with `READ_ONLY_SECONDARY`. `absorb` and `deliberate` (feature `deliberation`) remain `"read_write"`-only in `mindcore-nshm` and refuse `"shared_sqlite"` with `READ_ONLY_SECONDARY`. Their exact input and receipt shapes are specified in [`native-shell-module.md`](../.agents/specs/architecture/native-shell-module.md).

Mixing a pure-SQLite `review` (promote), `update_record`, or `delete_record` with a later publisher-bound `update_record`, `promote_record`, or `delete_record` on the same record fails `journal_dir`'s predecessor compare-and-swap check, because the pure-SQLite write created no on-disk `records/<id>.md` projection. Keep one settlement medium for a record's projection lineage.

Operations that coordinate non-SQLite state or multi-step workflows require `ReadWrite` mode. In `SharedSqlite` mode, they fail fast with `READ_ONLY_SECONDARY` and `retry_class: "retryable"`:

- Publisher-attached two-phase `journal_dir` projection `review`, `review_with_receipt`, `dismiss_candidate`, `update_record`, and `delete_record`.
- Publisher-required `create_record` and `promote_record` (these two require a bound publisher even under `ReadWrite`, except that a no-op promotion answers `Ready` and commits without publishing).
- Unsettled `write_receipt` evidence walks and read-repair. Persisted terminal receipts still answer directly.
- Bare-Git and multi-step `ingest`, publisher-bound `absorb`, `consolidate` with `Knowledge`/`Both` under a publisher-less handle or any target under a publisher-bound handle, `knowledge_put`, `knowledge_supersede`, `knowledge_revoke` (`supersedeKnowledge`, `revokeKnowledge`), `adopt`, `create_mind`, and `save_profile`.
- `freeze`, `unfreeze`, and repository activation, sweep, and split transitions.

A `ReadOnly` open sets `PRAGMA query_only = ON` so SQLite rejects any write, including raw SQL, while still cooperating with live WAL `-shm` readers. It sets `create_if_missing(false)` and runs zero migrations, zero `PRAGMA journal_mode = WAL` changes, and zero `ensure_migrations_table` writes. The rebuildable `-shm` sidecar is the one exception to byte-level read-only operation: SQLite may create or update it on a live WAL database as shared-memory reader coordination state, never as store data. Missing or empty databases return `NotInitialized`. Databases whose applied migration set lags behind the embedded set return `MigrationRequired`. Refusals for newer, divergent, unrecognized, or dirty schemas apply without touching bytes.

Both `ReadOnly` and `SharedSqlite` tenant authorities open the bare-Git knowledge store with `ReadOnlyStore::open_read_only`. They perform zero Git writes, locks, recovery steps, or sentinel writes.

A `ReadOnly` or `SharedSqlite` secondary handle can call `try_promote_writer()` (using `create_if_missing(false)`) after the previous writer exits. It attempts to take the companion writer lock and promote the handle to `AccessMode::ReadWrite`. If the lock is still held, it returns `StoreError::WriterLocked` and leaves the existing handle and access mode usable.

### Bounded `history_dedup` state

`history_dedup` is the served history's prune dedup record (`crates/mindcore-runtime/src/history_dedup.rs`). It has no timestamp column and is never aged out by a clock or TTL: a recorded row lives for the pinned lifetime of the store unless the table is recreated. Growth is bounded by a fixed per-`(namespace, principal)` row cap owned by `HISTORY_DEDUP_CAPACITY`; at the cap a fresh key answers `Evicted` (Connect's `RECEIPT_EXPIRED`) without executing the prune, while another principal on the same collection keeps its own quota. This bound is independent of API retention compaction: `compact_retention` reclaims over-cutoff settled receipt payloads as content-free tombstones, prunes over-cutoff applied journal rows, and sweeps expired pending candidates but never deletes `history_dedup` rows, pending receipts, unsettled journal rows, active escalation markers, or consumed candidates.

### Worker-owned teardown

Each handle's connection worker owns teardown through its `ExitGuard`. Across `close`, last-handle drop, send or wake failure, and unwind, it runs five steps in order:

1. Mark the handle closed, disconnect its command channel, and wake queued waiters.
2. Wait until every active connection lease returns its connection.
3. Close the SQLite connection explicitly on the worker thread.
4. Drop the owner guard to unlock the OS companion writer lock before releasing the in-process `OwnerRegistry` claim.
5. Mark the handle exited and notify all close waiters.

Because the OS writer lock and in-process claim release only after SQLite closes, callers see a clean hand-off with no dangling owners. This holds whether `close` resolves or another process observes the unlocked lock file.

## Published set

The published set is `tooling/migrations/migrations.lock.json` at the newest `migrations-v*` marker. The file is an ordered array of `{ "file", "sha256" }` entries naming every migration file that has reached the registry. `release.yml` pushes that marker once `mindcore-sqlite` uploads, which happens before the full crate cohort finishes. The marker records what consumers have, not the later `v<version>` tag. For history before any marker existed, the newest stable `v*` release stands in as the baseline.

A prerelease tag is not publication. Prereleases never upload, so the lock at a `v*` tag with a `-` suffix can list appended files that no registry version contains. The working tree's lock is the same file and may also list unpublished files. A file becomes published when a release uploads `mindcore-sqlite` with that file's entry in the lock. Published files are immutable.

## What `open` accepts

`open` acquires `<canonical database directory>/.mindcore-open.lock` before opening the database and holds it until the serving connection exists. One read-write connection runs the entire initialization window. A single catalog snapshot classifies the file, WAL turns on only for an accepted file (with foreign keys and a busy timeout enabled), and the migrator runs on that connection. Cooperating openers (direct and tenant, in one process or several) serialize, so no opener classifies a file while another initializes it. The lock is advisory. A program that writes the file without taking the lock is outside this promise. No other compatibility path exists.

The table lists each applied state relative to the embedded set and the result from `open`.

| Applied state, relative to the embedded set | Result |
| --- | --- |
| Applied set matches the embedded set (every version applied, every checksum equal) | Accepted. The database reopens with its records. |
| Prefix (an earlier release's set, with later files pending) | Accepted. Pending files apply in order. |
| Superset (an applied version the embedded set does not contain, or an embedded set older than the latest applied version) | Refused with `SchemaRefusalKind::NewerSchema`. `version` is the first unknown or too-new version. |
| Divergent (an applied version is embedded, but its checksum differs) | Refused with `SchemaRefusalKind::DivergentSchema`. `version` is the mismatched version. |
| Subset with a gap (a recorded version is missing before a later applied version) | Refused with `SchemaRefusalKind::DivergentSchema`. `version` is the first missing version. |
| Nonempty file with user tables and no `_sqlx_migrations` table | Refused with `SchemaRefusalKind::UnrecognizedSchema` before the table is created. |
| Nonempty file with user tables and an empty `_sqlx_migrations` table | Refused with `SchemaRefusalKind::UnrecognizedSchema` before WAL setup and migration. An empty table does not prove a new file, and `0001` would rerun over existing tables. |
| Migration table records an unfinished migration (`success = false`) | Refused with `SchemaRefusalKind::DirtySchema`. `version` is the dirty version. |
| Symbolic link at the store's leaf path | Refused as `InvalidInput` (an I/O error inside `StoreError::Sqlx`) before the open claim or any SQLite work. The link is not followed, so the link and its target cannot be claimed as two databases. |

Classification checks `UnrecognizedSchema` first. Any file with user tables and no usable applied history (a missing or empty migration table) is refused immediately. All other files are classified in this order: dirty, unknown or newer, checksum mismatch, gap.

### Error types and wire format

`MindStore::open` returns `StoreError::Schema(SchemaRefusal { kind, applied, embedded, version })` for every schema refusal, and `StoreError::Sqlx` for a connection or storage failure. `UnrecognizedSchema` sets `applied` to empty and `version` to `None`, because there is no usable history to read. Every other refusal kind reports the observed applied versions and the first offending version.

`SchemaRefusalKind::as_str` returns one of four stable names: `schema_newer`, `schema_divergent`, `schema_unrecognized`, or `schema_dirty`.

Hosts that expose schema refusals on the wire use `SchemaRefusal::into_spoke_reject` (the daemon, the SPOKE write path, and `mindcore-nshm` all use it). The wire shape contains these fields:

- Code: `INVALID_STATUS`
- Message: `"the database schema is not compatible with this build"`
- Details: `{"kind": ..., "applied": [...], "embedded": [...], "version": ...}`

### Byte preservation on refusal

A refusal rewrites neither the main database nor a `-wal` file that still holds committed frames. The connection opens without a journal mode, WAL applies only after classification accepts the file, and the refusal connection closes with checkpoint-on-close disabled. SQLite therefore cannot fold a pending WAL into the main file or remove it on close. Once all connections are quiescent, the main file and `-wal` bytes remain unchanged. The `-shm` file is rebuildable coordination state and may change. The lock artifact stays beside the database after success, refusal, and crash.

A new, missing, or empty file is not a refusal. `open` creates the migration table, applies the full embedded set, and serves the database.

### Migration failures during open

A migration failure leaves no open handle. What remains on disk depends on the SQLx execution path:

- **Ordinary migration files.** The file's SQL and its `_sqlx_migrations` row run in one transaction. A failure rolls back both, leaving no schema change and no row, while earlier committed files remain applied. Reopening retries the remaining files. Environment failures (such as a full disk, a lock, or a collision that the operator fixes) can succeed on retry. Persistent failures refuse again instead of serving a partial schema.
- **No-transaction migration file.** `0020_cognition_append_prior_shape.sql` declares `-- no-transaction` because it runs `PRAGMA foreign_keys = OFF` outside a transaction. It brackets its own `BEGIN ... COMMIT`. A failure inside that bracket rolls back and records no row. A failure after its commit and before its row is written leaves the schema applied with no row. The next `open` reruns the file over existing tables and fails with an execution error. Keep such a store and treat it like a refused store. Recover from a known-good copy or a build repaired for that history.
- **Timing update failure.** After committing a file and its row, SQLx writes `execution_time` in a separate update. If that update fails, the schema and row are already committed (`success = true`, `execution_time = -1`). `open` returns the error, and the next `open` accepts and serves the store. Only the timing column stays at `-1`.

A recorded unfinished migration is a separate state. An applied `_sqlx_migrations` row with `success = false` refuses as `DirtySchema` on every build that checks that row, including the build that wrote it. Retrying does not clear it. Keep the store and recover from a known-good copy or a diagnosed repair of that row. `open` never rewrites it.

### Historical baseline and appended migration

At the [initial release](https://github.com/42ch-dev/mindcore/releases), the embedded set was only `0001_init.sql`. That release ran the migrator directly and recorded `{1}` in `_sqlx_migrations`. It accepted only `{1}` and answered any other row set with SQLx's own migration error. `SchemaRefusal` did not exist then, and no files could be appended. That single-file set is a historical baseline. The current build embeds the full sequence of `NNNN_*.sql` files in `crates/mindcore-sqlite/migrations/` (tracked in `tooling/migrations/migrations.lock.json`) and classifies mismatches with `SchemaRefusalKind`.

As an example additive migration, `0027_memory_extensions.sql` in `crates/mindcore-sqlite/migrations/` (tracked in `tooling/migrations/migrations.lock.json`) adds `extensions_json TEXT NOT NULL DEFAULT '{}'` with `CHECK (json_valid(extensions_json) AND json_type(extensions_json) = 'object')` to both `memory_candidates` and `memory_records`. Existing rows written before that migration default to `'{}'` without rewriting stored payloads. Malformed or non-object JSON values fail at the SQLite constraint check.

`0028_knowledge_vectors.sql` is a later appended cache migration. It drops and recreates the derived document-section `vectors` cache with `section_fingerprint` and `identity_hash` in its schema (dropping only derived rows), and adds `knowledge_vectors` for Knowledge entry vectors with `identity_hash` and the entry `revision` as a freshness marker. The existing `memory_embedding_vectors` table keeps its shape from `0001_init.sql`. All three are derived caches whose contents can be rebuilt with `Mind::reindex_vectors` rather than canonical records. Column layouts, primary keys, and freshness rules are owned by [`embedding-vector-store.md`](../.agents/specs/data/embedding-vector-store.md) and are not restated here.

### Forward-only movement and recovery

Later releases only append migrations. A database recorded at release *N*'s set opens under release *N* and under every later release, which applies the pending appended files in order. Forward migration is the only supported movement. A database does not open under an earlier release, because its row set is a superset there. It also does not open under any release that rewrote or removed an applied file. `open` never repairs, downgrades, or interprets a database. It only reopens, appends pending files, or refuses with a typed refusal.

Never recover a schema refusal in place, and never recreate the database as a recovery step.

| Refusal | Store state | Recovery |
| --- | --- | --- |
| `NewerSchema` | Contains an applied version this build does not embed | Keep the store. Open it with a build that embeds every applied version. |
| `DivergentSchema`, changed checksum | Contains an applied version whose file differs from the recorded checksum | Keep the store. Open it only with the build whose embedded file matches the recorded checksum. |
| `DivergentSchema`, gap | Missing a recorded version before a later applied version | Keep the store. A build that still lists the missing version refuses it. Use a known-good copy, or a build whose embedded set starts with the observed versions and matching checksums. |
| `UnrecognizedSchema` | Contains user tables and no usable applied history (missing or empty migration table) | Keep the store. Open it only with a build that knows that schema. |
| `DirtySchema` | Records an unfinished migration | Keep the store. Recover from a known-good copy or a diagnosed repair. |

When keeping or copying any store, copy the database file together with its `-wal` sidecar (and `-shm`, when present). A WAL database can hold committed state in `-wal`, so copying only the main file can lose committed rows.

No build switch acts as a general recovery. A different build opens a refused store only when the observed applied versions form a prefix of its embedded set with matching versions, order, and checksums. Any remaining embedded files are pending forward work. A downgrade is not a general recovery.

A busy, locked, unreadable, or permission-denied database is not a migration mismatch. Fix the cause and retry.

## Rules for the migration set

Four rules govern the migration directory:

1. **Published files are immutable.** Bytes in the published baseline's lock may not change. SQLx records a checksum for each applied file, so any edit makes existing databases unopenable. The baseline is the newest `migrations-v*` marker, or the newest stable `v*` release for history before any marker existed. Before a file enters that baseline, edits to the file and its hash are visible to review, not to the checker.
2. **Schema changes only append.** Add a new file named `NNNN_<description>.sql`, where `NNNN` is greater than every locked prefix. Never edit, rename, split, or delete a file in a published lock, and never backfill a lower number.
3. **Appended files must apply on top of the published schema.** They run on existing databases and must not recreate the schema from scratch.
4. **Lock entries are reviewed and permanent.** Ordinary changes may add the lock entry in the same change. Otherwise, `--write-lock` adds every migration present when the release branch is cut. Any migration merged after the release branch is cut must already carry its lock entry, or the merge-time gate fails. Once a release uploads `mindcore-sqlite` with that entry (recorded by its `migrations-v*` marker), rule 1 applies permanently and the lock entry is never rewritten.

## Enforcement

Run `node tooling/migrations/check.mjs` with no arguments from any directory. The script reads the lock and the migrations directory, and it fails when any of these conditions holds:

- A locked file is missing.
- A locked file's `sha256` differs from the lock.
- A `NNNN_*.sql` file is present but unlocked, and its prefix does not come after every locked prefix.
- A `*.sql` file is present that does not match `NNNN_*.sql`. SQLx would run shorter prefixes, but this contract requires exactly four digits.

The script compares against two locks. It checks the working tree's lock and the baseline lock at the newest `migrations-v*` marker. For history before any marker existed, it falls back to the newest stable `v*` release. Comparing against the baseline stops an edit that changes both a published migration file and its lock hash in the same change.

An unlocked file with a greater prefix is an append and passes. Once its lock entry lands, its bytes are reviewed. The script prints the locked set, the present set, and the appended-but-unlocked files. It reports every violation and exits non-zero if any violation occurs.

When cutting a release branch, the release dispatch runs `node tooling/migrations/check.mjs --write-lock`. It runs every check above first, and it rewrites the lock only if all checks pass. A failed check never rewrites the lock. The run exits non-zero and leaves `migrations.lock.json` unchanged.

Adding lock entries by hand on ordinary changes keeps each entry inside code review. `--write-lock` only folds already merged and reviewed migrations at release time. A second run on an unchanged tree is a no-op.

## Historical publication

The [initial release](https://github.com/42ch-dev/mindcore/releases) published only `0001_init.sql`. Its `tooling/migrations/migrations.lock.json`, before `migrations-v*` markers existed, starts the historical matrix. The current `tooling/migrations/migrations.lock.json` covers the appended set. The [repository tags](https://github.com/42ch-dev/mindcore/tags) record which files each published or prerelease revision carried. A migration becomes published only when a release uploads `mindcore-sqlite` with its lock entry and the matching `migrations-v*` marker.

The following boundaries apply to legacy and refused stores:

- There is no data-movement path. Nothing reads and converts a database from another product, a fork's schema, or a pre-release checkout of this repository. If a pre-release checkout's `0001_init.sql` differs from the locked file, `open` refuses it with `DivergentSchema` (`version = 1`). Keep the refused file or a copy, and open it with the build whose checksum it carries.
- There is no upgrade tool, downgrade tool, schema rewriter, or compatibility shim. Forward movement happens only when the migrator applies appended files from a published set.
- A refusal leaves the store's bytes untouched. Recover by opening the store with a compatible build or keeping it as a backup. Recreating the store is never required and loses its records.
