---
module: mindcore-sqlite
date: 2026-11-21
last_updated: 2026-12-27
problem_type: architecture_pattern
category: architecture-patterns
severity: high
plan_id: store-protocol-schema
applies_when:
  - A store crate ships migrations while its tests build the same schema from their own DDL
  - Two persistence shapes exist for one concept and only one of them is exercised end to end
tags:
  - sqlite
  - migration
  - test-fixture
  - bootstrap
  - schema
---

# One migration source: let the production open path be the only DDL

## Problem

When `MindStore::open` shipped one schema while tests installed a separate fixture DDL, the
mismatch stayed invisible until a host opened a fresh database and hit `no such table:
memory_spaces`.

## Root cause

Two schema sources for one concept. A test that installs its own DDL proves the repository works
against that DDL; it says nothing about what `MindStore::open` produces.

## Solution

1. **Collapse once only before release.** In pre-release history, the bootstrap set was rewritten
   into `0001_init.sql` so the protocol memory tables, `knowledge_entries`, `cognition_records`,
   and `memory_embedding_vectors` lived in one authoritative file, and the old parallel memory
   store module was deleted.
2. **Switch to append-only once published.** Current schema evolution is strictly append-only under
   `crates/mindcore-sqlite/migrations/` and tracked by `tooling/migrations/migrations.lock.json`
   (see `docs/storage-compatibility.md` and `.agents/specs/data/store-schema.md`). Published
   migration files are immutable.
3. **Make tests consume the migration.** Every test harness opens a store through `MindStore::open`
   and seeds rows; tests do not declare duplicate `CREATE TABLE` DDL for store-owned tables.
   `crates/mindcore-sqlite/tests/store_bootstrap.rs` exercises the full open, provision, capture,
   review, settlement, and recall path.
4. **Keep deliberate faults as faults.** Missing-table and poisoned-row injections stay; they inject
   a defect, not a schema.

## Why it works

The starting state equals the target state, so no test can pass against a fixture that supplies a
missing table. Refusals classify schema mismatches explicitly (`NewerSchema`, `DivergentSchema`,
`UnrecognizedSchema`, `DirtySchema`); busy, locked, or I/O-failing databases are retried, never
replaced.

## References

- `crates/mindcore-sqlite/migrations/0001_init.sql`
- `tooling/migrations/migrations.lock.json`
- `crates/mindcore-sqlite/tests/store_bootstrap.rs`
- `crates/mindcore-sqlite/src/store.rs`
- `.agents/specs/data/store-schema.md`
- `.agents/knowledge/architecture-patterns/borrowed-transaction-sqlite-repository.md`
