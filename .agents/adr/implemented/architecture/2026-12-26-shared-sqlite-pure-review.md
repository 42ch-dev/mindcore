# ADR: Pure-SQLite `review` and `dismiss_candidate` under `AccessMode::SharedSqlite`
Status: implemented — shipped across `mindcore-runtime`, `mindcore-nshm`, `mindcore-cli`, and `apps/mind-viewer`
Date: 2026-12-26
Related: `2026-12-25-concurrent-sqlite-route-a-lite.md`, `2026-12-25-multiprocess-single-writer-readers.md`, `../../../specs/architecture/facade.md`
Builds-on: `2026-12-25-concurrent-sqlite-route-a-lite.md` (Route A-lite `AccessMode::SharedSqlite` and `ensure_sqlite_writable()`)

## Problem

Under Route A-lite (`2026-12-25-concurrent-sqlite-route-a-lite.md`), secondary processes opening an
active store with `OpenMode::Auto` fall back to `AccessMode::SharedSqlite` and can execute
pure-SQLite atomic writes (`capture`, `ensure_subject`, `fence_subject`, `issue_grant` and
`revoke_grant`). However, `Mind::review`, `Mind::review_with_receipt` and `Mind::dismiss_candidate`
still required both exclusive `AccessMode::ReadWrite` and an attached journal publisher — even when
the host did not attach `journal_dir(root)` and needed no external file projection.

As a result, candidates captured concurrently under `SharedSqlite` remained trapped in `pending`
status — invisible to `recall` and `recall_context` — until the exclusive writer exited and the
secondary promoted to `ReadWrite`.

## Decision

Allow **pure-SQLite** `review`, `review_with_receipt` and `dismiss_candidate` when no journal
publisher is attached on the `Mind` handle, while keeping every publisher-bound, bare-Git and
multi-step operation strictly `ReadWrite`-only.

### 1. Access-mode guard split on `Mind::publisher`

`Mind::ensure_review_writable()` splits the three candidate-resolution methods on whether a
journal publisher is bound:

- **No publisher attached (`self.publisher.is_none()`):** guard with `ensure_sqlite_writable()`
  (permitted in `AccessMode::ReadWrite` and `AccessMode::SharedSqlite`, refused with retryable
  `READ_ONLY_SECONDARY` in `AccessMode::ReadOnly`) and select `PublishMode::PureSqliteFresh`.
- **Publisher attached (`self.publisher.is_some()`):** keep `ensure_writable()` (exclusive
  `AccessMode::ReadWrite`-only; refuses retryable `READ_ONLY_SECONDARY` under `SharedSqlite` and
  `ReadOnly`) and select `PublishMode::RequirePublisher`.

### 2. Single-transaction atomic SQLite settlement

In `PublishMode::PureSqliteFresh`, `publish_staged` settles a fresh `MemoryStage::JournalPending`
stage inside the **same** `BEGIN IMMEDIATE` transaction that staged the candidate consumption and
any promoted records:

- Calls `adapter.settle_journal(transaction, space, &receipt_id)` directly on the staging
  transaction — marking the `memory_journal` intent `applied`, scrubbing `targets` and committing
  `memory_receipts` as `committed`.
- Reads the committed receipt back before commit so `review_with_receipt` returns
  `replayed: false` with the durable receipt immediately.
- Replays of an already-committed key still resolve via `MemoryStage::Ready` (`replayed: true`).
- Writes zero external projection files, leaves zero `pending` intents in `memory_journal` and
  opens no `OUTCOME_UNCERTAIN` window between staging and settlement.

### 3. Preserved safety and authorization invariants

- **Pending visibility:** pending candidates remain invisible to `recall` and `recall_context`
  until promoted through `review` / `review_with_receipt`.
- **Live grant admission:** admission runs inside the `BEGIN IMMEDIATE` transaction unchanged —
  ungranted or revoked callers are refused `NOT_AUTHORIZED`; live callers lacking `review` (or
  `review` + `records_write` for `review`) are concealed as `NotFound` under `Coverage::Candidate`.
- **Retained publisher-bound receipts:** `PublishMode::PureSqliteFresh` applies only to *fresh*
  stages. Any retained unsettled receipt (for example, one left `deferred` or pending by an earlier
  publisher-bound run) continues to answer `OUTCOME_UNCERTAIN` when retried without a publisher.
- **Exclusive-only surface unchanged:** `create_record`, `update_record`, `promote_record`,
  `delete_record`, multi-step `ingest` and bare-Git knowledge writes stay on `ensure_writable()`
  and `PublishMode::RequirePublisher`.
- **Receipt lookups unchanged:** `memory_write_receipt` runs in a deferred read transaction gated
  by live grants with no `ensure_writable()` requirement.

## Alternatives considered

- **Relax `recall` to return unreviewed pending candidates.** Rejected: violates the core safety
  invariant that unreviewed captures never enter recall or context packs.
- **Require `ReadWrite` only for `SharedSqlite` while allowing pure-SQLite settlement only in
  `SharedSqlite`.** Rejected: makes `ReadWrite` strictly less capable than `SharedSqlite` when no
  publisher is attached.
- **Introduce a separate opt-in builder flag for pure-SQLite review.** Rejected: hosts that omit
  `journal_dir` already express that no file projection is configured; adding a second knob forces
  every caller to duplicate that choice.

## Consequences

- Concurrent `ReadWrite` and publisher-less `SharedSqlite` processes can both capture, promote or
  dismiss candidates, and immediately recall each other's promoted records without transferring the
  companion writer lock.
- Publisher-bound handles (`journal_dir`) keep their strict fail-closed `READ_ONLY_SECONDARY`
  boundary under `SharedSqlite`.
- Existing behavior where `Mind::dismiss_candidate` on a publisher-less handle previously failed
  with `InvalidInput` is intentionally replaced by atomic pure-SQLite settlement.
- **Known mixing hazard:** a record promoted via pure-SQLite `review` writes no `records/<id>.md`
  file under `journal_dir`. A later `update_record`, `promote_record` or `delete_record` on that
  same record through a `journal_dir`-bound handle enforces compare-and-swap against the missing
  predecessor file and will be refused. Hosts should either run a Mind consistently without
  `journal_dir` or project records through a publisher-bound writer.

## Verification

- `crates/mindcore-runtime/tests/multiprocess_rw.rs` (`cross_process_option2a_pure_sqlite_review_and_dismiss`) —
  proves bidirectional pure-SQLite `capture` + `review(promote)` / `review_with_receipt` /
  `dismiss_candidate` between Process A (`ReadWrite`, no `journal_dir`) and Process B
  (`SharedSqlite`, no `journal_dir`), pending invisibility before review in `recall` and
  `recall_context`, live grant concealment and post-revocation `NOT_AUTHORIZED`, Process C
  (`SharedSqlite` with `journal_dir`) refusing `READ_ONLY_SECONDARY`, and `OpenMode::ReadOnly`
  refusing `READ_ONLY_SECONDARY`.
- `crates/mindcore-runtime/tests/mind.rs` — verifies pure-SQLite atomic dismissal without a
  publisher (`a_dismissal_without_a_publisher_settles_atomically_in_sqlite`) and retained
  unsettled receipt refusal without a publisher
  (`a_retained_receipt_without_a_publisher_keeps_the_uncertain_outcome`).
- See [`facade.md`](../../../specs/architecture/facade.md) for the updated facade contract.
