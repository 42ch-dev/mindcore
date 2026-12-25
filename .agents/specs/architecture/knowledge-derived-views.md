# Derived views and review — container derivation, evidence, decisions, lineage refresh

Status: active — promoted from iteration 021 at its close
Plan: `knowledge-projection-derived`
Compass: `delivery-compass.md` D1–D17

## Scope

This spec is the normative rule text for the views half of S5. It fixes how a container view is
derived without an independent identity, what its cache identity names, how finding evidence and a
human review decision are kept apart and joined, and how an inbound lineage index keeps a source
finding current when its target publishes late. The cursor, apply, catch-up and rebuild path are fixed
in `projection-engine.md`; this page names the derived set it shares and does not restate it.

## Current state

### 1. Two kinds of state

| Kind | Rows | Rebuilt? |
|---|---|---|
| derived | `finding_evidence`, `lineage_inbound`, `container_cache_keys` | yes, by name |
| authoritative | `finding_review_decisions` | never |
| authoritative elsewhere | anchors on Facts, Beliefs, adopted copies and carrier records | never; read as input |

Evidence is a function of the document history at a compiler version, the retained lineage records and
the anchors currently carried by those authoritative rows. A review decision is not a function of any
bytes: a human dismissed or accepted it, and no rebuild may reopen it.

`projection-engine.md` §5.3 lists the derived set. `finding_review_decisions` is not in it.

### 2. Container derivation

### 2.1 No independent identity

A container — a collection, a domain or a folder — has no descriptor row, no folder commit, no
mandatory parent version and no collection-wide sequence. Its view is computed only from:

- the canonical path, and
- the versions of the child documents **visible under the caller's scope**.

Folder metadata and declared constraints are derived from those children and the path. There is
nothing to recreate after a drop: a rebuild from document heads reproduces the same path and the same
constraints.

### 2.2 The derivation

A derivation produces, in this order:

1. the visible child set — the child documents reachable under the path that the admitted scope may
   see, each with its projected version;
2. the authorization fingerprint of that scope;
3. the path-derived metadata and the declared constraints gathered from the visible child set;
4. a deterministic summary — a function of 1–3 with no model input.

An optional model abstract, where one is requested, is computed after 1–4 and carries its model,
prompt and input digest. Its absence leaves 1–4 unchanged; no container is unavailable because no
model responded.

### 2.3 Cache identity

The cache identity names: the visible child set and their versions, the path-derived metadata, the
authorization fingerprint and the compiler version. A child move, a child version change, a change in
the visible child set or a compiler change therefore produces a different identity.

The fingerprint stays in the server-side cache identity and never appears in a response. Because the
identity contains the visible child set and the fingerprint, a cache populated at high privilege
cannot serve a view computed at lower privilege: the identities differ, and a view computed for one
privilege is not reused for another.

The composition lives in the protocol adapter, not in the `ReadBinding` seam (compass D15). The seam
is frozen for this stage, and it could not compose the identity anyway: `ReadScope` carries a Mind and
a collection and is "not a proof of admission"
(`crates/mindcore-spi/src/knowledge/mod.rs:322-328`), so it names no caller and has nothing to
fingerprint. The caller's binding — tenant, principal and the live grant set the read was authorized
under — is produced by `MindKnowledgePort::admit`
(`crates/mindcore-runtime/src/spoke/served_knowledge.rs:136-151`) and exists nowhere else. `entry/container.rs`
composes the identity from that binding and the visible child set, and `derived_views.rs` stores it in
`container_cache_keys`; the fingerprint is a column of that table and of no wire shape.

### 3. Evidence

### 3.1 Inputs

Evidence is computed from:

- the document history at the active compiler version,
- the retained lineage records named by the source commits' `Lineage-Op` trailer,
- the anchors currently carried by Facts, Beliefs, adopted copies and carrier records, read from their
  own rows,
- the review decisions it joins (§4) — as a join, never as an input to the computation.

### 3.2 Document-level findings

An anchor that omits `section` is a document-level anchor and produces `document_modified` when the
whole-document digest differs. This kind is not in the drift ADR's table, which classifies sections
only: a whole-document anchor still has to name what changed, and the join key's section member is the
empty string for it (compass D22). A consumer that switches on finding kind must accept it.

### 3.3 Owner following

With the document history held fixed, adding, removing or re-anchoring an anchor produces the evidence
of the changed owner set:

- a removed or re-anchored owner yields evidence only for its current target;
- a tombstoned record yields none;
- a new anchor yields new evidence.

### 3.4 The join key

Evidence and a decision meet on one join key:

```
(collection, owner kind, owner identity, document identity, section id, finding kind, version)
```

The key is total: every finding this repository produces maps to exactly one row of it.

- `document identity` is the source document the finding is about, `(collection, entry_id)` — the
  two-field `DocumentRef` identity (`crates/mindcore-spi/src/knowledge/mod.rs:68-71`), never a joined
  spelling, because `entry_id` may contain `/`.
- `section id` is the compiled `Section.id` (`mod.rs:226-259`). A document-level finding carries the
  empty string, not NULL: SQL NULL never equals another NULL, so a nullable member would let the
  composite primary key of `finding_review_decisions` admit duplicate rows and would make the join
  miss every document-level decision.
- `finding kind` is the drift classification's kind (`section_modified`, `lineage_target_unpublished`,
  …; `.agents/adr/implemented/feature/2026-11-27-stable-section-identity-and-drift.md`).
- `version` is the version of the source document the finding is about. It is not the target's
  version and never a commit: a late target publication must keep the source finding's key so the
  decision joined to it survives the refresh (§5.2), and commit identity is the store's, not the
  document's.
- `owner kind` and `owner identity` name the anchor's owner. Each owner kind present in this
  repository has one fixed identity shape, encoded as a JSON array column so the shapes stay
  comparable without a separator (compass D14):

| owner kind | authoritative row | owner identity |
|---|---|---|
| `document` | the projected document itself (a document-level finding) | `["collection", "entry_id"]` |
| `fact` | `knowledge_entries` (`migrations/0001_init.sql:340`), no adoption anchor | `["collection", "entry_id"]` |
| `adopted_copy` | `knowledge_entries`, with an adoption anchor (`crates/mindcore-base/src/knowledge.rs:79-86`) | `["collection", "entry_id"]` |
| `cognition_record` | `cognition_records` (`0001_init.sql:377`), which holds every Belief and every carrier record | `["collection", "entry_id", "record_id"]` |

A Fact and an adopted copy share a table and an identity shape and differ only in kind; a Belief is a
`cognition_record` whose payload carries `kind: "belief"`. `world_facts` have no row of their own —
they are members of the carrier entry's `knowledge_entries` payload
(`crates/mindcore-base/src/ir.rs:208-211`) — so their owner is that entry under `fact`. The
`cognition_records` uniqueness `(collection, entry_id, record_id)` (`0001_init.sql:385`) is what makes
the three-element shape stable.

A new document version produces a new key and therefore a new review item; a dismissed item stays
dismissed for its own key and is not carried forward by name.

#### 3.5 The lineage binding shape

The drift classification cannot be recovered from `(from_section, to_section)` alone: a split and a
move differ only in how many successors there are and where they live, and a declared delete is
indistinguishable from an undeclared removal without the declaration. `mindcore_spi::knowledge::LineageBinding`
therefore carries two more members:

```rust
pub struct LineageBinding {
    pub document: DocumentRef,         // the source document
    pub from_section: String,          // the section as the source had it
    pub to_section: String,            // one successor; a split contributes one binding per successor
    pub kind: LineageKind,             // Rename | Move | Split | Delete
    pub target: Option<DocumentRef>,   // Some only for Move and Split
}
```

Rules that follow and must be enforced by the writer, not guessed by the reader:

- `Rename` and `Delete` have `target: None` and name the source document; a `Move` or `Split` names a
  target document that may differ from the source.
- A `Split` contributes one binding per successor, all sharing `from_section` and `kind`.
- A `Delete` is a declaration, and produces `intentional: true`; an absent declaration produces an
  undeclared removal instead, which has no binding at all.
- `auto_repairable` is true only when the successor's fingerprint equals the source section's, which
  the reader computes — it is never a field the writer sets.

The reader may not infer a kind from the binding's shape. A binding that does not satisfy its kind's
rule is a desync of the record, not a cue to guess.

## 4. Decisions

### 4.1 Authoritative row

A decision row carries status, reviewer, timestamp and note. It is written only by the review path —
`crates/mindcore-runtime/src/spoke/served_review/` — `mod.rs` (the face and its read), `admission.rs`,
`decision.rs`, `reanchor.rs` and `faults.rs` — the served face that reads the findings, records a
decision and performs the one repair that writes. The reviewer is the admitted caller, never a
caller-supplied string, and the timestamp is the call's; a decision names a finding the document's
evidence still carries, and a repeated decision on one key replaces it. The stored finding rows are
an index, never the proof: the transaction that records a decision re-reads that owner's anchor — its
Cognition record where the owner is one — and reclassifies it against the head exactly as the rebuild
does, so an owner that repaired its anchor, re-cited another version whose section matches, or lost
its record, refuses the stale key instead of recording a decision on evidence the document no longer
carries.

The status set is `dismissed`, `accepted`, `acknowledged` and `reanchored`. The first three are the
reviewer's judgement about the evidence and are written by a decision alone; `reanchored` is
written only by the re-anchor below, because it asserts a write as well.

**Every review call is admitted against the document it names.** The caller's own live grant, the
Mind's admitted read set and the document's own disclosure record decide whether the review state is
reachable at all — the same three decisions the cold history path makes, through
`history_document_admitted_in`. A document outside the read set, without a disclosure record, retired
or disclosed to another viewpoint answers one absence for the listing, a decision and a re-anchor.
The listing is then filtered to the owners whose collection the Mind may read: evidence is
tenant-wide, the review state a caller sees is not, so a foreign owner is neither listed nor
decidable.

### 4.1.1 Re-anchor

A re-anchor moves one finding's owner anchor to the document's current text. It is one explicit
review decision plus one ordinary write, and the whole call is one guarded transaction.

**The call is two steps, and only one of them writes an owner row.**

1. **A probe transaction** (`BEGIN IMMEDIATE`) answers the calls that write no owner row: a replay of
   an operation already `written` answers its recorded receipt, and an operation whose anchor carries
   its own generation finished its write and is finished here. The probe rolls back otherwise; it
   records nothing.
2. **The guarded put** (`ScopedKnowledgeTx::put_scoped_knowledge_entry_guarded`, `serving-seam.md`):
   the boundary owns the transaction and calls the re-anchor's guard inside it. `before` re-reads the
   operation and re-validates its reviewer, owner and target against the call; re-checks the caller's
   grant, the Mind's read set, the document's disclosure and (on a fresh operation) the finding's
   evidence in that transaction; requires the target to be the head and to carry the section it names;
   and stamps the owner's anchor with the operation's generation. `after` reads the head again, marks
   the operation `written` and records the decision in the same transaction. A refusal anywhere rolls
   the owner write and the decision back together.

**A replay is bound to its document.** The key names the document as well as the owner, so a call
admitted for one document can never answer another's recorded operation, and the probe re-makes the
whole admission — the live grant, the read set, the document's disclosure, its **current head** and
its claim — on the transaction that answers a receipt or finishes a proven write. One rule serves
every path, so a tombstone published after the caller was admitted refuses there, and a standing
disclosure row admits nothing on its own.

**The guard recomputes too.** The transaction that opens an operation and writes the owner re-reads
the owner's findings as the rebuild does, so evidence that leaves between the probe and the guard — an
owner repairing its anchor, or a lineage successor acquiring the section a `lineage_target_unpublished`
finding named — refuses instead of recording a decision on it. A recorded operation is its own
evidence; only a new one needs the recompute.

**Ownership and identity.** The operation carries a generation, stamped on the anchor, so only an
anchor that names the target *and* carries it is this operation's write; a written operation also
records the revision its boundary write settled at. There are two states, `pending` and `written`,
and one transaction: `before` opens the operation (or re-reads the one it already has), `after` marks
it written and records the decision, and a crash or a refusal leaves neither. The operation is opened
only while the finding is still evidence of the document, so a forged key cannot open one; a caller
whose probe saw no operation cannot consume the one another caller opened
(`REANCHOR_OWNED_ELSEWHERE`, `REANCHOR_RECORDED`); an anchor that names the target with no operation
behind it refuses (`ALREADY_AT_TARGET`); and a completed replay answers its receipt without rewriting
an existing decision, a manual one included.

**The Git head and the SQLite row share one lock.** The re-anchor's guarded transaction holds the
tenant's `BEGIN IMMEDIATE`, and the document publish gate takes the same transaction across its Git
publish (`knowledge-write-entry.md`). A publish can therefore neither advance the head between the
guard's after-hook and its commit nor land while a guarded write runs: the target the re-anchor records
is the head at commit. The one window that remains is a publication strictly after the commit, which
is an ordinary later advance — the anchor keeps naming the version it was written against.

**One exception.** A document is not a row: the ordinary put routes a document-typed entry to the
write gate (`serving-seam.md`), and the guarded entry refuses one (`DOCUMENT_IN_TRANSACTION`) at the
row boundary, after any guard transformation.

### 4.2 Survival

A rebuild drops evidence, recomputes it, and joins decisions on the key. The result is: no decision
reopened, no duplicate review item, and no decision lost because its evidence was recomputed.

### 4.3 Orphans

A decision whose owner no longer exists is retained and reported as orphaned — the case the record
exists for, so a gone owner row is not the live-owner predicate's business. A decision whose owner row
is still there — hidden, revoked or superseded — stays indistinguishable from no decision: those are
withheld owners, not gone ones. It is never deleted, so a later re-anchor cannot silently reopen a
decision a human already made. A re-anchored decision is the
ordinary case of this: the write makes the finding disappear, so the decision is reported orphaned on
the key it was decided on and no later version reopens it.

### 5. Inbound lineage index and refresh

### 5.1 The index

From the retained lineage records, the projection derives:

```
(target document, target section id) → (source document, binding id)
```

The index is derived and rebuilt with the rest of the derived set. It names **no finding key**: one
binding yields several findings of several kinds — a move's `section_deleted` plus its
`lineage_target_unpublished`, a split's `section_split` — and a retained record carries neither the
anchor owner nor a version, so a single key column would be either invented or lossy. The refresh
recomputes each affected source's findings from the record, which is what §5.2 requires anyway, and
then joins the same review decisions on the recomputed keys (compass D24).

**Discovery deviates from the ADR, deliberately and on the record.** The ADR names the records through
each source commit's `Lineage-Op` trailer. No such trailer exists: the write gate composes exactly
`Document-*` and `Write-*` (`knowledge-write-entry.md` §3.1), and a grep of the tree finds no writer
for `Lineage-Op`. The records themselves do exist and are durable — one JSON blob per operation at
`refs/mindcore/lineage/<enc operation id>`, never deleted
(`crates/mindcore-runtime/src/knowledge/store/lineage.rs:1-13`).

The projection therefore discovers records by enumerating that ref namespace, not by reading a
trailer. The two carry the same bindings; the record is the copy that survives reference surgery and
garbage collection, which is the property the ADR's acceptance row actually depends on. Adding the
trailer later is a write-entry change that neither this plan nor its tasks may make (compass D20).

### 5.2 Refresh

**A shape nothing recorded is reported, never compiled.** The refresh reads the source's own bytes
for no version. Its head comes from the projection; every other cited version comes from the
`cited_*` columns written when the finding was produced. When an anchor needs a shape neither source
holds — a new anchor, one that never drifted, a whole-document anchor, or a row written before those
columns existed — the refresh produces no finding for it and reports it as unclassifiable (owner kind,
owner identity, section, version). Producing a finding from whole cloth would invent evidence; reading
the source's bytes would be the recompile §5 forbids.

Two paths keep a source finding current, and both are the same computation:

- when a target document's projection advances, the affected source findings' successors are
  recomputed from the record and the target's chain;
- a by-id read of a source finding first ensures each bound target document is projected to its head,
  then recomputes.

Neither path recompiles or rewrites the source document. Both update the same finding key and join the
same review decision. A source caught up before its target, followed by the target's publication,
therefore updates the source finding while the source document's section, outline and index rows stay
byte-identical.

The first path is owned by this plan, not by the core plan (compass D16). The core catch-up seam
(`crates/mindcore-runtime/src/spoke/entry/catchup.rs`) knows nothing of lineage or evidence: it returns
`CatchUpOutcome`, and `Applied` carries every `(document, version)` it advanced. This plan adds the
one call that turns that list into a refresh — `evidence::refresh(pool, repo, &advanced)` — at the
seam's call site, so the two plans meet in one line of the protocol adapter and in no trait, hook or
registration. A rebuild-at-cursor does not advance a version and is not in the list, so a compiler
bump alone never triggers a refresh. The second path is this plan's own: `evidence.rs` calls the
core seam for each bound target before it recomputes, and the seam's answer is the same outcome
value.

### 5.3 Stability after ref removal

The successor resolves from the source commit's `Lineage-Op` trailer and its retained record. After
every staging and batch ref is removed and a garbage collection runs, the same successor resolves: the
binding does not depend on a ref that publication cleans up.

## Invariants

1. A container view has no independent identity; it is a function of the path and the visible child
   set.
2. The cache identity names the visible child set, the fingerprint and the compiler version; the
   fingerprint never appears in a response.
3. A view computed for one privilege is never served to another.
4. Evidence is derived and droppable; a review decision is authoritative and survives every rebuild.
5. A decision whose owner is gone is retained and reported orphaned.
6. A successor refresh never recompiles or rewrites its source document.
7. A successor resolves from the retained record after ref removal and garbage collection.

## Where it lives

- Migrations: `crates/mindcore-sqlite/migrations/0006_derived_views.sql`, a separate migration from
  the core plan's `0005` (compass D17).
- Statements: `crates/mindcore-sqlite/src/derived_views.rs` (a new module; `lib.rs:3-11` declares
  none today). The scoped put's body is `knowledge.rs::write_served_entry`, run by
  `RoutedKnowledgeStore::served_put_guarded` inside the transaction it opens; the review face reaches
  it through the store's `ScopedKnowledgePortInTx` implementation and supplies `ReanchorGuard`, and
  the ordinary put reaches the same method with `NoGuard`. A `HEAD_MOVED` refusal is a pre-commit
  rollback of that one transaction, not a later write that undoes an earlier one.
- Container derivation and cache identity: `crates/mindcore-runtime/src/spoke/entry/container.rs` (new;
  `entry/mod.rs:4-13` declares none).
- Evidence computation and successor refresh: `crates/mindcore-runtime/src/spoke/entry/evidence.rs` (new).
- The refresh call site: one line appended to `crates/mindcore-runtime/src/spoke/entry/catchup.rs` after the
  core plan has landed it.
- The rebuild drop list: three names appended to `DERIVED_SET` in
  `crates/mindcore-sqlite/src/projection.rs`, which the core plan creates.
- The review flow: `crates/mindcore-runtime/src/spoke/served_review/` (the served face — findings, decisions,
  re-anchor — with its admission, decision, re-anchor and transaction modules and their tests beside
  them). `crates/mindcore-sqlite/migrations/0015_review_reanchored.sql` widens the
  decision status set to admit `reanchored`; it moves the authoritative rows verbatim and touches no
  derived table. `crates/mindcore-sqlite/migrations/0016_reanchor_operations.sql` adds
  `finding_reanchor_operations`, the re-anchor's own write record, authoritative beside the
  decisions and absent from the drop list. It ships as its final shape — `pending` and `written`
  only, the operation's `generation`, and the owner-shape `CHECK`s per kind — because no release
  carries the earlier intermediate columns; `0017` and `0018` never ship.
  **Pre-release API decision (owner, M23 wp2).** The statement API's `Writing` state, its
  `claim_token`, `attempted_at`, `claim_reanchor`, the token argument of `finish_reanchor`, and the
  review face's lease/takeover refusals were removed outright. They were unreachable — the boundary
  owns the transaction, so a write and its decision commit together — and no release carries them, so
  there is no compatibility guarantee and no migration to preserve them.

  **The pass repairs the gap on its own.** The 30 s sweeper pass walks the tenant's `published`
  claims (keyset, bounded by `pass_budget`, resuming from the last key) and runs the same fenced
  ensure/remove for each, so a document published before this row existed — or one whose row a crash
  between I2 and step 8 lost — gets its disclosure record without waiting for another write. The
  report counts what it did (`metadata_reconciled`, `metadata_skipped` for a busy fence,
  `metadata_failures` for a row it could not write); ordinary contention is a skip, never a tenant
  failure.

The two migrations stay separable. `0006` references no projection row by foreign key and names a
document only by `(collection, entry_id, version)`; the tenant pool opens with `foreign_keys(true)`
(`crates/mindcore-sqlite/src/store.rs:23`), so a foreign key into `0005`'s tables would make `0006`
fail to apply on a database that has not run `0005` yet. The migrator applies by version number and
does not require the sequence to be contiguous (`store.rs:11`). The derived plan still merges after
the core plan (compass `## Plans`) because its refresh call site and its three drop-list names land
in files the core plan creates — a file-order dependency, not a schema one.

## Change obligations

- Changing the join key changes every stored decision's meaning: a key change is a migration, not an
  edit, and it must state how existing decisions are re-keyed or reported orphaned.
- Adding a table to the derived set means appending its name to `DERIVED_SET`
  (`projection-engine.md` §5.3) in the same change; a derived table outside that list is a leak.
- Adding an authoritative table means proving it is absent from the drop list and that a rebuild
  leaves it byte-identical.
- Changing the cache identity composition requires re-proving privilege separation: a high-privilege
  prewarm must not serve a low-privilege read under the new key.
- Changing container derivation requires re-proving that a rebuild from heads reproduces the same path
  and constraints with no folder descriptor.
- A new successor-refresh path must go through the shared computation; a second implementation is a
  contract fork.
- A new owner kind means a new row in the §3.3 table with one fixed identity shape; an owner whose
  identity shape varies by row breaks the join.
- `0006` must keep referencing no projection table by foreign key; a foreign key added to it makes
  the migration depend on `0005` having run and the two plans stop landing independently.
- A new decision status lands in three places at once: the migration's `CHECK`, `DecisionStatus`,
  and the review path that may write it. A status a plain decision can claim must not assert a
  write; `reanchored` does, so only the re-anchor writes it.
- The lineage refresh must keep reading the core seam's outcome list rather than the cursor table
  directly; a second reader of "advanced" is a contract fork.
- A review decision that writes a document — a re-anchor is the first — reads the target head and
  commits against it inside one held transaction, and every head move takes the publication fence
  (`knowledge-write-entry.md` §2.6). A head check that is not followed by a commit in the same
  transaction is a decision recorded against a target that may no longer be the head.
