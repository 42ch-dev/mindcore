# Projection engine — cursor, idempotent apply, catch-up, compiler stamp, adoption

## Scope

This spec is the normative rule text for the core half of S5. It fixes the projection's disposable
rows, the per-document cursor and its fence, the apply classification, catch-up over a document's own
chain, the compiler stamp, head-inventory adoption, the read discipline and the rebuild path. The
container derivation, evidence and review tables and the inbound lineage index are fixed in
`knowledge-derived-views.md`; this page names the shared tables it reads and writes and does not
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
every other derived row. Its read path is landed in `crates/mindcore-runtime/src/frame.rs`.
Query-time ranking uses `mindcore_base::tokenize` (CJK and ASCII, capped at `MAX_QUERY_TERMS = 128`).

Frame section admission and collection/search reads perform a zero-write freshness check against
the collection's projection before inventorying projected sections. A stale projection refuses the
read with a typed refusal instead of writing; publication and explicit recovery (rebuild) own
catch-up and derived-evidence refresh. An applicable hard rule additionally requires cursor
agreement and the published document's matching version and commit before its bytes are read.
Authenticated frame sessions use these generated decisions for rule loading and non-hard retrieval.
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
`(projected_version, projected_commit, compiler_version)`. All three fields are in the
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
(`crates/mindcore-runtime/src/knowledge/store/history.rs`), so it cannot see the desync the fourth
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
(`crates/mindcore-runtime/src/spoke/entry/authority.rs`): it already exposes the chain
read (`changes`), the blob read, the lineage read and the collection head listing (`heads`,
`crates/mindcore-runtime/src/knowledge/store/mod.rs`). The read-only view is used by a
non-writable read's freshness check (`document_head`, `changes`), not by catch-up, whose walk
writes and therefore needs the full store. An absent repository leaf is never opened for a
catch-up: the calling read has already found no head and stops before naming a repo.

### 3.2 Compiler stamp

A compiler mismatch is a **precondition** of the walk, not its first step. Before the
chain walk begins, a document whose `cursor.compiler_version` differs from the active compiler version
is rebuilt at its cursor: the cursor version's blob is read and compiled outside any transaction, its
derived rows are replaced in one transaction, and the cursor's compiler version is advanced through
the §2.1 fence as `(same version, same commit, new compiler)`. The walk starts only once the cursor
reads the active compiler version. Two compiler versions are therefore never mixed in one document's
rows, and a step is never applied on top of a foreign version.

A rebuild does not advance the version, so it is not a step: the step's meaning is "one
`(version, commit)` applied, cursor advanced", and a rebuild that shared that name would make
"catch-up of lag one" mean two different things. The active compiler version is a process constant
(`crates/mindcore-runtime/src/knowledge/compiler.rs`), so one invocation never sees it change under it.

An interrupted rebuild is an interrupted projection transaction: it rolls back, the cursor still
names the old compiler version, and the next collection read refuses the mismatch as
`projection_lag` while a writable by-id read, publication catch-up or explicit recovery rebuilds it.
It adds no crash window to §6 — the second row already covers it.

`projection_meta` records the version the projection was rebuilt for. The stamp is a rebuild marker,
not an epoch: it fences no write, and it never appears in a receipt.

### 3.3 Bounds

Catch-up runs per document. Publication and explicit recovery catch a collection up before any read
ranks it (§5.2); no batch record is required to project, and a partially published batch leaves each
document independently repairable.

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

`index_ready` is a classification input, never `current`: a read refuses such a document as
`projection_lag`, and the next publication catch-up or explicit recovery reindexes it exactly like a
lagging one. A step writes false whenever its input carries an index row
set that does not cover every section it writes — a missing document index, a section without its
`section_index` row, or an index row naming a section the step did not write. Completeness is decided
per step, not by which caller performed it.

### 4. Head-inventory adoption

### 4.1 Discovery

A collection read under a writable access mode and a catch-up invocation each enumerate that
collection's head refs. A head with no cursor row is adoption: catch-up replays its chain from its
root, which also covers a first version published before any projection row existed, and the read
refuses it as `projection_lag` rather than adopting it. A read-only access mode does not enumerate
heads; it verifies the cursor rows the projection already holds (§5.2).

The enumeration cost is one ref read per document per invocation
(`crates/mindcore-runtime/src/knowledge/store/history.rs`), proportional to the document count and
independent of document bytes. It is counted per invocation and exposed, so the measurement required
by the roadmap's reported metric is possible without instrumentation work later.

### 4.2 The discovery window

A document published after an enumeration may be missed by that read. It is found by the next
enumeration or publication catch-up, or by any read that names it. No document is silently lost: the
cursor removes the replay of unchanged documents, not the enumeration.

### 5. Read discipline and rebuild

### 5.1 A read that names a document

A read that names a document ensures that document is projected to its head before answering. A
finding read additionally ensures every target document its bindings name
(`knowledge-derived-views.md`).

The by-id read that triggers the discipline is `MindKnowledgePort::read`
(`crates/mindcore-runtime/src/spoke/served_knowledge.rs`): after the claim routes to the file store and
the head is read, it calls the catch-up seam with the head it already holds, so the catch-up names a
repository only when a head exists. The answer itself still comes from the head's bytes; the
catch-up is there so the projection agrees with what was served. `MindKnowledgePort` therefore holds
the tenant repository cache beside its authorities
(`served_knowledge.rs`) and reads heads through the read-only export view.

### 5.1a What a served read does with a failed projection

Neither served path may answer as if the projection were ensured when it is not. A collection read
verifies freshness without writing; a writable by-id read still ensures the document it names
(§5.1), while a non-writable by-id read (`SharedSqlite` or `ReadOnly`) serves the published head
without repairing it. The projection-state refusals are typed by `details.reason` (a propagated
store, chain or listing refusal carries no reason):

| Outcome | By-id read | Collection read |
|---|---|---|
| repository open or tenant refusal | propagate | propagate |
| store, chain or listing refusal while reading heads | propagate | propagate |
| `catch_up` refusal (store refusal, fence lost twice, listing failure) | propagate | not applicable; the collection read does not catch up |
| cursor absent, behind head, not index-ready, or naming another compiler | writable catches up inside the read; non-writable serves the head without repairing | refuse `InternalError`, `details.reason = "projection_lag"` |
| `projection_refresh_pending` row for the collection | writable rebuilds and refreshes inside the read; non-writable serves the head without repairing | refuse `InternalError`, `details.reason = "projection_refresh_pending"` |
| cursor and head conflict (same version different commit, missing ancestor, no head) | writable refuses `details.reason = "projection_desync"`, message naming the document and both commits; non-writable serves the head without repairing | refuse the read with the same marker |
| current | success | success |

The collection read refuses rather than excluding the document because this stage has no ranking
surface to exclude it from; an S7 ranking face may exclude instead, but it may not succeed. A
collection read never repairs lag, reindex, compiler mismatch or a pending refresh: publication and
explicit recovery do.

### 5.2 Collection reads and publication

A collection read — the search path and frame section admission alike — verifies the collection's
projection freshness with zero SQLite and Git writes before it reads any projected row. Under a
writable access mode it reads `projection_refresh_pending`, enumerates the collection's published
heads and, for each head, compares the stored `projection_cursors` row against the head's chain,
compiler stamp and index readiness, refusing a cursor row whose entry has no published head as
`projection_desync` (`MindKnowledgePort::ensure_collection`). Under a read-only access
mode it reads `projection_refresh_pending` and every `projection_cursors` row of the collection and
verifies each against the head's read-only chain, compiler stamp and index readiness
(`verify_collection_freshness_read_only`); a brand-new head with no cursor is not visible to such a
read, because such a read serves only rows the projection already holds. `MindKnowledgePort::ensure`
performs this check under every access mode, and frame admission performs it for both writable and
read-only stores. A failure returns the typed refusal of §5.1a; the read writes nothing to SQLite or
Git. No response may carry a section of an older version under the current version's identity.

Eager work belongs to the write side. Document publication reaching the gate
(`gate::write_declared_with_replay`) performs `catch_up_and_refresh` for the target collection after
a committed or incomplete receipt carrying a published outcome, catching the projection up to the
published heads and refreshing the derived lineage. The catch-up is best-effort: a refusal never
alters the committed receipt, and the next read's typed refusal surfaces the stale projection.
Explicit recovery performs the same eager work on demand: `rebuild::rebuild` drops the derived set,
replays every head and recomputes each document's evidence, while `catch_up_collection` catches up
and refreshes the derived evidence without dropping the set, discharging the refresh obligations
its walk recorded.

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
later file.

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

| Window | Durable state left | Read-path answer | Repair by publication or explicit recovery |
|---|---|---|---|
| head moved, projection not run | head new, cursor old | refuse `projection_lag` | next publication catch-up or explicit recovery catches up |
| crash inside the projection transaction | rollback, cursor unchanged | refuse `projection_lag` | same as above |
| first head published, no cursor row | head without cursor | refuse `projection_lag` under a writable access mode; invisible to a read-only access mode | publication catch-up or explicit recovery adopts it |
| crash between an advance and its derived refresh | cursor advanced, `projection_refresh_pending` row | refuse `projection_refresh_pending` | publication catch-up's refresh or explicit recovery discharges it |
| external ref surgery | cursor commit unrelated to head | refuse `projection_desync` | explicit rebuild |

Tests construct each durable state rather than injecting a fault, following the existing convention
(`crates/mindcore-runtime/tests/receipt.rs`). A collection read never repairs: every collection-read
window's answer is a typed refusal, and every repair is publication's eager catch-up or the explicit
recovery paths (a writable by-id read still catches up the document it names, §5.1).

## Invariants

1. Every derived row is a function of a document's chain at a compiler version and may be dropped.
2. A cursor names one document and one version; no shared sequence exists.
3. A step applies once per `(version, commit)`; a disagreement is `desync`.
4. A document's rows carry exactly one compiler version.
5. A head with no cursor is adopted; a document is never lost by a missed enumeration.
6. A search never ranks a partially applied document as current.
7. No store read happens inside a database transaction.
8. A rebuild drops the derived set by name and leaves every review decision intact.
9. `index_ready` false means reindex, never `current`; a read refuses it as `projection_lag`.
10. The lease-acquiring variant of a statement is never called from inside a transaction on the same
    one owned connection; `read_document_in` exists for that caller.

## Where it lives

- Migrations: `crates/mindcore-sqlite/migrations/0005_projection.sql`, applied by the embedded
  migrator (`crates/mindcore-sqlite/src/store.rs`) to every tenant authority database.
- Statements, the cursor CAS and the `DERIVED_SET` constant: `crates/mindcore-sqlite/src/projection.rs`
  (declared in `crates/mindcore-sqlite/src/lib.rs` beside `entry.rs`; `entry.rs`
  keeps the write-entry rows).
- The `Supersedes` index writer: `crates/mindcore-sqlite/src/derived_views.rs`
  (`replace_supersedes` replaces `supersedes_index` with the rest of the derived set). The
  source-first read path is landed in `crates/mindcore-runtime/src/frame.rs`. Migration:
  `crates/mindcore-sqlite/migrations/0008_revocation_and_supersedes.sql`.
- Catch-up planning and the apply step: `crates/mindcore-runtime/src/knowledge/projection/`
  (declared by `knowledge/mod.rs` as `pub mod projection`). It is outside the six-module purity list and
  still names neither the clock nor a connection.
- Read discipline seam: `crates/mindcore-runtime/src/spoke/entry/catchup.rs` (declared by
  `entry/mod.rs`). Its store reads go through `TenantRepos` (`entry/authority.rs`), the handle
  only this layer holds because only it depends on both stores.
- Wiring: `crates/mindcore-runtime/src/spoke/served_knowledge.rs` (`MindKnowledgePort::read`'s by-id
  discipline, the pure-read `ensure_collection`/`verify_collection_freshness_read_only` checks and
  `catch_up_and_refresh`), publication's hook in `crates/mindcore-runtime/src/spoke/entry/gate.rs`
  (`write_declared_with_replay`), frame admission in `crates/mindcore-runtime/src/frame.rs`, and the
  surface that constructs the port (`crates/mindcore-runtime/src/serving.rs`, compiled with the
  `serving` feature).

No new crate. The `knowledge` module stays free of the clock and the connection: the step receives compiled
content and returns rows, and the caller owns the transaction. The catch-up seam returns what it
advanced — `CatchUpOutcome::Applied { advanced: Vec<(DocumentRef, u64)> }` — and calls nothing in
the derived-views plan; that plan's refresh hangs off the outcome at the call site
(`knowledge-derived-views.md`).

## Change obligations

- Adding a derived table means appending its name to `DERIVED_SET` in the same change.
- Changing the cursor's fence fields changes every concurrent apply's meaning: the change must state
  the desync behaviour for rows written under the old fence.
- Changing the apply key changes idempotence for every already-projected document; a key change is a
  migration with a stated re-projection rule.
- Changing compiler behaviour requires a `compiler::VERSION` bump and a stated rebuild window; a
  behaviour change under an unchanged version leaves two incompatible rows carrying one stamp.
- A new read path that reads projected rows must verify freshness or refuse; bypassing the check
  makes a stale or partially applied document observable. A new write path that publishes documents
  must run publication's catch-up and refresh so readers do not refuse its own writes.
- Any call that issues a store read must stay outside the projection transaction.
- The catch-up outcome must keep listing every document whose version it advanced: the derived
  lineage refresh is driven by that list, and a step that advances a cursor without reporting it
  leaves a source finding stale.
- An ancestry check must compare commits, not versions: a check that resolves the cursor by version
  on the head's chain accepts a same-version different-commit cursor as an ancestor.
