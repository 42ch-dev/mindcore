---
module: mindcore-sqlite
date: 2026-12-27
problem_type: architecture_pattern
category: architecture-patterns
severity: high
applies_when:
  - Promoting a read-only or `SharedSqlite` authority handle to exclusive `ReadWrite` in place
  - Mixing pure-SQLite writes and publisher-bound 2-phase projection under `SharedSqlite`
  - Ranking a large Knowledge collection under a strict byte budget while preserving digest equality
  - Recording or checking Native Shell API compatibility across Cargo features
tags:
  - shared-sqlite
  - wal
  - writer-promotion
  - bounded-ranking
  - tokenize
  - nsh-api
related_components:
  - mindcore-sqlite
  - mindcore-runtime
  - mindcore-base
  - mindcore-nshm
---

# Concurrent authority promotion, bounded query ranking, and feature-complete API recording

## 1. Half-promoted authority gating without read-only cache poisoning (`I-000495`, `I-000503`)

When promoting an authority from read-only or `SharedSqlite` to `ReadWrite`, a partial transition
can open writable database handles before the full write path is ready. Do not flip the authority
into read-write mode or cache a poisoned view inside `read_only.views`. Gate writer availability
through an explicit `Arc<AtomicBool>` (`TenantRepos::with_writer_ready` in
`crates/mindcore-runtime/src/spoke/entry/authority.rs`) so a half-promoted `FrameComposition`
falls back cleanly to read-only reads without poisoning cached read-only views.

## 2. Option 2a pure-SQLite vs publisher-bound writes under `SharedSqlite` (`I-000489`, `I-000496`)

Under `AccessMode::SharedSqlite`:

- **Verify WAL before clearing `query_only`.** Call `assert_wal_journal_mode`
  (`crates/mindcore-sqlite/src/store.rs`) while `PRAGMA query_only = ON` still protects the file.
  Never enable writes on a rollback-journal database from a secondary handle.
- **Keep write families separate.** Publisher-less pure-SQLite atomic writes (Option 2a `review`
  and `dismiss_candidate` with no bound journal publisher) run in a single `BEGIN IMMEDIATE`
  transaction and are safe under `SharedSqlite`. Publisher-bound 2-phase projection and bare-Git
  writes stay exclusive `ReadWrite`-only and return `READ_ONLY_SECONDARY`.
- **Drain borrowers before journal-less reopen.** When a UI or host switches to a journal-less
  client to run pure-SQLite review, drain active journaled borrowers first so the open does not
  collide with `STORE_ALREADY_OPEN`.
- **Re-read live `accessMode()` on `READ_ONLY_SECONDARY`.** On a secondary-mode write refusal,
  re-read `client.accessMode()` inside the error handler rather than hard-coding `"read_only"`. A
  `"shared_sqlite"` handle must keep reporting `"shared_sqlite"` after a writer-only refusal.

## 3. Bounded streaming query ranking with digest invariance

When packing query-ranked Knowledge entries under a byte budget:

- Tokenize with the single shared helper `mindcore_base::tokenize` (CJK and ASCII, capped at
  `MAX_QUERY_TERMS = 128`) so runtime, SQLite, and SPI callers compute identical term sets.
- Retain only the top budget-covering window in `BoundedRankedSet`
  (`crates/mindcore-sqlite/src/knowledge.rs`), ordered by `(score DESC, entry_id ASC)` for packing.
- Always fold the snapshot pin digest in strict `entry_id ASC` order independent of the query.
  Ranking changes selection order, never snapshot identity.

## 4. Feature-complete `nsh-api/` recording

When a Native Shell module gates exports or behavior behind Cargo features, run `nsh compat record`
and `nsh compat check` across all Cargo features rather than default features alone. Missing a
feature during recording creates silent declaration drift on optional builds.

## References

- `.agents/specs/architecture/storage-ir-boundary.md`
- `.agents/specs/architecture/facade.md`
- `.agents/specs/applications/mind-viewer.md`
- `.agents/specs/applications/mindcore-cli.md`
- `.agents/specs/architecture/native-shell-module.md`
