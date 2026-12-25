# Tenant authority and gate wiring — per-tenant selection, admission, claims routing, export

## Scope

The admission half of the knowledge write entry: per-tenant authority selection, the gate driver, the wire split, the claim-routed read path, the export command, and the startup phase. It fixes how one write reaches the gate and how one read decides which store it uses.

## Current state

Implemented in `crates/mindcore-runtime/src/spoke/entry/{gate,split,routing,export,authority}.rs`, `crates/mindcore-runtime/src/spoke/served_knowledge.rs`, `mindcore-sqlite/src/{tenants,entry,knowledge}.rs` and `mindcore-daemon/src/{serve,main}.rs`. The gate is the only head-moving path (AC11); the claim decides the store for a by-id read; `knowledge.git` is a directory and never a link.

## Invariants

Plan: `knowledge-write-admission` (iteration `019-knowledge-write-entry`)
Status: implemented
Promoted to: `.agents/specs/architecture/knowledge-tenant-authority.md`

This spec is the normative rule text for the admission half of the write entry. Boundary rules come
from `2026-11-27-dual-store-knowledge-boundary.md`; the write-path order from
`2026-11-27-machine-owned-knowledge-writes.md`. This spec fixes the wiring shapes those ADRs leave
open. The intent/receipt/claims/activation schema, the receipt decider, the trailer set, the
dependency check and the sweeper are fixed in `write-entry-orchestration.md`; this page names the
transactions it defines (I1, I1′, I2, I3) and does not restate the DDL.

#### 1. Tenant derivation and authority selection

#### 1.1 The carrier

The tenant travels in the admission binding the host already writes into the `Scope`: the
`mindcore_caller` namespace gains two members beside `principal`.

```json
"mindcore_caller": {
  "principal": "<principal id>",
  "tenant": "<tenant id>",
  "session": "<host session id>"
}
```

`crates/mindcore-sqlite/src/knowledge.rs:36-68` declares the namespace and writes it
(`bind_caller`); `:70-79` reads it back (`bound_caller`); `:107-129`
(`is_exact_caller_binding`) is the shape rule, and this iteration widens it from one member to
exactly these three. `bind_caller` takes the three values and writes all three: a scope leaves the
knowledge admission either fully bound or not bound at all, so no reader ever sees a document write
with a principal and no tenant.

#### 1.2 Where each value comes from

| member | source | written by |
|--------|--------|-----------|
| `principal` | the daemon's peer table `[peers.<peer>]`, member `principal` (`crates/mindcore-daemon/src/serve.rs:953-966`) | admission callback |
| `tenant` | the same peer row, new member `tenant` of that `[peers.<peer>]` table, carried on the `Principal` the mapping answers (`Principal.extensions.mindcore.tenant`, built at `serve.rs:965-975`) | admission callback |
| `session` | the host session minted once per accepted connection (`## 1.6`) | admission callback |

Putting the tenant on the `Principal` rather than in a second mapping closure keeps one
authenticated identity per peer: the peer row is the only place that names who a peer is, and the
principal object is the one value that crosses every face's admission (`MemoryAdmission`,
imported from `spoke_connect` by `crates/mindcore-runtime/src/serving.rs:47`).

#### 1.3 Injection point

The `scoped_knowledge` admission callback
(`crates/mindcore-runtime/src/serving.rs`) is the single site where the authenticated peer becomes
a `(principal, scope)` pair. The order inside it becomes:

1. resolve the principal (and the tenant on it) from the peer id;
2. open the tenant authority (`TenantAuthorities::for_tenant`, `## 1.5`);
3. `admitted_mind` over **that** authority's connection — the Mind admission is the first statement, and it
   now runs on the selected database;
4. `bind_caller(scope, principal, tenant, session)`;
5. `validate_admission_scope(scope)`, the validator that applies the widened shape rule.

The face admission resolves the tenant (`selected_tenant`) and runs the Mind admission on
`tenant.connection` (`admitted_mind_in`); no pool is involved. The knowledge, history and adoption
faces call the same function, so they inherit the selection with no second code path.

#### 1.4 Forgery surface

A caller-declared scope reaches the store as the admitted scope merged with the request's own
extensions, and the merge is admitted-wins per namespace
(`spoke-connect`'s resolved `responder::effective_scope`: the request's map is cloned, then every
admitted namespace is inserted over it). Three properties together make the tenant unforgeable:

1. **Same-namespace overwrite.** A request that declares `mindcore_caller` has that namespace
   replaced by the admitted one; the value the store reads is the host's.
2. **No other namespace survives.** A request's extra namespaces stay in the merged map, and
   `validate_admission_scope` (`knowledge.rs:81-105`) refuses any namespace besides
   `mindcore_caller` and any member besides the three, so a smuggled `mindcore_tenant` is an
   `INVALID_INPUT` before any statement.
3. **The tenant is not in the payload.** No wire member names a tenant; `document_ref`, the request
   id and the dependency list are the only caller members this iteration reads (§3), and none of them
   selects an authority database.

`scope_matches_admission` in the resolved `responder` module compares `scope_id` and `viewpoint` only,
so the binding is not part of the equality check — property 1 and 2 carry
the guarantee, and the store re-applies the shape rule to whatever scope it receives.

#### 1.5 Layout, opening and connection policy

The authority root is the daemon's `store_path` (a directory; today's single-file path becomes the
root and no file is migrated — compass D4):

```
<root>/lock                                  the daemon's single-instance lock
<root>/tenants/<tenant>/authority.sqlite3    one authority database per tenant
<root>/tenants/<tenant>/knowledge.git        one bare repository per tenant
```

`tenant` is a validated token, `^[a-z0-9][a-z0-9_-]{0,62}$`, checked at config load so a directory
component can contain no `/`, no `.` and no `..`. A peer row whose tenant token is invalid is a
start failure naming the file and the key, like every other config refusal
(`crates/mindcore-daemon/src/config.rs:1-16`).

`crates/mindcore-sqlite/src/tenants.rs`:

```rust
#[derive(Clone)]
pub struct TenantAuthorities {
    tenants: PathBuf,                                                  // canonical <root>/tenants
    opened: Arc<TenantCache>,
    identities: Arc<Mutex<BTreeMap<StorageIdentity, Registration>>>,
}

impl TenantAuthorities {
    pub async fn open(root: PathBuf) -> SpokeResult<Self>;              // creates <root>/tenants
    pub async fn for_tenant(&self, tenant: &str) -> SpokeResult<Arc<TenantDb>>;
    pub async fn open_all(&self) -> SpokeResult<Vec<String>>;           // every directory under tenants/
}

pub struct TenantDb {
    pub tenant: String,
    pub connection: ConnectionHandle,
    pub directory: PathBuf,                                            // canonical: no link, no `..`
    pub repo_path: PathBuf,
}
```

- **Open policy**: lazy per tenant, cached for the process's life, no eviction. The tenant set is the
  configured peer set, so the cache is bounded by configuration, not by traffic.
- **Connection**: one owned `ConnectionHandle` per tenant instead of a pool: `journal_mode(Wal)`,
  `foreign_keys(true)`, `busy_timeout(5 s)` and one initialization window on one physical connection
  — the settings and window `MindStore::open` uses (`crates/mindcore-sqlite/src/store.rs`). Every
  statement runs on a `ConnectionLease` acquired from that handle, FIFO and deadline-bound; the
  lease owns the connection exclusively while it lives, so the tenant's writes serialize on the one
  connection the dual-store ADR relies on. A migration runs on open (`MIGRATOR`), so a new tenant
  directory is created and migrated on first use.
- **No cross-tenant handle**: `TenantDb` is reachable only from `for_tenant`, and every adapter that
  needs the connection holds `Arc<TenantAuthorities>` instead. A statement that wants the connection
  must name a tenant first, which is the static form of "selection precedes every query".
- **Refusals**: an unknown tenant that cannot be created is an internal error naming the path; a peer
  whose principal carries no tenant is `NOT_AUTHORIZED` (no existence detail), the same answer an
  unmapped peer gets.

The repository half of the handle lives beside the gate, in
`crates/mindcore-runtime/src/spoke/entry/authority.rs` (`TenantRepos`: one `Arc<GitDocumentStore>` per
tenant, opened with `GitDocumentStore::open` so its recovery runs before the first request, cached
for the process's life). It sits there rather than in `mindcore-sqlite` because only the entry layer
depends on both stores; the SQLite crate keeps the connections and the path layout, and never names `gix`.

#### 1.6 Session mint

`serve_connection` (`crates/mindcore-daemon/src/serve.rs:1367-1395`) mints one session id per
accepted connection: `<unix nanos>-<connection ordinal>`, the mint shape `begin_attempt` already
uses (`crates/mindcore-runtime/src/knowledge/store/stage.rs:451-468`), so no dependency is added. The id is
bound into the knowledge face's admission binding for every knowledge request of that connection,
and it dies with the process: a session does not survive a restart, which is what "session" means
for attribution.

The daemon composes the session's ports once, with
`host.surface.ports_for_session(&session).await`, and passes the resulting `Arc<SessionPorts>` as
`Arc<dyn RemoteServePorts + Send + Sync>` to `ConnectResponderOptions`. `MindcoreSurface` retains
only the memory face's process-wide ports (`pub memory_ports`, at
`crates/mindcore-runtime/src/serving.rs:975`). The knowledge, history, adoption, view and
hydration faces are composed per connection, but only the scoped-knowledge admission carries the
minted session:

```rust
pub async fn ports_for_session(&self, session: &str) -> SessionPorts;
```

The definition is at `crates/mindcore-runtime/src/serving.rs:1019`. It passes `session` only to
`scoped_knowledge`, whose admission calls `bind_caller` (`serving.rs:420-451`), so two live
connections of one peer keep distinct attribution on the knowledge path. The history and adoption
admissions run the same tenant and Mind admission but return `base_scope(scope_id)` with no caller
binding (`serving.rs:466-513` and `525-556`): history compares the request scope byte-for-byte, and
adoption compares the request destination, so a caller binding there would refuse every scoped
request. The view and hydration admissions are session-agnostic as well.

The scoped-admission callback signature carries no session
(`spoke-connect`'s resolved `ScopedKnowledgeAdmission` and `PeerOrScopedAdmission::admit`), and a
process-wide session would answer the wrong question on the knowledge path; a process-wide `ports`
field would therefore be incorrect.

#### 1.7 Startup warm

`serve::run` calls `TenantAuthorities::open_all` before the surface is composed and before the socket
is bound (`serve.rs:264-330`), and each open runs the migration and the activation transaction. A
peer therefore never pays for a first-use open, and no document write can race its tenant's
activation.

#### 2. Gate wiring — the fixed seven steps

#### 2.1 Steps, space and durable effect

Seven ADR steps, with the intent write that the ADR places before the first staging credential
(`write-entry-orchestration.md` §1) as step 1b, and the metadata row a publish ensures after I2 as
step 8:

| # | Step | Space | Durable effect |
|---|------|-------|----------------|
| 1 | admit and resolve: tenant, grant, collection, `document_ref`, claim state and owner, request id and digest, dependency parse | SQLite read on the tenant connection | none |
| 1b | record the intent and reserve the ids | SQLite write, **I1** | `write_intents` row (`state='staging'`, `attempt` NULL, lease), one `reserved` claim per target |
| 2 | fence: `head` for every target, resolve each named version to its commit, apply create/update/delete rules | Git read | none |
| 3 | validate: `Compiler::compile` + `validator` over each candidate against its base | pure | none |
| 4a | `begin_attempt` | Git write | `attempts/<a>` = live sentinel, `MustNotExist` |
| 4b | `stage_attributed` per target | Git write | candidate commits, `staging/<a>/<c>` refs; no head moves |
| 5 | dependency check (§4 of the orchestration spec) | Git read | none |
| 6 | publish: one `publish` or one `publish_batch` (its `batch/<op>` decision ref, then per-target compare-and-swap) | Git write | the head compare-and-swaps, and for a related set the decision ref |
| 6b | settle: `settle_pending` for the related set (usually the sweeper's, reachable here after a crash) | Git write | `settled/<op>`, attempt revoked, batch and staging refs deleted |
| 7 | project and answer: claim update, intent `settled`, receipt, outcomes, dependency findings | SQLite write, **I2** | `knowledge_claims` rows, `write_intents`, `knowledge_write_findings` |
| 8 | ensure each published document's metadata row: `entry::review::write_document_metadata` for a live head, `remove_document_metadata` for a tombstoned or absent one | the tenant's publication fence, taken after I2 and held across the head read and the row write (its transaction is the row write's) | one `knowledge_entries` row per live document (the disclosure record review admission reads), removed with the document; no claim, head or receipt change, and an existing row answers `KNOWLEDGE_ENTRY_ALREADY_EXISTS` |

Step 8 is the one step a replay repeats: every path that answers a receipt carrying published
outcomes — the settled branch of a replay, and the decider behind a decided batch — re-runs it, so a
crash between I2 and step 8, or a row write that failed, is repaired by the next replay instead of
leaving the document unreadable to review. The re-run is idempotent (an existing row answers
`KNOWLEDGE_ENTRY_ALREADY_EXISTS`) and touches no claim, head or receipt.

**The pass repairs what no write will reach.** A document published before this row existed has no
replay to repeat its step 8, so the 30 s sweeper pass walks the tenant's `published` claims — keyset
order, bounded by `pass_budget`, resuming from the last key a pass reconciled — and runs the same
fenced ensure/remove for each. It is the same pair of helpers, not a second writer: the fence holds
the head read and the row write, so a concurrent publish and the pass cannot interleave. The pass
reports `metadata_reconciled`, `metadata_skipped` (the fence was busy past its patience — ordinary
contention, never a tenant failure) and `metadata_failures` (a row it could not write or remove), so
the backfill is visible instead of silently deferred.

**The head and the row are one serialized step.** A publish takes the publication fence for its Git
move; step 8 takes the same fence and reads the head inside it, then writes or removes the row on that
same transaction. Neither can be overtaken: a stale non-delete replay cannot recreate a deleted
document's row, and a delete cannot remove the row a republish just earned. The fence's transaction is
the row write's own — a second acquire would wait on the connection the fence holds — so the step is
also free of the self-deadlock the wider shape had. Review admission then verifies the **current head
and the claim** beside row presence — in the one shared admission every path calls, the written-receipt
probe included: a row that outlived its document, or one under an id no publish has claimed, admits
nothing, and a tombstone published after the caller was admitted refuses at the probe.

The four SQLite transactions below, plus the metadata row's own, are the only SQLite writes on the
path:

| tx | contents | guard |
|----|----------|-------|
| **I1** | insert `write_intents`; per target: insert a `reserved` claim, or keep an existing `published` claim the operation updates or deletes | `BEGIN IMMEDIATE`; the intent primary key refuses a concurrent duplicate; a claim insert conflict re-reads the row: this request's own `reserved` is idempotent, another request's `reserved` answers `CLAIM_RESERVED`, `legacy_occupied` answers `LEGACY_OCCUPIED` |
| **I1′** | read the persisted intent's targets inside the transaction; `UPDATE write_intents` to `staging` with the new `attempt`/`attempt_seq`/lease; re-reserve each persisted target's released claim | `WHERE state <> 'settled' AND attempt_seq = ?` (the value the retry read); the retry's target list must equal the persisted set exactly (`DOCUMENT_REF_MISMATCH` otherwise, including an empty or partial list); any claim the retry cannot obtain rolls the whole advance back |
| **I2** | claim `reserved → published` per published target; delete the claim of an unpublished target only while it is `reserved` by this request; intent `settled` + receipt + outcomes; dependency findings | one `BEGIN IMMEDIATE`; idempotent by primary keys, so a repair writes the same rows |
| **I3** | intent `released`; delete this request's `reserved` claims | `WHERE state='staging' AND attempt_seq = ?` |

**Storage identity, not only path identity.** A tenant's authority database and repository are
identified by their file identity, not by their canonical path: a canonical path check cannot see a
hard link. Opening a tenant takes the opened storage's `(device, inode)` pair and refuses when the
process already holds that pair under a different tenant, so two configured tenants can never share
one authority database or one repository through a link of any kind. The check runs before the
first statement executes on the new connection and before any repository handle is retained.

**A claim belongs to an open, not to a call.** An identity registration has two states: `pending`
while the open that took it has not yet produced its handle, and `committed` once the connection or
repository exists. A `pending` registration is released when its open fails; a `committed` one is
held for the process's life and is never released by a later open's failure. A second open of the
same tenant while a `pending` registration exists takes a reference to it, so the identity stays
registered until the last holder is gone — a failed first open can therefore never free an identity
that a live second open still uses.

**Only a regular file is storage.** The database leaf is created only when absent (`create_new`) and
is refused when the existing path is not a regular file; an existing leaf is never opened
write-blocking for creation purposes, so a FIFO or device at that path cannot stall startup. The
repository leaf likewise must be a directory.

**I1 admission of published targets.** A claim in state `published` is owned by the document, not
by any request: it routes reads for the document's whole life and is never re-reserved. When I1's
operation updates or deletes a target whose claim already reads `published` (verified inside the
same transaction), I1 keeps that claim untouched instead of inserting a `reserved` row; a `published`
claim can only have come from an earlier committed write of the same document, so the fence step —
not the claim — decides whether the operation is legal. A create that loses the reservation race is
refused exactly as before, and no path rewrites `published` back to `reserved`.

No SQLite transaction spans a Git write, and no Git operation runs inside a SQLite transaction —
and that rule binds reads too: a dependency head read or a history query taken while an I2
transaction is open holds the tenant's only connection across a Git call. The moved-dependency set is
therefore computed **before** `BEGIN IMMEDIATE` and passed into I2 as data; I2 writes the receipt,
the claim transitions and those prepared finding rows, and nothing else.

**The witness is recorded at step 4b, before it can be needed.** Step 4b has already written the
candidate commits into `write_intents.staged_commits`, so a crash between a head compare-and-swap and
I2 leaves the decider a reachability proof rather than a bounded search (§2.2 of the orchestration
spec). I2 never clears the column: the candidate set is a property of the request, it is small (one
entry per target), and a settled row therefore keeps the evidence its outcomes name. A retention or
vacuum policy for it belongs to the sweeper's housekeeping, not to the write path.
That split is what keeps one tenant's single write connection free while a stage or a settlement
does its work, and it is why every boundary in §2.2 has a repair instead of a lock.

**One head-moving path.** `DocumentStore::publish` and `DocumentStore::publish_batch` are called from
`crates/mindcore-runtime/src/spoke/entry/gate.rs` and from nowhere else; the store exposes no other method
that moves a head ref (`crates/mindcore-runtime/src/knowledge/store/mod.rs:479-559` is the whole trait
surface, and the inherent methods listed at `:458-476` read refs or settle a decision). AC11's grep
therefore has one call site to find.

#### 2.2 Crash-window matrix

`D` is the durable state after the crash, `A` the action that resumes, `O` what a receipt answers
before that action runs, and `R` what the retry of the same request id does.

| boundary | D | O | A | R |
|----------|---|----|----|----|
| 1 → 1b | nothing written | `unknown` (no row) | none | fresh gate run: nothing was reserved and no attempt exists |
| 1b → 2 | intent `staging`, `attempt` NULL, claims `reserved` | `unknown` (decider row 7: no attempt) | I3 after the lease, or the retry's I1′ | stage directly: no attempt exists, so nothing can publish |
| 2 → 3 | unchanged (fence is a read) | as above | as above | as above |
| 3 → 4a | unchanged (validation is pure) | as above | as above | as above |
| 4a → 4b | attempt live, no staging ref, `attempt` recorded | `in_flight` (row 6: a live attempt can still stage) | release (§5.3 of the orchestration spec) after the lease, or the retry's release | release the live attempt (revocation marker), then I1′ and a new attempt |
| 4b → 5 | staging refs exist, attempt live | `in_flight` | release after the lease | release (`discard` deletes the staging set), then I1′ |
| 5 → 6 | unchanged (check is a read) | `in_flight` | release after the lease | release, then I1′; the check runs again on the new candidates |
| 6 → 6b (related set) | decision ref present, some heads moved | `in_flight` (row 4) | `settle_pending` (sweeper pass or retry) | replay: I2 from the settled record; never a second decision — `publish_batch` answers `AlreadyExists(operation_id)` |
| 6 → 7 (single document) | head moved, staging ref possibly still present | `committed` (row 5: the head carries `Write-Request`) | I2 repair on the next read | replay: the receipt answers `committed`, nothing is staged |
| 6b → 7 | settled record written, refs swept | the settled state (row 3), repaired into the row | I2 repair | replay: the receipt answers the settled state |
| 7 (committed) | row `settled` | row 2 | none | replay: the receipt answers, nothing is staged |

Every boundary reaches a state a later pass repairs, and no boundary leaves a target whose head
moved but whose receipt denies it: row 5 of the decider reads the heads, and only an attributed
commit can satisfy it.

#### 2.3 Failure-combination matrix

Every refusal below is an existing `SpokeRejectCode` wire code; the specific case travels in
`details.reason` where one code covers several, and no new code is introduced (the protocol's code
set is closed; the resolved `spoke-operations` `SpokeRejectCode` is the authoritative vocabulary).
Each step's refusal, its observable result, and what survives:

| step | failure | observable | durable state |
|------|---------|-----------|---------------|
| 1 | no tenant / no grant / unknown Mind | `NOT_AUTHORIZED` (fixed text, no details) | nothing |
| 1 | malformed caller member: `document_ref`, request id, or label | `INVALID_INPUT {reason}` naming one reason: `DOCUMENT_REF_MISMATCH`, `REQUEST_ID_REQUIRED`, `DOCUMENT_LABEL_INVALID`, `ATTRIBUTION_UNENCODABLE`, `DOCUMENT_NAMESPACE_RESERVED`, `ACTIVATION_REQUIRED` | nothing |
| 1 | a well-shaped dependency declaration failing a semantic check | `INVALID_INPUT {reason: "DEPENDENCY_DUPLICATE"}` or `INVALID_INPUT {reason: "DEPENDENCY_SELF"}` (orchestration §4.1) | nothing |
| 1 | malformed dependency member (not an object of `collection`, `entry_id`, `version`; a version below 1) | code-only `INVALID_INPUT`, no `details.reason` (orchestration §4.1) | nothing |
| 1 | claim `legacy_occupied` on a document write | `KNOWLEDGE_ENTRY_ALREADY_EXISTS` with `details.reason = "LEGACY_OCCUPIED"` | nothing |
| 1 | claim `reserved` by another request | `REVISION_CONFLICT` with `details.reason = "CLAIM_RESERVED"` (retryable) | nothing |
| 1 | request id reused with a different payload | `IDEMPOTENCY_CONFLICT` | the first intent stands untouched |
| 1 | request id resolved to a receipt | the receipt, no staging | nothing written |
| 1b | intent or claim primary key taken (a racing duplicate) | `IDEMPOTENCY_CONFLICT` / `REVISION_CONFLICT {reason: "CLAIM_RESERVED"}` after re-reading the row | the winner's row stands |
| 2 | head absent where a version is named, head at another version, tombstone named for an update | `REVISION_CONFLICT` with `details` naming the document, the declared version and the current version | I3 releases the reservation; no ref moves |
| 2 | create over an existing head, tombstone included | `KNOWLEDGE_ENTRY_ALREADY_EXISTS` | I3; no ref moves |
| 2 | create or update naming a tombstone | `INVALID_INPUT {reason: "DOCUMENT_DELETED"}` | I3; no ref moves |
| 3 | one violated rule | `INVALID_INPUT` with every rule name and byte range | I3; no object is written |
| 4a | attempt name collision after 8 mints | `INTERNAL_ERROR` | I3 |
| 4b | revoked or missing attempt | `REVISION_CONFLICT {reason: "ATTEMPT_REVOKED"}`, or `INVALID_INPUT {reason: "STAGING_EXPIRED"}` for a consumed credential | I3 |
| 5 | a dependency moved | `INVALID_INPUT {reason: "DEPENDENCY_MOVED"}` with `details.moved` | `discard` swept the candidates; I3 released the claims |
| 6 | head moved between the fence and the compare-and-swap | `REVISION_CONFLICT` with declared and current versions | I3; nothing published |
| 6b | a target stays `RefBusy` | the batch stays decided and unsettled; the put answers the `in_flight` receipt, and a later pass completes the batch | decision ref retained (correct: never abandoned) |
| 7 | I2 write fails | `INTERNAL_ERROR`; the commit and the settlement stand, and the receipt repairs on the next read | recoverable: rows 3 and 5 of the decider |

A refusal before step 6 publishes nothing, and a lost compare-and-swap after step 6 is not reachable
— the compare-and-swap is the decision.

#### 3. Wire split — document writes vs dynamic rows

#### 3.1 There is no new wire operation

The protocol carries three knowledge operations
(`spoke-connect`'s resolved `is_knowledge_op`: `port.knowledge.get`,
`port.knowledge.put`, `port.scope.list_knowledge_entries`) and their payloads are decoded by that
crate, so this iteration adds no operation. Caller intent travels in the entry's own `extensions`
bag — the channel the dual-store ADR already sanctions for `document_ref` — under the host namespace
`mindcore`:

| member | shape | required |
|--------|-------|----------|
| `document_ref` | `{"collection": string, "entry_id": string}` | no |
| `request_id` | string, 1–128 bytes | yes for a document write |
| `dependencies` | array of `{"collection","entry_id","version"}`, at most 64 | no |

The gate reads these from the submitted entry and never persists them as entry extensions: a
document's content lives in the file store, and the intent row is where its request data lives.

**Addressing.** A labelled write without `document_ref` targets the Mind's registered
`knowledge_collection` (the route `registered_collection` already resolves,
`crates/mindcore-sqlite/src/minds.rs:522`). A labelled write naming `document_ref.collection`
targets that exact collection; a collection other than the Mind's own requires a write grant on it,
and the pre-read, the fence, the publish target and the receipt all use it. `ref.entry_id` and
`entry.entry_id` must be identical before any pre-read, else
`INVALID_INPUT {reason: "DOCUMENT_REF_MISMATCH"}` and nothing mutates **that this surface can control**.
A pinned wire put is narrower: the responder pre-reads before the gate is reached, and that read is an
ordinary by-id read, so it repairs a `reserved` claim whose head already carries this request's
attribution (§3.4, "The pre-read's repair is a wire side effect"). The gate itself validates before it
opens a tenant; the typed port therefore does promise "no effect before validation", and the wire
promises it only once the pre-put hook exists (D44). An unqualified request
resolves only inside the primary Mind collection; a shared document is reachable only through the
qualified ref (dual-store rule 7).

#### 3.2 The label

A write is labelled `spec` when `entry.entry_type == "spec"`, which is the wire label the dual-store
ADR fixes. A labelled write whose `entry_id` does not start with `spec.` is refused
`INVALID_INPUT {reason: "DOCUMENT_LABEL_INVALID"}`: the reserved type and the reserved prefix travel
together, and a half-labelled write is a caller mistake rather than a silent demotion.

#### 3.3 The routing rule (total)

`claim` is read on the tenant authority, after tenant selection and before any entry, collection or
grant statement beyond the Mind route:

| label | activation marker | claim | route |
|-------|-------------------|-------|-------|
| `spec` | absent | any | refuse `INVALID_INPUT {reason: "ACTIVATION_REQUIRED"}` |
| `spec` | present | `legacy_occupied` | refuse `KNOWLEDGE_ENTRY_ALREADY_EXISTS {reason: "LEGACY_OCCUPIED"}` |
| `spec` | present | `reserved` by another request | refuse `REVISION_CONFLICT {reason: "CLAIM_RESERVED"}` |
| `spec` | present | `reserved` by this `(principal, request_id)` | gate (replay branch: the receipt decides, §3.4) |
| `spec` | present | `published` | gate (update or delete of the document) |
| `spec` | present | absent | gate (create) |
| other | present | `spec.`-prefixed id, claim `legacy_occupied` | the SQLite path unchanged (a seeded citation keeps writing, whatever the incoming type) |
| other | present | `spec.`-prefixed id, claim `published`, incoming entry type `spec` | the SQLite path unchanged (the document's metadata row) |
| other | present | `spec.`-prefixed id, any other claim, or an incoming entry type other than `spec` | refuse `INVALID_INPUT {reason: "DOCUMENT_NAMESPACE_RESERVED"}` — an existing row does not widen the rule |
| other | absent | any | the SQLite path unchanged |
| other | present | any other id | the SQLite path unchanged |

Every write is therefore a gate write, a legacy write, or a refusal with a named reason: the rule is
total. Two clause notes:

- Pre-activation a labelled write is refused while an existing `spec.` *row* stays writable, because
  a dynamic write of that row is unlabelled (`other` row above). That is what "every prefixed id stays
  a dynamic row" means once the label carries intent.
- After activation an unlabelled *create* under the reserved prefix is refused, so no new dynamic row
  can appear outside the claim inventory and no document can later shadow a citation. Updates and
  replays of existing rows are untouched, which is the dual-store acceptance ("a seeded `spec.` Fact
  is read, written and replayed from SQLite before and after activation"). One create is admitted:
  the document's own metadata row — entry type `spec` under an id whose claim is `published` — which
  is the disclosure record the qualified review face admits a document by. It is not a citation: the
  row writes no claim and moves no head, and the same id under `absent`, `reserved` or any other
  entry type is refused `DOCUMENT_NAMESPACE_RESERVED` exactly as before. Its one production writer
  is `entry::review::write_document_metadata`, which step 8 calls for every published document and
  which the sweeper's tenant pass calls for every published claim, and which is never reachable from a
  labelled put: §3.2 routes every `spec`-typed write to the gate, so no wire request can create the
  row. It is not a knowledge row: the ordinary list and its bound
  count it out, and a document that is deleted loses it — a tombstone publish's step 8 removes the
  row, and a replay of an older non-delete request finds a tombstoned head and leaves it removed.

**A tenant's `knowledge.git` is a directory, never a link.** Every boundary refuses a link at that
leaf — the serving read, the export, and the startup warm — so a host that materialises the repository
elsewhere must present the directory itself. One policy at three boundaries beats three policies that
agree only by accident (the earlier shape let serving accept a contained link that export refused).

#### 3.4 The receipt on replay

**For a request that reaches the gate**, a labelled write whose `(principal, request_id)` already has
an intent row does not stage: the gate runs the decider (`write-entry-orchestration.md` §2.2) and
answers it as the put response's `entry.extensions.mindcore.write_receipt`. Which requests reach the
gate on the wire is the table below, not this paragraph:

```json
"write_receipt": {
  "request_id": "6b0f0d1e-4a3c-4f6e-9a52-0d7f2c1b8e44",
  "digest": "3f9a1c07d8b2e45f60a1c3d95e7b284f0a6c1d3e9b42f7a8c05d61e2b9f04a37",
  "state": "incomplete",
  "outcomes": [
    {"collection": "mind_wren", "entry_id": "spec.policy", "published": true,
     "version": 4, "commit": "5f1c2d9e07ab34c8d61e0b9a7f3c48e2d5107b6a", "reason": null},
    {"collection": "mind_wren", "entry_id": "spec.escalation", "published": false,
     "version": null, "commit": null, "reason": "head_moved"}
  ]
}
```

`state` is one of `in_flight`, `committed` or `incomplete`; `unknown` produces no `write_receipt`
member at all, because `unknown` is answered by *not* finding a row: a
`(principal, request_id)` with no intent is a fresh write, and the gate runs. That is the ADR's
"`unknown` is the only state in which a resend is safe", expressed on the one surface the protocol
offers.

The ADR rejects "treat a replayed put as the receipt" because, without a write intent record, a repeated
create is refused before the store runs and the caller cannot tell its own replay from a competing
writer's win. Compass D3 removes that premise: the intent row is keyed by the caller's own id and is
read before any fence **inside the gate** (the responder's own CAS runs before the gate is reached on
the wire, which is why the table above lists the two refusals it can answer first), so the replay is
distinguishable, and the answer names the caller's own
request. AC2's "resolved by the receipt lookup as `committed` without replaying the put" therefore
reads as the property the replay has: it performs no staging, no validation and no publication, and
it answers from durable records — which is what "without replaying" protects. The lookup is
caller-authorized by step 1 (the write grant is checked before the row is read), negotiated by the
`mindcore` extension namespace being host-advertised, and never an existence oracle: another
principal's id is a different primary key and answers by running its own write.

**The wire reaches this branch only for a create.** The resolved responder dependency
pre-reads every put through the same `get` the read path uses and refuses before the store runs:
a base-less labelled create over an occupied id is answered `REVISION_CONFLICT`, and an exact
update/delete retry whose base is now stale is answered `STORED_REVISION_STALE`. One pre-read answer
cannot serve plain reads, admit a labelled create over an occupied slot, and admit a stale-base retry
at once, so the receipt cannot be delivered on that surface. This is the ADR's own conclusion
(`2026-11-27-spoke-knowledge-protocol-gaps.md` line 78 rejects "treat a replayed put as the
receipt" for exactly this reason; line 60 routes a lost response to a negotiated verb that bypasses
the put CAS). Therefore:

| surface | replay answer | caller recovery |
|---------|---------------|-----------------|
| typed port / gate | the receipt, per this section | none needed |
| typed port / gate, decider answers `unknown` | `REVISION_CONFLICT {reason: "WRITE_UNSETTLED"}` — `unknown` is a lookup state and never leaves the gate as a successful put | re-issue; nothing published |
| wire, any retry the pre-read can serve | the responder's `REVISION_CONFLICT` (occupied) | re-read, then resubmit at the served base |
| wire, any retry the pre-read cannot serve | the responder's `STORED_REVISION_STALE` | re-read, then resubmit at the served base |

No wire retry reaches the gate's receipt: once §4 routes a by-id read to the file store, the
responder's pre-read serves the document for every labelled put, so its CAS refuses before the split
runs. The receipt on the wire therefore waits for the negotiated verb or the pre-put hook, in both
replay shapes.

§3.4's receipt is the gate and typed-port contract. Delivering it on the wire for update/delete needs
either a pre-put knowledge hook in `spoke-connect` or the negotiated write/delete verbs the ADR
names; both are wire capabilities with their own negotiation and are tracked as follow-up work, not
as a defect of this iteration.

**The pre-read's repair is a wire side effect.** The same pre-read that makes the receipt
unreachable promotes a `reserved` claim to `published` when it serves a head carrying this request's
attribution. A put whose `document_ref` is then refused has therefore already repaired the claim. That
mutation is the pre-read's own (a plain by-id read performs it, as §4 requires), not the write's, and
it cannot be suppressed without hiding the document from every legitimate read. A wire client that
must not touch state before validation needs the same pre-put hook the receipt needs; until then this
is recorded as a known side effect rather than a gate defect.

#### 4. Claims read routing

| claim state | by-id read routes to |
|-------------|---------------------|
| `published` | file store (tombstones included — the claim routes for the document's whole life) |
| `legacy_occupied` | SQLite |
| `reserved` + no head | absent (no read routed to the file store) |
| `reserved` + head exists | **head wins**: serve the document, repair the claim to `published` in I2-repair, then answer |
| absent | SQLite (the row, or not-found) |

The claim read is the first statement of `MindKnowledgePort`'s get path, on the tenant connection the
binding selected, before the wrapped store is called. Recovery direction is head first, claim second,
always in that direction, and a claim is never released while a head exists
(`write-entry-orchestration.md` §5.3).

The list operation is unchanged: it serves the registered collection's SQLite rows, a document is not
a row, and a `published` claim cannot coincide with a live row because a claimed id never holds both.

#### 5. Export

#### 5.1 Shape

Export is a daemon subcommand, not a wire operation: the resolved `responder` has no knowledge
export operation, and adding one would require an authorization rule the ADR does not ask for. The
operator already holds the files, so OS permissions are the authority.

```
mindcore-daemon export --config <path> --tenant <id> --collection <collection> \
                       --entry <id> --version <n> --out <dir>
```

The subcommand opens the tenant's repository **read-only** and writes two files into `--out`:
`document.md` (the blob's exact bytes) and `manifest.json`. It takes no store lock — a read of a bare
repository's immutable objects is safe while the daemon serves — and it runs no recovery, so it never
writes a ref. The read-only open is a new inherent constructor beside `open`
(`crates/mindcore-runtime/src/knowledge/store/mod.rs:415-447`):

```rust
pub fn open_read_only(path: impl AsRef<Path>) -> Result<Self, KnowledgeError>;
```

It is `open` minus `recovery::recover`; the existing `open_raw` stays `pub(crate)` because a serving
caller must recover.

#### 5.2 Manifest

```json
{
  "document": {"collection": "mind_wren", "entry_id": "spec.policy"},
  "version": 3,
  "commit": "5f1c2d9e07ab34c8d61e0b9a7f3c48e2d5107b6a",
  "deleted": false,
  "compiler_version": "canonical-knowledge/2",
  "sections": [
    {"id": "retention", "span": [120, 480],
     "span_digest": "8c1f4e2a9b70d365c14a8e02fd7b93c5",
     "fingerprint": "04d7a1c98e26b53f0a9c1e4d7b28f653"}
  ],
  "attribution": {
    "principal": "p_wren",
    "session": "1733020800000000000-4",
    "request_id": "6b0f0d1e-4a3c-4f6e-9a52-0d7f2c1b8e44",
    "digest": "3f9a1c07d8b2e45f60a1c3d95e7b284f0a6c1d3e9b42f7a8c05d61e2b9f04a37",
    "tool": "knowledge-port",
    "compiler": "canonical-knowledge/2"
  },
  "dependencies": [{"collection": "mind_wren", "entry_id": "spec.escalation", "version": 7}]
}
```

`sections` are the compiled sections of the exported bytes: `span`, `span_digest` and `fingerprint`
come from `Compiler::compile` unchanged (`crates/mindcore-spi/src/knowledge/mod.rs:220-253`; the two
digests are BLAKE3-128 as `crates/mindcore-runtime/src/knowledge/digest.rs:1-8` defines them), so a reader can
prove it holds the bytes the digests name. `attribution` and `dependencies` are
`objects::read_attribution` over the version's commit; a version staged without attribution (the
trait-`stage` path, `write-entry-orchestration.md` §3.3) omits `attribution` rather than inventing
one. The commit id is the content address, so the manifest names no separate blob digest.

`manifest.json` is written with `serde_json::to_vec_pretty` and one trailing newline.

#### 5.3 Refusals and the missing import path

| condition | answer |
|-----------|--------|
| unknown tenant directory | exit 1, `unknown tenant <id>` |
| version outside the document's chain | exit 1, `document <collection>/<entry> has no version <n>` |
| `--out` exists and holds `document.md` or `manifest.json` | exit 1, naming the file; no overwrite |
| `--out` cannot be created | exit 1, naming the path |

No import path exists, and the absence is structural rather than procedural: the only function that
writes a document head is the gate's publish call, the gate's content argument is the caller's
submitted bytes validated by the compiler, and no code reads an export file. The acceptance check
greps for a reader of `manifest.json` and `document.md` and finds none outside tests.

#### 6. Startup activation

Activation is a **startup step**, not a property of opening a handle. `serve::run` warms every
configured tenant directory and runs the activation transaction for each before it binds (`## 1.7`),
which is the activation point compass D5 names. `TenantAuthorities::for_tenant` opens the database and
does **not** activate: a tenant that was never activated therefore answers the gate's step-1 refusal
(`ACTIVATION_REQUIRED`) on every labelled write until a start activates it, and a tenant added to the
configuration at runtime needs a restart (R5, no hot reload). `write-entry-orchestration.md` §6.3
fixes the transaction's contents, not its trigger.

Before the marker exists every labelled write is refused (§3.3), so no document can exist in a tenant
that has not activated, and activation cannot observe a document it would have to decide about. After
activation a seeded `spec.` row keeps being read, written and replayed from SQLite, and a labelled
write under that id is refused at step 1.

## Where it lives

`entry/gate.rs`, `entry/split.rs`, `entry/routing.rs`, `entry/export.rs`, `entry/authority.rs`, `served_knowledge.rs`, `mindcore-sqlite/src/tenants.rs`, `mindcore-daemon/src/serve.rs`. Compass decisions D44–D45 and the ADR `dual-store-knowledge-boundary`.

## Change obligations

A change must keep one head-moving path, keep serving and export on one containment policy, and keep the gate's validation before it opens a tenant. A fixture that cannot fail without the change is not evidence.
