# Projection engine — cursor, idempotent apply, catch-up, compiler stamp, adoption

Status: active — promoted from iteration 021 at its close
Plan: `knowledge-projection-core`
Compass: `delivery-compass.md` D1–D17

## Scope

This spec is the normative rule text for the core half of S5. It fixes the projection's disposable
rows, the per-document cursor and its fence, the apply classification, catch-up over a document's own
chain, the compiler stamp, head-inventory adoption, the read discipline and the rebuild path. The
container derivation, evidence and review tables and the inbound lineage index are fixed in
`derived-views-and-review.md`; this page names the shared tables it reads and writes and does not
restate that DDL.
Boundary rules come from
`.agents/adr/implemented/architecture/2026-11-27-derived-knowledge-indexes.md`. The file store is the
authority; every row this spec describes is a function of a document's history at a compiler version
and may be dropped and replayed.

## Current state

### 1. Derived state

### 1.1 The derived set

The derived set is named and disjoint from authoritative state:

| Table | Row meaning | Rebuild input |
|---|---|---|
| `documents` | one row per (collection, entry) at its projected version: path, version, commit, compiler, section count, span digest | the document's chain |
| `sections` | one row per section: id, kind, byte range, title, span digest, fingerprint | the compiled document |
| `document_index` | document-level lexical input: title, summary, token set with positions | compiled document |
| `section_index` | section-level lexical input: section text, token set with positions | compiled sections |
| `supersedes_index` | one row per `Supersedes` binding the retained lineage records carry: the source section it overturns and the successor section it names | retained lineage records; a same-document binding (target `None`) indexes its own document as the target |
| `vectors` | one row per section: embedding, `provider`, `model`, `model_version`, `dimensions` | compiled section plus an embedding provider; the row is written only when a provider exists |
| `projection_cursors` | one row per document: projected version, commit, compiler version, index readiness | advanced by apply only |
| `projection_meta` | the compiler version the projection was last rebuilt for | the release the process runs |

No cursor, claim, grant, receipt or projection row is ever queried across tenants; the tenant's
authority database is selected by admission before any of them (`knowledge-tenant-authority.md` §1).

Migration `0008` adds the revocation marker `knowledge_entries.revoked_at` and widens the live
predicate to `superseded_by IS NULL AND revoked_at IS NULL`, but it changes no projection read:
projection rows are keyed by `(collection, entry)` at a document version, not by an entry's live
Fact state, and the live predicate is read by the knowledge face and the narrow rule-Fact reader
(their pages), never by this engine. `0008`'s one projection-adjacent contribution is
`supersedes_index`, derived state in `DERIVED_SET` rebuilt from the retained lineage records like
every other derived row.

Frame section admission uses the same collection catch-up and lineage refresh before inventorying
projected sections. An applicable hard rule additionally requires cursor agreement and the
published document's matching version and commit before its bytes are read. Authenticated frame
sessions use these generated decisions for rule loading and non-hard retrieval.
Frame watermarks carry the collection's projection cursors. Release repeats admission and rule
loading, comparing the resulting cursors and rules; Git publication can still race these separate
reads, so this is optimistic revalidation rather than a cross-store transaction.

### 1.2 The cursor

A cursor names exactly one document and exactly one version:

- `projected_version` — the document version whose rows are in place;
- `projected_commit` — the commit that carries it;
- `compiler_version` — the compiler that produced the rows;
- `index_ready` — whether the index rows for that version were written in the same step.

There is no per-Mind, per-collection or per-tenant cursor. A write to one document never advances
another document's cursor.

### 2. Apply

### 2.1 The fence

An apply step writes the derived rows for one `(version, commit)` and advances the cursor with a
conditional update fenced on the predecessor's exact triple
`(projected_version, projected_commit, compiler_version)` (compass D12). All three fields are in the
compare set: version alone would let a same-version different-commit writer through, and a set
without `compiler_version` would let a rebuild and an apply overwrite each other at one version
without being noticed.

The CAS runs **first** inside the step's transaction, and its `rows_affected` decides the rest:

- `1` — the fence held; the step replaces the document's derived rows in the same transaction and
  commits. Rows are never written under a fence that did not hold, so a rollback never has to undo
  them.
- `0` — the fence was lost. The transaction writes nothing. A lost fence is a race outcome, not a
  `desync`: the caller re-reads the cursor and re-runs the classification in §2.2, which yields
  `current` (another writer finished the same work), `lag` with a matching compiler (walk again),
  a compiler mismatch (rebuild again, §3.2) or `desync` (refuse). The retry runs at most once; a
  second lost fence on one invocation means a persistent competing writer. The tenant's one owned
  connection serializes statements, not the read-then-apply window, so another lease or request in
  the same process can interleave — and another process can too — so the invocation answers
  `ProviderFailed` rather than spinning.

Two concurrent catch-ups of the same document therefore produce one applied step and one no-op, and
a rebuild racing an apply at the same version produces exactly one of the two, the loser re-running
classification on the winner's cursor.

**The refusal vocabulary has two layers, and they do not share a name.** `ProviderFailed` is the
`KnowledgeError` the walk answers after a second fence loss. On the wire it cannot be that: the
protocol's `SpokeRejectCode` has no such variant, and the house mapping for
`KnowledgeError::ProviderFailed` is `InternalError` — the same arm `gate.rs`'s `store_refusal` and
`storage_unavailable` use. The wire answer is therefore `InternalError` carrying the message prefix
`provider failed:` and `details.reason = "projection_fence_lost"`; a caller that needs to distinguish
this case reads the marker, not the code. Adding a distinct code is a protocol-vocabulary change and
belongs to whoever owns that crate, not to this stage.

### 2.2 Classification

| Cursor vs head | Classification | Action |
|---|---|---|
| cursor is absent, head exists | adoption | replay from the document's root (§4) |
| cursor version equals head version and commit equals head commit | current | no write, only when `index_ready` |
| cursor version equals head version and commit equals head commit, `index_ready` false | reindex | rewrite only the index rows (§3.4) |
| cursor commit is an ancestor of head, version behind | lag | catch up (§3) |
| cursor version equals head version, commit differs | `desync` | refuse the document |
| cursor commit is neither head nor an ancestor of head | `desync` | refuse the document |
| cursor exists, no head | `desync` | refuse the document |

A `desync` refusal names the document and the two commits. It never rewrites the cursor, never drops
rows, and never resets a head; repair is the explicit rebuild in §5.3.

The ancestry rows are decided against the commit column, not the version column. Classification reads
the document's whole chain once (`DocumentStore::changes`, oldest first) and compares the cursor's
commit with the entry at its version: `DocumentStore::log(from, to)` resolves both endpoints by
version on the head's chain and answers a same-version different-commit cursor as an ordinary range
(`crates/mindcore-runtime/src/knowledge/store/history.rs:103-115`), so it cannot see the desync the fourth
row names. That one chain read also yields the step list for §3, so classification and the walk share
it.

### 2.3 Idempotence

An apply keyed on a `(version, commit)` pair that is already projected writes nothing and reports
`already_applied`. The same version arriving with a different commit is `desync`, not a silent
overwrite: version identity is the document's, commit identity is the store's, and a disagreement
between them is the corruption this fence exists to catch.

### 3. Catch-up

### 3.1 Walk

A catch-up walks the document's own first-parent chain from the cursor to the head and compiles each
changed blob at the active compiler version, applying one transaction per step. The walk is bounded by
the lag: a document already at its head performs no write and no compile.

Store reads happen outside the transaction. The step body receives compiled content from its caller,
so no file-store call is issued while a database transaction is open — the tenant owns one
connection, and a store read inside a transaction that holds it would deadlock the tenant rather
than merely slow it.

The store handle is the tenant's warmed `GitDocumentStore` behind `TenantRepos::for_tenant`
(`crates/mindcore-runtime/src/spoke/entry/authority.rs:103`; compass D11): it already exposes the chain
read (`changes`), the blob read, the lineage read and the collection head listing (`heads`,
`crates/mindcore-runtime/src/knowledge/store/mod.rs:636`). The read-only export view is not used — it offers
`head` and `version` only (`mod.rs:984`, `mod.rs:1013`) — and an absent repository leaf is never
opened for a catch-up: the calling read has already found no head and stops before naming a repo.

### 3.2 Compiler stamp

A compiler mismatch is a **precondition** of the walk, not its first step (compass D13). Before the
chain walk begins, a document whose `cursor.compiler_version` differs from the active compiler version
is rebuilt at its cursor: the cursor version's blob is read and compiled outside any transaction, its
derived rows are replaced in one transaction, and the cursor's compiler version is advanced through
the §2.1 fence as `(same version, same commit, new compiler)`. The walk starts only once the cursor
reads the active compiler version. Two compiler versions are therefore never mixed in one document's
rows, and a step is never applied on top of a foreign version.

A rebuild does not advance the version, so it is not a step: the step's meaning is "one
`(version, commit)` applied, cursor advanced", and a rebuild that shared that name would make
"catch-up of lag one" mean two different things. The active compiler version is a process constant
(`crates/mindcore-runtime/src/knowledge/compiler.rs:26`), so one invocation never sees it change under it.

An interrupted rebuild is an interrupted projection transaction: it rolls back, the cursor still
names the old compiler version, and the next access detects the mismatch and rebuilds again. It adds
no crash window to §6 — the second row already covers it.

`projection_meta` records the version the projection was rebuilt for. The stamp is a rebuild marker,
not an epoch: it fences no write, and it never appears in a receipt.

### 3.3 Bounds

Catch-up runs per document. A collection-wide search catches every lagging document up before ranking
(§5.2); no batch record is required to project, and a partially published batch leaves each document
independently repairable.

### 3.4 Reindex

A cursor at the head's version and commit with `index_ready` false is not current and is not lagging:
its content rows are correct, only the index rows for that version are missing. Reindex rewrites the
document's `document_index` and `section_index` and advances `index_ready` under the same fence as an
apply. It never writes `documents`, `sections` or `vectors` — their bytes are correct and rewriting
them is the failure this row exists to prevent.

It does compile the head's bytes once to recover the index inputs, because the metadata card is not
persisted as a row. That compile is an accepted cost of the repair, not a licence to re-derive content
rows: a reindex that writes a content row is a defect, and the test for this row observes the tables
written rather than comparing final values, which cannot tell a rewrite of identical bytes from no
write at all.

`index_ready` is a classification input, not a refusal: a document that reports it is repaired by the
next access, exactly like a lagging one. A step writes false whenever its input carries an index row
set that does not cover every section it writes — a missing document index, a section without its
`section_index` row, or an index row naming a section the step did not write. Completeness is decided
per step, not by which caller performed it.

### 4. Head-inventory adoption

### 4.1 Discovery

A collection search and a catch-up invocation each enumerate that collection's head refs. A head with
no cursor row is adopted: its chain is replayed from its root, which also covers a first version
published before any projection row existed.

The enumeration cost is one ref read per document per invocation
(`crates/mindcore-runtime/src/knowledge/store/history.rs:423`), proportional to the document count and
independent of document bytes. It is counted per invocation and exposed, so the measurement required
by the roadmap's reported metric is possible without instrumentation work later.

### 4.2 The discovery window

A document published after an enumeration may be missed by that search. It is found by the next
enumeration, or by any read that names it. No document is silently lost: the cursor removes the replay
of unchanged documents, not the enumeration.

### 5. Read discipline and rebuild

### 5.1 A read that names a document

A read that names a document ensures that document is projected to its head before answering. A
finding read additionally ensures every target document its bindings name
(`derived-views-and-review.md` §5.2).

The by-id read that triggers the discipline is `MindKnowledgePort::read`
(`crates/mindcore-runtime/src/spoke/served_knowledge.rs:195`): after the claim routes to the file store and
the head is read, it calls the catch-up seam with the head it already holds, so the catch-up names a
repository only when a head exists. The answer itself still comes from the head's bytes; the
catch-up is there so the projection agrees with what was served. `MindKnowledgePort` therefore holds
the tenant repository cache beside its authorities (compass D11) — today it holds only the latter
(`served_knowledge.rs:113-116`) and reads heads through the read-only export view.

### 5.1a What a served read does with a failed projection

Neither served path may answer as if the projection were ensured when it is not. Lag is applied inside
the same call, so it is not an outcome either path can miss. Everything else surfaces:

| Outcome | By-id read | Collection read |
|---|---|---|
| repository open or tenant refusal | propagate | propagate |
| `catch_up` refusal (store refusal, fence lost twice, listing failure) | propagate | propagate |
| `CatchUpOutcome::Desync` | propagate, `details.reason = "projection_desync"`, message naming the document and both commits | refuse the read with the same marker |
| current, applied, rebuilt, reindexed | success | success |

The collection read refuses rather than excluding the document because this stage has no ranking
surface to exclude it from; an S7 ranking face may exclude instead, but it may not succeed.

### 5.2 A search

A collection search refreshes the collection's head inventory, adopts any head with no cursor, and
ensures every lagging document before ranking. No response may carry a section of an older version
under the current version's identity.

### 5.3 Rebuild

A rebuild drops the derived set by name and replays each head from its root. The names live in one
constant, `DERIVED_SET` in `crates/mindcore-sqlite/src/projection.rs`: this plan writes the seven
core names (`documents`, `sections`, `document_index`, `section_index`, `vectors`,
`projection_cursors`, `projection_meta`) and later migrations append six (`finding_evidence`,
`anchor_cited_shapes`, `lineage_inbound`, `supersedes_index`, `container_cache_keys`,
`projection_refresh_pending`) — `0006` for the derived views and review state, `0007` for the
refresh obligations and `0008` for the `Supersedes` index — thirteen names in all. The drop
enumerates `sqlite_master` and takes the intersection with the constant, so the list may name a
table the database does not hold yet and the rebuild is safe on a tenant that has `0005` without a
later file (compass D17).

Authoritative tables (`finding_review_decisions`, `write_intents`, receipts, claims) are excluded by
construction and never appear in the constant.

Because the drop is by name, a rebuild script cannot reach a decision table even by mistake; because
replay is from heads, the result is a function of the history at the compiler version and the
authoritative anchor inputs it reads.

### 5.4 No cross-engine transaction, no double write

A step never performs store I/O inside a database transaction, and never writes the store and the
database as one unit. A crash between a head move and its projection is lag; a crash inside the
projection transaction is a rollback to the same lag.

### 6. Crash windows

| Window | Durable state left | Repair |
|---|---|---|
| head moved, projection not run | head new, cursor old | next access catches up |
| crash inside the projection transaction | rollback, cursor unchanged | same as above |
| first head published, no cursor row | head without cursor | next enumeration adopts it |
| external ref surgery | cursor commit unrelated to head | `desync` refusal, explicit rebuild |

Tests construct each durable state rather than injecting a fault, following the existing convention
(`crates/mindcore-runtime/tests/receipt.rs`). A repair is required only for the desync window, and it is
explicit.

## Invariants

1. Every derived row is a function of a document's chain at a compiler version and may be dropped.
2. A cursor names one document and one version; no shared sequence exists.
3. A step applies once per `(version, commit)`; a disagreement is `desync`.
4. A document's rows carry exactly one compiler version.
5. A head with no cursor is adopted; a document is never lost by a missed enumeration.
6. A search never ranks a partially applied document as current.
7. No store read happens inside a database transaction.
8. A rebuild drops the derived set by name and leaves every review decision intact.
9. `index_ready` false means reindex, never `current` and never a refusal.
10. The lease-acquiring variant of a statement is never called from inside a transaction on the same
    one owned connection; `read_document_in` exists for that caller.

## Where it lives

- Migrations: `crates/mindcore-sqlite/migrations/0005_projection.sql`, applied by the embedded
  migrator (`crates/mindcore-sqlite/src/store.rs:11`) to every tenant authority database.
- Statements, the cursor CAS and the `DERIVED_SET` constant: `crates/mindcore-sqlite/src/projection.rs`
  (a new module beside `entry.rs`; `lib.rs:3-11` declares none of this name today, and `entry.rs`
  keeps the write-entry rows).
- The `Supersedes` index writer: `crates/mindcore-sqlite/src/derived_views.rs`
  (`replace_supersedes` replaces `supersedes_index` with the rest of the derived set). The
  source-first **read** path is not landed yet — it is new work named by the read-path
  supersession record (`RPS:78`). Migration:
  `crates/mindcore-sqlite/migrations/0008_revocation_and_supersedes.sql`.
- Catch-up planning and the apply step: `crates/mindcore-runtime/src/knowledge/projection/` (a new module;
  `mod.rs:121-129` declares none today). It is outside the six-module purity list (`mod.rs:11-24`) and
  still names neither the clock nor a connection.
- Read discipline seam: `crates/mindcore-runtime/src/spoke/entry/catchup.rs` (new; `entry/mod.rs:4-13`
  declares none). Its store reads go through `TenantRepos` (`entry/authority.rs:103`), the handle
  only this layer holds because only it depends on both stores.
- Wiring: `crates/mindcore-runtime/src/spoke/served_knowledge.rs` (`MindKnowledgePort::read`, `:195`) and the
  surface that constructs the port (`crates/mindcore-runtime/src/serving.rs`, compiled with the
  `serving` feature).

No new crate. The `knowledge` module stays free of the clock and the connection: the step receives compiled
content and returns rows, and the caller owns the transaction. The catch-up seam returns what it
advanced — `CatchUpOutcome::Applied { advanced: Vec<(DocumentRef, u64)> }` — and calls nothing in
the derived-views plan; that plan's refresh hangs off the outcome at the call site
(`derived-views-and-review.md` §5.2, compass D16).

## Change obligations

- Adding a derived table means appending its name to `DERIVED_SET` in the same change.
- Changing the cursor's fence fields changes every concurrent apply's meaning: the change must state
  the desync behaviour for rows written under the old fence.
- Changing the apply key changes idempotence for every already-projected document; a key change is a
  migration with a stated re-projection rule.
- Changing compiler behaviour requires a `compiler::VERSION` bump and a stated rebuild window; a
  behaviour change under an unchanged version leaves two incompatible rows carrying one stamp.
- A new read path that names a document must project it first; bypassing the discipline makes a
  partially applied document observable.
- Any call that issues a store read must stay outside the projection transaction.
- The catch-up outcome must keep listing every document whose version it advanced: the derived
  lineage refresh is driven by that list, and a step that advances a cursor without reporting it
  leaves a source finding stale.
- An ancestry check must compare commits, not versions: a check that resolves the cursor by version
  on the head's chain accepts a same-version different-commit cursor as an ancestor.
