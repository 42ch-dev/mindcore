# ADR: Pure-SQLite `update_record` and `delete_record` under `AccessMode::SharedSqlite`
Status: implemented — shipped across `mindcore-runtime`
Date: 2026-12-27
Related: `../../architecture/2026-12-26-shared-sqlite-pure-review.md`, `../../architecture/2026-12-25-concurrent-sqlite-route-a-lite.md`, `../../../specs/architecture/facade.md`
Builds-on: `../../architecture/2026-12-26-shared-sqlite-pure-review.md` (shared pure-SQLite settlement branch for publisher-less handles)

## Problem

The pure-SQLite settlement branch introduced for `review` and `dismiss_candidate` left
`Mind::update_record` and `Mind::delete_record` on the publisher-only path: both required
exclusive `AccessMode::ReadWrite` and answered `InvalidInput` (missing publisher) on a
publisher-less handle. A host that omits `journal_dir` could create records through a bound
writer but could not update or tombstone them from a concurrent `AccessMode::SharedSqlite`
secondary, and `ReadWrite` handles without a publisher could not mutate records at all.

## Decision

Apply the same publisher-presence branch as `ensure_review_writable` to `update_record` and
`delete_record`, through one shared helper (`ensure_settle_writable`) used by `review`,
`review_with_receipt`, `dismiss_candidate`, `update_record` and `delete_record`.

### 1. Access-mode guard split on `Mind::publisher`

- **No publisher attached (`self.publisher.is_none()`):** guard with `ensure_sqlite_writable()`
  (permitted in `AccessMode::ReadWrite` and `AccessMode::SharedSqlite`, refused with retryable
  `READ_ONLY_SECONDARY` in `AccessMode::ReadOnly`) and select `PublishMode::PureSqliteFresh`.
- **Publisher attached (`self.publisher.is_some()`):** keep `ensure_writable()` (exclusive
  `AccessMode::ReadWrite`-only; refuses retryable `READ_ONLY_SECONDARY` under `SharedSqlite` and
  `ReadOnly`) and select `PublishMode::RequirePublisher`.

`create_record`, `promote_record` and multi-step `ingest` stay on `ensure_writable()` and
`PublishMode::RequirePublisher`.

### 2. Single-transaction atomic SQLite settlement

In `PublishMode::PureSqliteFresh`, `publish_staged` settles a fresh `MemoryStage::JournalPending`
stage inside the same `BEGIN IMMEDIATE` transaction that staged the record mutation:

- Calls `adapter.settle_journal(transaction, space, &receipt_id)` directly on the staging
  transaction — marking the `memory_journal` intent `applied`, scrubbing `targets` and committing
  `memory_receipts` as `committed`.
- Reads the committed receipt back before commit, and opens no second settlement transaction and
  no `OUTCOME_UNCERTAIN` window.
- Replays of an already-committed key still resolve via `MemoryStage::Ready` under the adapter's
  receipt probe, answering the same committed receipt.
- Writes zero external projection files; `delete_record` keeps the adapter's tombstone semantics
  (content emptied, tombstone retained, vector deletion in the same transaction).

### 3. Preserved safety and authorization invariants

- **Live grant admission:** the adapter's `records_write` admission runs inside the
  `BEGIN IMMEDIATE` transaction on every call; a caller without a live `records_write` grant is
  concealed as `NOT_FOUND`, and a revoked grant refuses the next mutation on an already-open
  handle.
- **Revision and idempotency:** `expected_revision` remains the adapter's compare-and-set gate
  (`RevisionConflict` on a stale revision), and repeated idempotency keys replay the recorded
  receipt without re-applying the mutation.
- **Retained publisher-bound receipts:** `PublishMode::PureSqliteFresh` settles only *fresh*
  stages; retained unsettled receipts from a prior publisher-bound run keep answering
  `OUTCOME_UNCERTAIN` without a publisher.
- **Exclusive-only surface unchanged:** `create_record`, `promote_record`, multi-step `ingest`,
  bare-Git knowledge writes and every publisher-bound handle keep their strict fail-closed
  `READ_ONLY_SECONDARY` boundary under `SharedSqlite`.

## Alternatives considered

- **Require a publisher for record mutation permanently.** Rejected: hosts without `journal_dir`
  already run candidate review and capture purely in SQLite; forcing a no-op publisher just to
  mutate records defeats the publisher-less facade contract.
- **Relax `create_record` and `promote_record` in the same change.** Rejected as out of scope for
  this decision; they keep their existing publisher requirement until a separate change.
- **Add a separate opt-in builder flag for pure-SQLite record mutation.** Rejected: publisher
  presence already expresses whether external projection files are configured.

## Consequences

- One shared helper decides the access mode and publish mode for every staged-settlement mutation,
  so `review`, dismissal and record mutation cannot drift apart.
- Concurrent `ReadWrite` and publisher-less `SharedSqlite` handles can update and tombstone records
  without transferring the companion writer lock.
- **Known mixing hazard:** a record mutated purely in SQLite writes no `records/<id>.md` file under
  `journal_dir`. A later `update_record`, `promote_record` or `delete_record` on that record through
  a `journal_dir`-bound handle enforces compare-and-swap against the missing predecessor file and is
  refused. Hosts should either run a Mind consistently without `journal_dir` or project records
  through a publisher-bound writer.

## Verification

- `crates/mindcore-runtime/src/mind.rs` unit tests cover the mode matrix — no publisher ×
  `ReadWrite`/`SharedSqlite` success and `ReadOnly` `READ_ONLY_SECONDARY`; publisher-bound ×
  `SharedSqlite` `READ_ONLY_SECONDARY`; missing and revoked `records_write` grant refusal; stale
  `expected_revision` `RevisionConflict`; repeated idempotency key receipt replay; and applied,
  scrubbed journal intents with no pending intent left behind.
- See [`facade.md`](../../../specs/architecture/facade.md) for the updated facade contract.
