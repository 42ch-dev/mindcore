# ADR: Multi-process single-writer and unlimited readers via a companion writer lock
Status: implemented — Route B is shipped across `mindcore-sqlite`, `mindcore-runtime`, `mindcore-nshm` and `apps/mind-viewer` with zero new SQLite schema migrations
Date: 2026-12-25
Related: `2026-11-20-embedded-sqlite-storage.md`, `2026-12-08-mind-access-as-an-nshm.md`, `2026-11-27-bare-git-knowledge-store.md`, `../../../../docs/storage-compatibility.md`, `../../../knowledge/architecture-patterns/a-process-lock-shares-the-databases-lock-space.md`
Supersedes: the temporary full-exclusive cross-process framing (`I-000405`, which treated any second process against one database file as unsupported)
Amended-by: `2026-12-25-concurrent-sqlite-route-a-lite.md` (`OpenMode::Auto` falls back to `AccessMode::SharedSqlite` for single-transaction SQLite writes), `2026-12-26-shared-sqlite-pure-review.md` (publisher-less pure-SQLite `review` / `dismiss_candidate` in `SharedSqlite`)

## Problem

Two desktop processes or sidecars routinely touch the same local Mindcore store at the same time —
for example, a background daemon writing while `apps/mind-viewer` or an inspection tool opens the
store to browse. Previously, `MindStore::open` guarded only in-process ownership and used
`.mindcore-open.lock` strictly during initialization. The temporary full-exclusive framing
(`I-000405`) avoided cross-process corruption by declaring a second process unsupported, which
blocked read-only browsing whenever a writer was active.

Two related correctness gaps also stood in the way of safe multi-process access:

- **`I-000406` (split in-process ownership).** `MindStore` and `TenantDb` maintained separate
  ownership checks, so one process could open the same canonical database twice through different
  entry points or fail to share a single connection.
- **`I-000407` (teardown ordering).** Releasing the in-process owner claim or OS lock before the
  SQLite connection finished closing on its worker thread risked exposing a window where the next
  opener raced a still-closing handle.

Separately, macOS couples `flock` on a database file with SQLite's own lock space, causing reads
and WAL opens to deadlock with `database is locked`
([`a-process-lock-shares-the-databases-lock-space.md`](../../../knowledge/architecture-patterns/a-process-lock-shares-the-databases-lock-space.md)).

## Decision

Adopt **Route B: one writer and unlimited readers per canonical database file across processes**,
without changing the SQLite schema or adding any migration.

### 1. Per-database companion OS writer lock

- Writers acquire a non-blocking exclusive advisory lock on
  `<store-dir>/.<db-file-name>.writer.lock`, never on the `.sqlite3` file itself.
- Keying the lock file by the resolved canonical database leaf allows independent databases to
  coexist in the same directory.
- The lock file is opened with `O_NOFOLLOW | O_NONBLOCK` and owner-only permissions (`0o600` on
  Unix). Symlinks, FIFOs, directories, other non-regular files and hard links (`nlink() > 1`) are
  refused without following, unlinking or truncating them.
- Databases with `nlink() > 1` are refused with `StoreError::HardLinkRefused` on both read-write
  and read-only opens, because hard links bypass name-derived locks and split SQLite's name-keyed
  WAL.
- The lock is explicitly unlocked when the owning worker drops its owner guard, and the kernel
  releases it automatically on `SIGKILL`.
- `.mindcore-open.lock` continues to serialize only the short initialization, classification and
  migration window across cooperating openers.

### 2. Unified in-process ownership and worker-owned teardown (`I-000406`, `I-000407`)

- A single static `OwnerRegistry` in `crates/mindcore-sqlite/src/open_lock.rs` governs both
  `MindStore` and `TenantDb`, distinguishing exclusive `AccessMode::ReadWrite` writers from shared
  `AccessMode::ReadOnly` readers.
- `MindStore::from_tenant` reuses the already-opened `TenantDb` connection handle instead of
  claiming or opening the file a second time.
- Every connection worker's `ExitGuard` owns teardown across close, last-handle drop, send/wake
  failure and unwind in five ordered phases:
  1. Mark closed, disconnect the command channel and wake queued waiters.
  2. Wait until any outstanding connection lease returns its connection.
  3. Explicitly close the SQLite connection on the worker thread.
  4. Drop the owner guard (unlocking the OS companion writer lock before releasing the in-process
     `OwnerRegistry` claim).
  5. Mark exited and notify all close waiters.

### 3. Open modes, read-only pairing and in-place promotion

- `OpenMode::{ReadWrite, ReadOnly, Auto}` yields an effective `AccessMode::{ReadWrite, ReadOnly}`.
  - `ReadWrite` (default) requires the companion writer lock and returns `WriterLocked` if held.
  - `ReadOnly` never acquires the writer lock and opens with `create_if_missing(false)` and
    `PRAGMA query_only = ON`, cooperating with live WAL `-shm` readers while running zero
    migrations, zero `WAL` mode changes and zero `ensure_migrations_table` writes. Missing or
    empty databases refuse `NotInitialized`; lagging schemas refuse `MigrationRequired`.
  - `Auto` attempts `ReadWrite` first and falls back to `ReadOnly` when another process holds the
    companion writer lock.
- Read-only tenant authorities pair SQLite read-only access with
  `ReadOnlyStore::open_read_only` for bare-Git knowledge, performing zero Git writes, locks,
  recovery or sentinel writes.
- `try_promote_writer()` attempts in-place promotion using `create_if_missing(false)`. On success,
  it switches to `AccessMode::ReadWrite` and drops any cached read-only knowledge view; if the
  lock is still held, it returns `WriterLocked` and leaves the read-only handle intact.

### 4. Runtime, Native Shell and Mind Viewer surfaces

- `mindcore-runtime` wires `OpenMode`, `AccessMode`, `ReadOnlyStore` pairing,
  `try_promote_writer()` and the retryable `READ_ONLY_SECONDARY` refusal.
- `mindcore-nshm` adds `OpenModeKind` (`"read_write" | "read_only" | "auto"`) and `AccessModeKind`
  (`"read_write" | "read_only"`) `PropEnum` types, `OpenClientOptions.mode?: OpenModeKind | null`
  (default `"read_write"`), zero-write containment checks for `"read_only"` and `"auto"`,
  `MindcoreClient.accessMode(): AccessModeKind`, `tryPromoteWriter(): Promise<AccessModeKind>`, and
  normalized wire details: `READ_ONLY_SECONDARY` and `STORE_WRITER_LOCKED`
  (`retry_class: "retryable"`), plus terminal `STORE_NOT_INITIALIZED`,
  `STORE_MIGRATION_REQUIRED`, `STORE_HARD_LINK_REFUSED` and `STORE_ALREADY_OPEN`.
- `apps/mind-viewer` opens with `mode: "auto"` by default, shows a quiet neutral read-only status
  strip with a `重试获取写入权限` action while secondary, preserves full read-only browsing, and
  disables mutating controls honestly until promotion succeeds.

## Alternatives considered

- **Keep full-exclusive access (`I-000405`).** Rejected: forces a second process (such as a viewer
  opened beside a running daemon) to fail outright instead of serving safe live reads.
- **Take `flock` directly on the `.sqlite3` file.** Rejected: on macOS, `flock` shares SQLite's
  lock space and deadlocks reads and opens
  ([`a-process-lock-shares-the-databases-lock-space.md`](../../../knowledge/architecture-patterns/a-process-lock-shares-the-databases-lock-space.md)).
- **Route A — true multi-writer across processes.** Deferred: requires cross-process write
  coordination across both SQLite WAL transactions (idempotency receipts, `BUSY` retry policy,
  schema-migration races) and bare-Git knowledge commits/refs. Route B solves the immediate viewer
  and inspection use cases with zero schema changes and leaves the `OpenMode` / `AccessMode` /
  `OwnerRegistry` contract cleanly extendable if Route A is ever warranted.

## Consequences

- **Safe concurrent browsing with zero schema churn.** One writer and any number of readers can
  share a store simultaneously over live WAL state without adding a SQLite migration or changing
  stored wire formats.
- **Clean hand-off and crash recovery.** Worker-owned teardown ensures the OS writer lock and
  in-process claim never outlive or drop ahead of the SQLite connection; `SIGKILL` releases the
  kernel lock immediately.
- **Honest secondary UX.** Secondary processes never pretend writes will succeed; mutating calls
  fail fast with retryable `READ_ONLY_SECONDARY` and UI controls offer explicit retry-promotion.
- **Explicit remaining boundary.** Concurrent writes from two processes remain unsupported; a
  future Route A design can evolve behind the existing `OpenMode` / `AccessMode` surface without
  breaking readers or read-only containment.
- **Supersedes `I-000405` framing.** Documentation and specs now describe Route B single-writer +
  unlimited readers instead of treating any second process as unsupported.

## Verification

- `crates/mindcore-sqlite/src/ownership_teardown_tests.rs` — verifies unified `OwnerRegistry`
  ownership across `MindStore` and `TenantDb` (`I-000406`) and worker-owned five-phase teardown
  ordering (`I-000407`).
- `crates/mindcore-sqlite/tests/multiprocess_rw.rs` — exercises companion `.<db-file-name>.writer.lock`
  mutual exclusion, `PRAGMA query_only = ON` with live WAL `-shm`, `SIGKILL` lock release,
  `NotInitialized` / `MigrationRequired` / `HardLinkRefused` / non-regular lock refusals, and
  `try_promote_writer()` with `create_if_missing(false)`.
- `crates/mindcore-nshm/tests/multiprocess_rw.rs` — exercises `OpenClientOptions.mode`,
  `accessMode()`, `tryPromoteWriter()`, zero-write containment, half-promoted `writer_ready`
  gating, and `STORE_*` / `READ_ONLY_SECONDARY` refusal normalization (`fixtures/native-shell-consumer/mindcore.test.tsx`
  verifies `PropEnum` rejection of unsupported mode strings).
- `apps/mind-viewer/src/state/readonly.test.tsx` — exercises `mode: "auto"` startup, quiet
  read-only status strip, full read-only browsing, write gating and in-place promotion.
- See [`docs/storage-compatibility.md`](../../../../docs/storage-compatibility.md) for the full
  storage contract matrix.
