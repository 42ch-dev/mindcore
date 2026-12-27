# ADR: Concurrent SQLite writes via Route A-lite (`AccessMode::SharedSqlite`)
Status: implemented — shipped across `mindcore-sqlite`, `mindcore-spi`, `mindcore-runtime`, `mindcore-nshm` and `apps/mind-viewer`
Date: 2026-12-25
Related: `2026-12-25-multiprocess-single-writer-readers.md`, `2026-11-20-embedded-sqlite-storage.md`, `2026-11-27-bare-git-knowledge-store.md`, `2026-12-08-mind-access-as-an-nshm.md`, `../../../../docs/storage-compatibility.md`
Builds-on: `2026-12-25-multiprocess-single-writer-readers.md` (Route B companion writer lock and unified `OwnerRegistry`)
Amended-by: `2026-12-26-shared-sqlite-pure-review.md` (publisher-less pure-SQLite `review` / `dismiss_candidate` allowed in `SharedSqlite`)

## Problem

Under Route B (`2026-12-25-multiprocess-single-writer-readers.md`), a second process opening an
active store with `OpenMode::Auto` fell back to strictly read-only access. While safe for browsing,
it prevented concurrent agents or tools from committing single-transaction SQLite records (such as
`capture`, `ensure_subject`, `fence_subject`, `issue_grant` and `revoke_grant`) while another process
held the exclusive companion writer lock.

Two companion gaps also surfaced when preparing concurrent secondary access and richer recall:

- **Dropped Memory `extensions`.** `memory_candidates` and `memory_records` had no column for
  opaque caller/application `extensions` maps, causing values supplied at capture to be lost during
  review and readback.
- **Unbalanced `recallContext` packing.** Packing Memory records against the full `max_tokens`
  budget before streaming Knowledge allowed Memory alone to starve Knowledge entries even when both
  stores held relevant context.

## Decision

Adopt **Route A-lite (`AccessMode::SharedSqlite`)**, keeping the companion writer lock for
exclusive multi-surface mutations while allowing safe single-transaction SQLite writes across
processes, and ship the append-only `extensions_json` migration and 50/50 bidirectional
water-filling recall budget alongside it.

### 1. Companion writer lock retained; `OpenMode::Auto` falls back to `SharedSqlite`

- Exclusive `AccessMode::ReadWrite` writers continue to hold `<store-dir>/.<db-file-name>.writer.lock`
  (never `flock` on the `.sqlite3` file itself) under the unified `OwnerRegistry` and five-phase
  worker-owned `ExitGuard`.
- `OpenMode::Auto` tries `ReadWrite` first; when another in-process or cross-process owner holds
  exclusive writes (`AlreadyOpen` or `WriterLocked`), it falls back to `AccessMode::SharedSqlite`.
- `initialize_shared_sqlite` validates symlinks, hard links (`nlink() > 1`) and schema compatibility
  under `OpenLock::acquire_shared_if_exists` and `PRAGMA query_only = ON` (zero file creation,
  zero migrations and zero journal-mode changes), runs the `assert_wal_journal_mode` preflight
  (`I-000489`) to confirm WAL mode before enabling writes, then switches `PRAGMA query_only = OFF`
  so atomic SQLite writes serialize through SQLite WAL + `BEGIN IMMEDIATE` + `busy_timeout`.
- `try_promote_writer()` promotes either `ReadOnly` or `SharedSqlite` in place with
  `create_if_missing(false)` once the companion writer lock is released.

### 2. Locked fail-closed write boundary

In `SharedSqlite`, only single-transaction pure SQLite atomic writes are permitted via
`ensure_sqlite_writable()`:

- **Allowed in `ReadWrite` and `SharedSqlite`:** `capture`, `ensure_subject`, `fence_subject`,
  `issue_grant` and `revoke_grant` (exposed on `mindcore-nshm` as `capture`, `ensureSubject`,
  `issueGrant` and `revokeGrant`), plus publisher-less Option 2a `review`, `review_with_receipt`
  and `dismiss_candidate` when no `journal_dir` publisher is attached
  (`2026-12-26-shared-sqlite-pure-review.md`).
- **Kept `ReadWrite`-only (fail-closed with retryable `READ_ONLY_SECONDARY`):**
  - the publisher-bound 2-phase `journal_dir` projection `review` family;
  - unsettled `write_receipt` evidence walks and read-repair (persisted terminal receipts still
    answer directly with zero writes);
  - bare-Git and multi-step `ingest`, `absorb`, `knowledge_put`, `adopt`, `create_mind` and
    `save_profile`;
  - `freeze` / `unfreeze` and repository activation/sweep/split transitions.

Bare-Git knowledge stays paired with `ReadOnlyStore::open_read_only` in both `ReadOnly` and
`SharedSqlite` modes, performing zero Git writes, locks, recovery steps or sentinels.

### 3. Append-only migration `0027_memory_extensions.sql`

- Appends `extensions_json TEXT NOT NULL DEFAULT '{}'` with
  `CHECK (json_valid(extensions_json) AND json_type(extensions_json) = 'object')` to both
  `memory_candidates` and `memory_records` (tracked in `tooling/migrations/migrations.lock.json`).
- Existing rows default to `'{}'` without rewriting stored payloads; batch capture strips
  `extensions.mindcore.batch` before forwarding request-level extensions to staged candidates.
- The receipt table carries no `extensions_json` column, so receipt `extensions` continues to
  reconstruct empty.

### 4. `recallContext` 50/50 bidirectional water-filling budget

- `KnowledgeReadPlan` gains `knowledge_reserve: Option<usize>` (exposed as
  `RecallContextInput.knowledgeReserve?: number | null` in `mindcore-nshm`).
- When either Knowledge or Memory is absent, the present side receives the full `max_tokens`.
- When both are present, Knowledge targets `knowledge_reserve` (clamped to `max_tokens`) or
  `max_tokens / 2` when omitted. Memory packs first against the complement, unused Memory bytes
  flow forward to Knowledge, and after Knowledge streams, unused Knowledge bytes flow back to
  ranked Memory records in memory from precomputed serialized lengths with zero extra storage reads.

### 5. Native Shell and Mind Viewer alignment

- `mindcore-nshm` adds `AccessModeKind::SharedSqlite` (`"shared_sqlite"`) and
  `RecallContextInput.knowledgeReserve`, routing `ensureSubject`, `capture`, `issueGrant` and
  `revokeGrant` through `sqlite_writable_live` / `sqlite_writable_writer` while keeping all other
  mutating exports on exclusive `ReadWrite`.
- `apps/mind-viewer` recognizes `"shared_sqlite"` in its status strip and feedback copy
  (`SHARED_SQLITE_STATUS`, `SHARED_SQLITE_STILL_LOCKED`, `SHARED_SQLITE_WRITE_REFUSED`) while
  keeping Mind creation, definition saving, document import and analysis continuation disabled until
  `tryPromoteWriter()` grants `"read_write"`.

## Alternatives considered

- **Full Route A (cross-process multi-writer for bare-Git, `journal_dir` and multi-step `ingest`).**
  Deferred: coordinating non-SQLite filesystem mutations, 2-phase projections and bare-Git ref updates
  across processes introduces substantial lock and crash-recovery complexity without being required
  for concurrent SQLite captures and grant/subject updates.
- **Stay strictly on Route B (`Auto` → `ReadOnly`).** Rejected: blocks safe concurrent single-tx
  SQLite writes that SQLite WAL + `BEGIN IMMEDIATE` + `busy_timeout` already serialize correctly.

## Consequences

- Concurrent processes can capture candidates, ensure/fence subjects and manage grants safely
  alongside an exclusive writer without relaxing bare-Git or projection safety.
- Exclusive-only mutations remain fail-closed with retryable `READ_ONLY_SECONDARY` until promotion.
- Legacy databases migrate forward cleanly through `0027_memory_extensions.sql` with `'{}'` defaults
  and strict JSON-object checks.
- Mixed Memory + Knowledge context packs share budget fairly without starving either side or
  issuing extra storage reads.

## Verification

- `crates/mindcore-sqlite/tests/multiprocess_rw.rs` and `crates/mindcore-runtime/tests/multiprocess_rw.rs`
  — concurrent `ReadWrite` + `SharedSqlite` SQLite writes and fail-closed `READ_ONLY_SECONDARY`
  gating on exclusive operations.
- `crates/mindcore-sqlite/tests/store_migrations.rs` and `node tooling/migrations/check.mjs` —
  forward migration replay from the initial published schema through `0027_memory_extensions.sql`,
  default `'{}'` preservation and JSON-object `CHECK` enforcement.
- `crates/mindcore-spi/tests/workflows.rs` — 50/50 bidirectional water-filling and
  `knowledge_reserve` clamping.
- `crates/mindcore-nshm/tests/{declarations,multiprocess_rw,paged_reads}.rs` and
  `apps/mind-viewer/src/state/readonly.test.tsx` — `"shared_sqlite"` mode, `knowledgeReserve`,
  secondary status copy and exclusive write gating.
- See [`docs/storage-compatibility.md`](../../../../docs/storage-compatibility.md) for the full
  storage contract matrix.
