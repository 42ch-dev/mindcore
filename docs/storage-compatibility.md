# Storage compatibility

`MindStore::open` (and the mode-aware open entries in `mindcore-sqlite`, `mindcore-runtime` and
`mindcore-nshm`) owns one SQLite file, one connection and one embedded migration set
(`crates/mindcore-sqlite/migrations/`, compiled in by `sqlx::migrate!`). This page is the contract
those files are held to from the first published release onward, and the matrix of databases `open`
accepts.

## One owner per process

Within one process, database ownership is tracked by a single unified `OwnerRegistry` shared by
both `MindStore` and `TenantDb`. A canonical database file admits at most one `ReadWrite` owner
(an independent `ReadWrite` open cannot coexist with it), while `SharedSqlite` and `ReadOnly`
secondary opens share safely with it and with one another, and `MindStore::from_tenant` reuses an
already-opened `TenantDb` connection handle instead of claiming the file a second time. A
conflicting independent `ReadWrite` open answers `StoreError::AlreadyOpen` and touches neither the
owner nor the file. Clones of the store's connection handle share that one connection and owner, and
`close` releases the claim so a subsequent open can reopen the file. One connection then serves
every operation; the store opens no second connection for the accepted file.

### Multi-process single-writer and unlimited readers

Across processes, Mindcore extends the Route B single-writer, unlimited-readers model with Route
A-lite (`AccessMode::SharedSqlite`) and append-only migration
`crates/mindcore-sqlite/migrations/0027_memory_extensions.sql`. See the decision records at
[`.agents/adr/implemented/architecture/2026-12-25-multiprocess-single-writer-readers.md`](../.agents/adr/implemented/architecture/2026-12-25-multiprocess-single-writer-readers.md)
and
[`.agents/adr/implemented/architecture/2026-12-25-concurrent-sqlite-route-a-lite.md`](../.agents/adr/implemented/architecture/2026-12-25-concurrent-sqlite-route-a-lite.md),
and the macOS lock-space pattern note at
[`.agents/knowledge/architecture-patterns/a-process-lock-shares-the-databases-lock-space.md`](../.agents/knowledge/architecture-patterns/a-process-lock-shares-the-databases-lock-space.md).

- **Per-database companion writer lock.** Exclusive `ReadWrite` owners acquire a non-blocking
  exclusive advisory lock on
  `<store-dir>/.<db-file-name>.writer.lock` — never `flock` on the `.sqlite3` file itself, because
  macOS shares `flock` with SQLite's lock space and deadlocks reads and opens. Keying the companion
  name by the canonical database leaf lets independent databases coexist in one directory. The lock
  file is opened with `O_NOFOLLOW | O_NONBLOCK` and owner-only permissions (`0o600` on Unix);
  symlinks, FIFOs, directories, other non-regular files and hard links (`nlink() > 1`) are refused
  without following, unlinking or truncating them. On normal teardown the lock is explicitly
  unlocked on drop; on `SIGKILL` the kernel releases it automatically.
- **Hard-linked databases refused.** Opening a database whose link count exceeds one
  (`nlink() > 1`) is refused with `StoreError::HardLinkRefused` on both read-write and read-only
  paths, because hard links bypass any name-derived lock and split SQLite's name-keyed WAL.
- **Separate initialization lock.** `<canonical database directory>/.mindcore-open.lock` remains
  unchanged and continues to serialize the short classification, WAL setup and migration window
  across cooperating openers; it is not a lifetime lock.

### Read-only mode, `SharedSqlite` (Route A-lite) and writer promotion

- **`OpenMode` and `AccessMode`.** Callers open with `OpenMode::{ReadWrite, ReadOnly, Auto}` and
  observe the effective `AccessMode::{ReadWrite, SharedSqlite, ReadOnly}`:
  - `ReadWrite` (default) requires the companion writer lock and fails with
    `StoreError::WriterLocked` when another process holds it.
  - `ReadOnly` never takes the writer lock and never mutates the store or directory.
  - `Auto` tries `ReadWrite` first and falls back to `SharedSqlite` when another writer (in-process
    or cross-process) holds ownership (`StoreError::AlreadyOpen` or `StoreError::WriterLocked`).
- **Route A-lite `AccessMode::SharedSqlite`.** `initialize_shared_sqlite` validates the existing
  database under `OpenLock::acquire_shared_if_exists` and `PRAGMA query_only = ON` — refusing
  symlinks, hard links (`nlink() > 1`), missing/empty databases (`NotInitialized`), lagging schemas
  (`MigrationRequired`) and incompatible schemas without creating files, taking
  `.<db-file-name>.writer.lock`, running migrations or changing journal mode — then switches
  `PRAGMA query_only = OFF` so concurrent SQLite writes serialize through `BEGIN IMMEDIATE` + WAL +
  `busy_timeout`. See the decision record at
  [`.agents/adr/implemented/architecture/2026-12-25-concurrent-sqlite-route-a-lite.md`](../.agents/adr/implemented/architecture/2026-12-25-concurrent-sqlite-route-a-lite.md).
- **Fail-closed write boundary in `SharedSqlite`.** Only single-transaction pure SQLite atomic
  writes are allowed via `ensure_sqlite_writable()`: `capture`, `ensure_subject`, `fence_subject`,
  `issue_grant` and `revoke_grant` (in `mindcore-nshm`: `capture`, `ensureSubject`, `issueGrant`,
  `revokeGrant`). Operations that coordinate non-SQLite state or multi-step workflows stay
  `ReadWrite`-only and fail fast with `READ_ONLY_SECONDARY` (`retry_class: "retryable"`):
  - the 2-phase `journal_dir` projection `review` family;
  - unsettled `write_receipt` evidence walks and read-repair (persisted terminal receipts still
    answer directly);
  - bare-Git and multi-step `ingest`, `absorb`, `knowledge_put`, `adopt`, `create_mind` and
    `save_profile`;
  - `freeze` / `unfreeze` and repository activation/sweep/split transitions.
- **Read-only SQLite open.** A read-only open uses `PRAGMA query_only = ON` so SQLite rejects any
  write — including raw SQL — while still cooperating with live WAL `-shm` readers. It sets
  `create_if_missing(false)` and runs zero migrations, zero `PRAGMA journal_mode = WAL` changes and
  zero `ensure_migrations_table` writes. Missing or empty databases are refused as
  `NotInitialized`, and databases whose applied migration set lags behind the embedded set are
  refused as `MigrationRequired` (schema refusals for newer, divergent, unrecognized or dirty files
  still apply without touching bytes).
- **Bare-Git knowledge pairing.** Both `ReadOnly` and `SharedSqlite` tenant authorities pair SQLite
  access with `ReadOnlyStore::open_read_only` for the bare-Git knowledge store, performing zero Git
  writes, locks, recovery steps or sentinel writes.
- **In-place writer promotion.** A `ReadOnly` or `SharedSqlite` secondary handle calls
  `try_promote_writer()` (using `create_if_missing(false)`) to attempt acquiring the companion
  writer lock and promoting the handle to `AccessMode::ReadWrite` once the previous writer exits.
  If the lock is still held, it returns `StoreError::WriterLocked` and leaves the existing handle
  and access mode intact and usable.

### Worker-owned teardown

Every handle's connection worker owns teardown via its `ExitGuard` across close, last-handle drop,
send/wake failure and unwind, executing five ordered phases:

1. Mark the handle closed, disconnect its command channel and wake queued waiters.
2. Wait until any outstanding connection lease returns its connection.
3. Explicitly close the SQLite connection on the worker thread.
4. Drop the owner guard, unlocking the OS companion writer lock before releasing the in-process
   `OwnerRegistry` claim.
5. Mark the handle exited and notify all close waiters.

Because the OS writer lock and in-process owner claim are released only after the SQLite
connection closes, a caller whose `close` resolves (or a subsequent process observing the unlocked
file) sees a clean hand-off without dangling owners.

## Published set

The published set is `tooling/migrations/migrations.lock.json` as it stands at the newest
`migrations-v*` marker: an ordered array of `{ "file", "sha256" }` entries naming every migration
file that has reached the registry. `release.yml` pushes that marker once `mindcore-sqlite` is
uploaded, which happens before the full cohort finishes, so the marker — not the later `v<version>`
tag — records what consumers have. Only for history before any marker existed does the newest stable
`v*` release stand in.

A prerelease tag is not publication: a prerelease never uploads, so the lock at a `v*` tag with a
`-` suffix can list appended files that no registry version contains. The working tree's lock is the
same file and may also list files that no release has published. A file is published when a release
uploads `mindcore-sqlite` with the entry in its lock; the `migrations-v*` marker records that upload,
and history before any marker uses the newest stable `v*` release as the published baseline.
Published files are immutable.

## What `open` accepts

`open` takes the store root's open lock (`<canonical database directory>/.mindcore-open.lock`)
before it opens the database and holds it until the serving connection exists. One read-write connection
then runs the whole initialization window: one catalog snapshot classifies the file, WAL is enabled
only for a file this build serves, and the migrator runs on that same connection. Cooperating
openers — direct and tenant, in one process or several — therefore serialize, and no opener can
classify a file another is halfway through initializing. The lock is advisory: a program that writes
the file without taking it is outside this promise. There is no other compatibility path.

| Applied state, relative to the embedded set | Result |
| --- | --- |
| Applied set exactly the embedded one: every embedded version applied, every checksum equal | Accepted; the database reopens with its records. |
| Prefix: an earlier release's set, later files pending | Accepted; the pending files are applied in order. |
| Superset: an applied version the embedded set does not contain, or an embedded set older than the latest applied version | Refused `SchemaRefusalKind::NewerSchema`; `version` is the first unknown or too-new version. |
| Divergent: an applied version is embedded but its SQL changed (checksum mismatch) | Refused `SchemaRefusalKind::DivergentSchema`; `version` is the mismatched version. |
| Subset with a gap: a recorded version is missing before a later applied version | Refused `SchemaRefusalKind::DivergentSchema`; `version` is the first missing version. |
| Nonempty file with user tables but no `_sqlx_migrations` table | Refused `SchemaRefusalKind::UnrecognizedSchema` before the table is created. |
| Nonempty file with user tables and an existing but empty `_sqlx_migrations` table | Refused `SchemaRefusalKind::UnrecognizedSchema` before WAL setup and the migrator: an empty table is not evidence of a new file, and `0001` would rerun over those tables. |
| Migration table records an unfinished migration (`success = false`) | Refused `SchemaRefusalKind::DirtySchema`; `version` is the dirty version. |
| A symbolic link at the store's leaf path | Refused as `InvalidInput` — an I/O error carried in `StoreError::Sqlx` — before the open claim or any SQLite work; the link is not followed, so its target and the link cannot be claimed as two databases. |

Before that ordering, a file that carries user tables and no usable applied history — no migration
table, or an existing but empty one — is refused as `UnrecognizedSchema`. Everything else classifies
in the order dirty, unknown/newer, checksum mismatch, gap. `MindStore::open` returns
`StoreError::Schema(SchemaRefusal { kind, applied, embedded, version })` for every refusal, and
`StoreError::Sqlx` for a connection or storage failure. `UnrecognizedSchema` carries an empty
`applied` set and `version: None`, because there is no usable applied history to read — the
migration table is absent or empty; every other kind carries the observed applied versions and the
first offending one. `SchemaRefusalKind::as_str` is the stable
name: `schema_newer`, `schema_divergent`, `schema_unrecognized`, `schema_dirty`. A host that
surfaces schema refusals in wire form uses `SchemaRefusal::into_spoke_reject` (the daemon, the SPOKE
write path and `mindcore-nshm` all do): code
`INVALID_STATUS`, message `"the database schema is not compatible with this build"`, and details
`{"kind": …, "applied": [...], "embedded": [...], "version": …}`.

A refusal rewrites neither the main database nor a `-wal` that still holds committed frames: the
connection is opened without a journal mode, WAL is applied only after classification accepts the
file, and the refusal connection closes with checkpoint-on-close turned off, so SQLite cannot fold a
pending WAL into the main file or remove it on the way out. Once every connection is quiescent the
main file and `-wal` bytes are unchanged; a `-shm` is rebuildable coordination state and may change.
The lock artifact stays beside the database after success, refusal and crash. A new, missing or empty
file is not a refusal: it gets the migration table, the whole embedded set applies, and it is served.

A migration that fails while opening leaves no handle, but what it leaves behind depends on the SQLx
path, and no single rule covers every failure:

- An ordinary file's SQL and its `_sqlx_migrations` row travel in one transaction, so a failure in
  either rolls back both: that file adds no schema change and no row, and earlier files that already
  committed stay applied. Reopening retries the remaining files, which is why a failure caused by the
  environment — a full disk, a lock, a collision the operator removes — can succeed once the cause is
  gone, and why the same persistent failure refuses again instead of serving a partially upgraded
  schema.
- The one `-- no-transaction` file, `0020_cognition_append_prior_shape.sql`, is not wrapped by the
  migrator: it declares `-- no-transaction` because it must run `PRAGMA foreign_keys = OFF` outside a
  transaction, and it brackets its own `BEGIN … COMMIT`. A failure inside that bracket rolls it back
  and records no row; a failure after its own commit but before its row is written leaves the schema
  applied with no row, and the next `open` reruns the file over tables that already exist and fails
  with an execution error rather than a clean earlier prefix. Keep such a store and treat it like a
  refused one: a known-good copy or a build repaired for that history.
- After a file and its row are committed, SQLx writes the measured `execution_time` in a separate
  update. If that update fails, the schema and the row are already committed (`success = true`,
  `execution_time = -1`): `open` surfaces the error, and the next `open` accepts and serves the
  store; only the timing column stays at `-1`.

A recorded unfinished migration is a different state: an applied `_sqlx_migrations` row with
`success = false` refuses as `DirtySchema` on every build that checks the same row, including the
one that wrote it, and retrying does not clear it. Keep the store and recover it from a known-good
copy or a diagnosed repair of that row; `open` never rewrites it.

At the [initial release](https://github.com/42ch-dev/mindcore/releases) the embedded
set was the single `0001_init.sql`, so that release's `open` ran
the migrator directly and created a database that already had that schema and recorded `{1}` in
`_sqlx_migrations`. That release accepted a database recorded as exactly `{1}` and answered any
other recorded row set with SQLx's own migration error; there was no `SchemaRefusal` then, and with
no later file there was nothing to append either. That single-file set is a historical baseline,
not this build's state: this build embeds the full sequence of `NNNN_*.sql` files in
`crates/mindcore-sqlite/migrations/` (tracked in `tooling/migrations/migrations.lock.json`) and
classifies the same states as the matching `SchemaRefusalKind`.

Appended migration `0027_memory_extensions.sql` adds `extensions_json TEXT NOT NULL DEFAULT '{}'`
with `CHECK (json_valid(extensions_json) AND json_type(extensions_json) = 'object')` to both
`memory_candidates` and `memory_records`. Existing rows written before that migration default to
`'{}'` without rewriting stored payloads, while malformed or non-object JSON values are rejected at
the SQLite constraint boundary.

Later releases only append, so a database recorded at the set of release *N* opens under release
*N* and under every later release — the appended files are pending there and the migrator applies
them in order. This is the only forward movement. It does not open under an earlier release (its row
set is a superset there), and it does not open under any release that rewrote or removed a file it
applied. `open` never repairs, downgrades or interprets a database: the only outcomes are "reopen",
"append the pending files", and "refused with one of the typed refusals above".

A schema refusal is never recovered in place, and recreating the database is never a recovery step.

| Refusal | What the store is | Recovery |
| --- | --- | --- |
| `NewerSchema` | an applied version this build does not embed | keep it; a build that embeds every applied version opens it |
| `DivergentSchema`, changed checksum | an applied version whose file differs from the recorded checksum | keep it; only a build whose embedded file for that version has exactly the recorded checksum opens it — the build that applied those bytes, not an arbitrary older or newer one |
| `DivergentSchema`, gap | a recorded version missing before a later applied version | keep it; a build whose embedded set still names the missing version refuses it — the build that recorded the later ones included, while it still names it. A build whose embedded set begins with the observed applied versions and whose checksums match accepts it (a repaired build, or a producer that no longer ships the missing file); so does a known-good copy |
| `UnrecognizedSchema` | user tables and no usable applied history — no migration table, or an empty one — so not a file this product wrote | keep it; only a build that knows that schema can open it |
| `DirtySchema` | a recorded unfinished migration | keep it; recover from a known-good copy or a diagnosed repair |

To keep a refused store — or to copy any store — preserve the database together with its `-wal` (and
`-shm`, when present) sidecars. A WAL database's committed state can live in `-wal`, so copying only
the main file can miss committed rows.

No build switch is a general recovery. A different build opens a refused store only when its embedded
set accepts the applied rows: the observed applied versions are a prefix of that build's embedded set —
same versions, same order — and for each of them its file's checksum equals the recorded checksum; the
remaining embedded files are pending forward work. That covers the `NewerSchema` case (a build
embedding the extra version), a changed checksum (a build whose file for that version has exactly the
recorded checksum), and a gap only when that build no longer expects the missing version. Whether the
producing build accepts depends on its embedded set: it refuses while that set still names the missing
version, and a downgrade is not a general recovery.

A busy, locked, unreadable or permission-denied database is retried after the cause is fixed; it is
not a migration mismatch.

## Rules for the migration set

1. A file in the published baseline's lock is immutable: its bytes may not change, because SQLx
   records a checksum of each applied file, and any edit makes every database that applied it
   unopenable. The baseline is the newest `migrations-v*` marker, or the newest stable `v*` release
   for history before any marker existed. Before the baseline includes the file, a change to the
   file and its hash is visible to review, not to the script.
2. A schema change appends a new file named `NNNN_<description>.sql`, where `NNNN` is greater than
   every locked prefix. It never edits, renames, splits or deletes a file a published set shipped in
   its lock, and never backfills a lower number.
3. Appending is the only way a database reaches a new schema: the appended file runs on an existing
   database and must be written to apply on top of the published schema, not to recreate it.
4. A lock entry is what a change adds; it makes the file's bytes part of that change's review. An
   ordinary change may add the entry by hand in the same change, otherwise `--write-lock` adds every
   migration present when the release branch is cut; a migration that lands later must already carry
   its lock entry, or the merge-time gate fails when completing the lock would change it. A file is
   published when a release uploads `mindcore-sqlite` with the entry in its lock — the
   `migrations-v*` marker records the upload, and the historical stable `v*` fallback covers history
   before any marker — and rule 1's immutability and the baseline comparison apply to that published
   baseline: before a file is part of it, a change to the file and its hash is visible to review,
   not to the script. A published file's lock entry is never rewritten afterwards.

## Enforcement

`node tooling/migrations/check.mjs` (run with no arguments, from any directory) reads the lock and
the migrations directory and fails when:

- a locked file is missing;
- a locked file's `sha256` differs from the lock;
- a `NNNN_*.sql` file is present but unlocked and its prefix does not come after every locked
  prefix;
- a `*.sql` file is present that is not a `NNNN_*.sql` name — SQLx would run shorter prefixes,
  but this contract requires exactly four digits, so the file is reported, not skipped.

The comparison runs against two locks: the working tree's and the lock shipped at the baseline
`migrations-v*` marker, falling back to the newest stable `v*` release only for history before that
marker existed. The baseline comparison is what closes the remaining hole — editing a published
migration and bumping its lock hash in the same change still fails, because the lock that shipped at
the published baseline records the shipped bytes.

An unlocked file with a greater prefix is an append and passes; once its lock entry lands, its bytes
are reviewed; the release that uploads `mindcore-sqlite` publishes the file, recorded by its
`migrations-v*` marker. The script prints the locked set, the present set and the
appended-but-unlocked files, reports every violation it found, and exits non-zero if there was any.

The release dispatch runs `node tooling/migrations/check.mjs --write-lock` when it cuts the release
branch: it performs every check above first, and rewrites the lock to every present migration only if
all of them pass. A migration merged after the branch is cut is not in that lock, so the merge-time
gate fails when the merge commit still lacks its lock entry — completing the lock would change it —
instead of tagging it. A failed check never rewrites the lock — the run exits non-zero and
`migrations.lock.json` keeps its previous contents.

Appending to the lock by hand is deliberate for ordinary changes: it makes a migration's lock entry a
reviewed change rather than a side effect of adding a file, so the release that publishes the file
rests on reviewed bytes. `--write-lock` is only the release-time fold of migrations already merged
and reviewed, and a second run on an unchanged tree is a no-op.

## Historical publication

The [initial release](https://github.com/42ch-dev/mindcore/releases) published the single
`0001_init.sql`; that release's `tooling/migrations/migrations.lock.json`, before the
`migrations-v*` markers existed, is the starting point of the historical matrix. That statement
is not the current working lock: `tooling/migrations/migrations.lock.json` now covers the appended
set, while the [repository tags](https://github.com/42ch-dev/mindcore/tags) record which files each
published or prerelease revision carried. A migration becomes published only when a release
uploads `mindcore-sqlite` with its lock entry and the corresponding `migrations-v*` marker.

- There is no data-movement path. Nothing reads a database produced by another product, by a
  fork's schema, or by a pre-release checkout of this repository and converts it. A database from a
  pre-release checkout is not an accepted applied set: if its `0001_init.sql` differs from the
  locked one, `open` refuses it with `DivergentSchema` (`version = 1`). Keep the refused file (or a
  copy) and open it with the build whose checksum it carries; the open never rewrites or removes it.
- There is no upgrade tool, no downgrade, no rewriting of the schema and no compatibility shim. Forward
  movement happens only by the migrator applying appended files, and only from a published set.
- A store that refuses to open is not converted, and the refusal leaves its bytes untouched.
  Recovery is to open it with a compatible build or to keep it as a backup; recreating it is never
  required and loses its records.
