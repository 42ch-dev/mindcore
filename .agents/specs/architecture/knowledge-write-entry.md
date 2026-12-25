# Write entry orchestration — intent, receipt, trailers, dependencies, sweeper

## Scope

The orchestration half of the knowledge write entry: the intent lifecycle, the publication witness, the receipt decider, the write-attribution trailers, the dependency check and its findings, the expiry sweeper, and startup activation. It fixes the order in which the decider reads evidence and the transactions (I1, I1′, I2, I3) the admission half composes.

## Current state

Implemented in `crates/mindcore-runtime/src/spoke/entry/{gate,intent,receipt,deps,sweep,activation}.rs` and `mindcore-sqlite/migrations/{0003_write_entry,0004_publication_witness}.sql`. The receipt answers from a persisted receipt column, the append-only witness, the settled record and the decision ref, with the attribution walk as positive evidence only; a retry cannot erase an earlier attempt's candidate. Every exported document write in `mindcore-runtime` — `write_document` and each import — reaches this gate, so its caller key is the intent's `request_id` and its receipt is this decider's answer (`## 2.7`). A write's head moves go through the gate under the publication fence (`## 2.6`); the two other
places a head can move are the settlement entry (`entry::sweep::settle_tenant`, which takes the same
fence) and the boot warm-before-accept, which opens each tenant's store before the socket is bound.

## Invariants

Plan: `knowledge-write-intent` (iteration `019-knowledge-write-entry`)
Status: implemented
Promoted to: `.agents/specs/architecture/knowledge-write-entry.md`

This spec is the normative rule text for the orchestration half of the write entry. The write path's
step order and refusal semantics come from `2026-11-27-machine-owned-knowledge-writes.md`; this spec
fixes the durable shapes that ADR leaves open. The admission half (tenant selection, wire split,
claims *read* routing, export, startup activation) is `tenant-authority.md`; the schema below is the
one both halves use.

Placement (compass D10; `## 7` below): the state machines, gate, sweeper and export live in
`crates/mindcore-runtime/src/spoke/entry/`; the SQL and the embedded migration live in
`crates/mindcore-sqlite/src/entry.rs` and `crates/mindcore-sqlite/migrations/0003_write_entry.sql`;
commit composition and trailer parsing live in `crates/mindcore-runtime/src/knowledge/store/`. The frozen
`DocumentStore` seam is not revised (compass D2).

#### 1. Write intent record

Every write carries a caller-supplied request id. Before the first staging ref exists, the
orchestrator records the authoritative write intent in the tenant SQLite authority database
(compass D3).

#### 1.1 Request id domain

`(collection, principal_id, request_id)` is the intent key: one logical write belongs to the Mind
whose collection it names, so one principal reuses an id only for the retries of one logical write
**in that Mind**; the same id in two Minds is two independent writes, and two principals use the
same id independently. `collection` is the write's target Mind (`mind:<mind>`), not a tenant column:
the authority database is the tenant. The receipt lookup uses the same key, so a request id recorded
under another Mind is invisible (it answers `unknown`, not a conflict), and another Mind's intent
can never be reclaimed by this Mind's declaration or transfer.

The pre-0017 key was `(principal_id, request_id)`; `migrations/0017_write_intent_mind.sql` promoted
the target collection into the key and backfilled it from each row's first target. A batch decided
under that old key keeps its durable decision (and later its settled record) under the legacy
principal-wide operation id; recovery follows it only when its own record names the asking Mind.

`request_id` is a caller-chosen token of 1 to 128 bytes. The store's batch operation id is the
Mind-scoped id of `## 2.5` (`enc(principal_id)` + `/` + a fixed 32-character digest over
`collection\0request_id`), so the operation id needs no second column and the store's own
`AlreadyExists(operation_id)` guard applies to it unchanged; the request id itself is never a bare
ref component, and two Minds reusing one id compose two different operation ids.

#### 1.2 Table

```sql
-- crates/mindcore-sqlite/migrations/0017_write_intent_mind.sql (superseding 0003's key)
CREATE TABLE write_intents (
    collection       TEXT NOT NULL CHECK (length(collection) > 0),
    principal_id     TEXT NOT NULL CHECK (length(principal_id) > 0),
    request_id       TEXT NOT NULL CHECK (length(request_id) BETWEEN 1 AND 128),
    session_id       TEXT NOT NULL CHECK (length(session_id) > 0),
    request_digest   TEXT NOT NULL
                     CHECK (length(request_digest) = 64
                            AND request_digest NOT GLOB '*[^0-9a-f]*'),
    tool             TEXT NOT NULL CHECK (length(tool) > 0),
    compiler         TEXT NOT NULL CHECK (length(compiler) > 0),
    -- The named targets, input order, one object per document:
    -- [{"collection":"mind_wren","entry_id":"spec.policy"}]
    targets          TEXT NOT NULL
                     CHECK (json_valid(targets) AND json_type(targets) = 'array'
                            AND json_array_length(targets) > 0),
    -- The candidate commits this request staged, one entry per target, written before publish;
    -- the receipt's publication witness (§2.2 row 5). '[]' until step 4b.
    staged_commits     TEXT NOT NULL DEFAULT '[]'
                       CHECK (json_valid(staged_commits) AND json_type(staged_commits) = 'array'),
    -- The declared dependencies, (collection, entry_id, version) ascending; '[]' for none.
    dependencies     TEXT NOT NULL
                     CHECK (json_valid(dependencies) AND json_type(dependencies) = 'array'),
    state            TEXT NOT NULL CHECK (state IN ('staging', 'released', 'settled')),
    -- The live attempt credential of the most recent attempt, and how many attempts ran.
    attempt          TEXT,
    attempt_seq      INTEGER NOT NULL DEFAULT 0 CHECK (attempt_seq >= 0),
    lease_expires_at TEXT NOT NULL,
    -- The terminal receipt, written once by the decider's read repair (`## 2.2` rows 3 and 5).
    receipt          TEXT CHECK (receipt IS NULL OR receipt IN ('committed', 'incomplete')),
    outcomes         TEXT
                     CHECK (outcomes IS NULL
                            OR (json_valid(outcomes) AND json_type(outcomes) = 'array')),
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL,
    PRIMARY KEY (collection, principal_id, request_id),
    CHECK ((attempt IS NULL) = (attempt_seq = 0)),
    CHECK ((state = 'settled') = (receipt IS NOT NULL)),
    CHECK ((receipt IS NULL) = (outcomes IS NULL))
) WITHOUT ROWID;

CREATE INDEX idx_write_intents_lease
    ON write_intents (lease_expires_at)
    WHERE state = 'staging';
```

`targets` holds the full address, not only the id: a document lives in a collection, and the intent
is the record a sweeper or a receipt reads without asking the caller again. A single-document write
carries one target; `json_array_length(targets) > 1` is the related-write discriminator, so the
`publish`/`publish_batch` choice is decidable from the row alone.

**The tenant key is the database file, not a column.** Migration 0003 runs on each tenant's own
authority database (`tenant-authority.md` §1.5), so `write_intents`, `knowledge_claims` and
`knowledge_write_findings` carry no tenant column, no composite key mixes tenants, and a handle that
names one tenant cannot reach another's rows. That is the same shape `knowledge_entries` and
`minds` already have in the single-file store: the file is the boundary.

Ablation: a `write_intent_targets` child table — no read filters by target, the row is read whole by
its primary key, and one JSON column keeps I1 at one insert per table instead of one per target;
kept as JSON for the intent's value-object shape.

`tool` is the calling surface's own name (`"knowledge-port"` for the served face); it is not
caller-supplied. `compiler` is `Compiler::version()` of the compiler instance the gate validated
with (`canonical-knowledge/2` today, `crates/mindcore-runtime/src/knowledge/compiler.rs:26`).

#### 1.3 Request digest

```
request_digest = sha256_hex(jcs(request))          // 64 lowercase hex
```

`request` is the operation request object exactly as it arrived, and the digest is the house
`payload_digest` (`crates/mindcore-runtime/src/spoke/policy.rs:86-120`: RFC 8785 canonical form via
`spoke_operations::jcs_sha256_hex`, no wrapper member, no DTO re-serialization). Reusing that
function keeps one canonicalization for replay detection across the memory and knowledge faces, and
it keeps the endpoint-integer respelling rule (`policy.rs:98-116`) in one place.

Two different payloads therefore never share a digest, and a replayed request id whose bytes differ
is detectable at step 1b without comparing payloads.

#### 1.4 Lifecycle

| state | meaning | set by |
|-------|---------|--------|
| `staging` | admitted; an attempt may or may not exist; the lease bounds the attempt | transaction I1, and I1′ on a retry |
| `released` | no attempt can publish this request; the claim is free | transaction I3 |
| `settled` | the receipt is written; terminal | transaction I2 |

The intent never returns to `staging` from `settled`. `released` returns to `staging` only through a
retry of the same `(collection, principal_id, request_id)` (`## 2.4`), which is exactly the `unknown`
resend the
ADR permits.

#### 2. Receipt state machine

#### 2.1 States

| state | meaning |
|-------|---------|
| `committed` | every target the request names is published |
| `incomplete` | the batch settled with at least one target unpublished; per-document outcomes travel with it |
| `in_flight` | a live attempt holds this request's reservation and can still publish it, or a decided batch has not settled |
| `unknown` | no reservation exists under this principal, no commit matches, and no attempt can still publish — the only state in which a resend is safe |

A target published and then superseded by a later legitimate version stays `published` at its
version and commit, is not offered for retry, and never by itself makes a batch `committed`.

`in_flight` is never an answer for an attempt that can no longer publish: the decider reads the
attempt marker, and a revoked or absent marker removes the state rather than guessing at intent.

The legal set is closed: the stored receipt moves `NULL → committed | incomplete` exactly once and
never moves again, and `in_flight` and `unknown` are derived answers that are never stored. A row
whose receipt is set therefore answers the same state after every restart, which is what AC2's
"restart answers the persisted outcome" asks for.

#### 2.2 The decider

`receipt(authority, store, collection, principal_id, request_id)` reads durable records only, in
this order, and stops at the first answer:

| # | Read | Condition | Answer |
|---|------|-----------|--------|
| 1 | `write_intents` row for `(collection, principal_id, request_id)` | absent | `unknown` |
| 2 | `receipt` column | not NULL | that state, with `outcomes` |
| 3 | store `settled/<op>`, where `op` is the **Mind-scoped** operation id (`## 2.5`); a legacy principal-wide id is followed only when its record or outcomes name this Mind | present | its `state` and outcomes, written into the row (I2-repair), then returned |
| 4 | store `batch/<op>` ref (the same scoped-then-owned-legacy resolution) | present, no settled record | `in_flight` (decided, unsettled) |
| 5 | each target's head, then every candidate commit the intent recorded in `staged_commits`: a candidate that the head equals or descends from is this request's publication | every target resolves this way | `committed` at that commit's version, written into the row (I2-repair), then returned |
| 6 | `write_intents.attempt` plus the store's attempt marker (`stage::state`) | the marker is the live sentinel | `in_flight` |
| 7 | — | otherwise (no marker, or the revoked sentinel) | `unknown` |

Row 5 is why the commit trailers carry the request id (`## 3`): a crash between the head
compare-and-swap and the SQLite update leaves the commit as the only witness, and the commit is
enough. Row 6 is why an expired lease is still `in_flight`: a live marker means the attempt can
stage and publish this request, so the answer is true until a release revokes the marker. Row 7
covers the released intent — nothing was published and nothing can publish, which is exactly the
ADR's `unknown`.

**A repair writes only on durable publication evidence.** Before any I2-repair write, the decider
holds proof that THIS request published the target: the settled record of the request's batch
(`settled/<op>` naming the operation id), or a candidate commit the intent recorded that the head
equals or descends from (§2.2, "The publication witness is staged, then proved by reachability").
An unattributed head is not proof; the witness is. Claim repair through `publish_claim` is invoked
only with that proof in hand — intent membership alone never authorizes treating a published claim
as this request's success, because a released request's target can have been republished by a later
one. Both repairs write the durable receipt (transaction I2, `tenant-authority.md` §2.1) so the next
read answers from the row. A repair never changes a state an earlier read asserted, and a repaired
row answers identically after a restart.

**The read order must not observe a half-settled batch.** Settlement writes `settled/<op>` before it
deletes `batch/<op>`, so a reader that reads `settled` first and then `batch` can miss both. Rows 3 and
4 therefore read in the opposite order from settlement's writes: read `batch/<op>` first; when it is
absent, re-read `settled/<op>` once before answering. A batch that settles inside the window is then
either still decided (`in_flight`) or already settled (its outcome), never `unknown`.

**Presence of a durable record is not ownership.** `settled/<op>` and `batch/<op>` are addresses, not
authorization: two principals that choose the same request id must never read each other's outcome.
`## 2.5` removes the collision by construction — the operation id carries the principal — and the
decider still answers from records it located under its own operation id only.

**The publication witness is staged, then proved by reachability.** A depth cap cannot be evidence
of absence: a published commit that is 65 versions old would otherwise answer `unknown` and invite an
unsafe resend. The witness is therefore recorded *before* it can become true: at step 4b the intent's
`staged_commits` names the candidate commit of every target, written under the attempt that staged it
(a guarded write on `attempt_seq`, so a revoked attempt can never overwrite a newer one), and row 5
answers `committed` when a recorded candidate is the head or an ancestor of the head. Each entry
records `(base, candidate)`: the target's commit when the attempt staged, and the candidate it staged.
`head == base` proves the attempt has not published yet — one ref read, no ancestry walk — which is
what keeps an in-flight poll cheap; `head == candidate` proves publication outright; any other head
makes the ancestry query run exactly once, and a repair persists its answer so the next poll reads
the row. The witness is **append-only**: step 4b inserts `(request, collection, entry_id, base,
candidate)` rows and nothing deletes them, so a retry of the same request — which reuses the request
key and, for a single-document write, adds no `batch/` ref and no settled record — cannot overwrite
the only evidence that an earlier attempt published. A guarded single-column write cannot give that
guarantee: step 4b does not advance `attempt_seq`, so two attempts of one request would race on the
same column and the loser's candidate would be lost. Reachability is a graph query, not a bounded walk, so an arbitrarily deep supersession still
resolves. There is no
secondary history search: a request without a recorded candidate never published through this
gate, so `unknown` is the truthful answer for it — an empty witness is evidence, a bounded search
that runs out of depth is not.

**The answer is the strongest evidence, not the first probe.** A live attempt is not evidence of
non-publication: a publish precedes I2, so a request can be published, unrecorded, and still carry a
live marker. The decider therefore reads in the order of evidence strength and answers from the
strongest fact it finds:

| precedence | fact | answer |
|---|---|---|
| 1 | the row's own `receipt` column | that state (terminal, written once) |
| 2 | `settled/<op>` | its outcome, written into the row (repair) |
| 3 | a `staged_commits` candidate that the target's head equals or descends from | `committed` at that candidate's version, written into the row (repair) |
| 4 | `batch/<op>` | `in_flight` (decided, unsettled) |
| 5 | the attempt marker is the live sentinel | `in_flight` |
| 6 | none of the above | `unknown` |

Rows 3 and 5 of the earlier table collapse into precedences 2–3 and 4–5; the earlier numbering is
retained only as prose shorthand. Settlement writes the settled record before it deletes the decision
ref and revokes the attempt last, so the reads are ordered to respect that: `settled` is read before
the decision ref, and **re-read once after it**, before any terminal answer is persisted. Precedence 3
is a monotone fact — a published candidate stays reachable from every later head — so a live marker
never hides a publication. `unknown` therefore means: no receipt, no settled record, no published
candidate, no decision ref, and no attempt able to publish.

**The monotone facts are read last, and after the marker.** The decider's inputs split in two. The
transient ones — the decision ref's presence under `batch/<op>` and the attempt marker's liveness —
can flip in either direction while the call runs. The monotone ones can only accumulate: a settled
record is written once and never deleted, and a witness candidate is inserted at step 4b, before the
publication it predicts, and never removed. The read sequence therefore runs
row → `batch/<op>` → marker → witness → `settled/<op>` → row, and the invariant it establishes is:

> **`unknown` is answered only from reads taken after the marker read.**

That single ordering rule is what makes the answer safe, and it needs no extra state. Consider the
only interleaving that could publish without leaving a witness visible: a step 4b insert, a publish,
and a revocation. The revocation is what makes the marker read answer "not live"; the insert precedes
the revocation, and the witness is append-only, so a witness read taken *after* the marker read
cannot miss it. A witness read taken before the marker read could, which is why the order is fixed.
The marker and `batch` reads still carry `in_flight` when they see a live attempt or a decision ref,
and a settled record still outranks the witness: a record that names any unpublished target means
`incomplete`, because the record is the decision and the witness is only the publication. A
settlement that lands after the final settled read is answered by the next call, never guessed at now.

The generation is part of that guard. A retry installs its attempt before step 4b, so a row read
that names the previous attempt can be followed by an insert this call never sees; the witness read
would then be empty for a request whose newest attempt is about to publish. The closing reads
therefore end with the row again, and `attempt_seq` must equal the sequence the call started from —
an equal sequence proves that no newer attempt existed at any read the call made, and a different one
answers `in_flight`. The witness read follows the marker read; the row read that closes the call
follows the witness read.

Three consequences are worth stating, because each was reviewed as a defect before the order was
fixed. The witness is not the only positive evidence: when no candidate is recorded — a write that
published before the witness existed, or one whose step 4b never ran — the decider walks the target's
first-parent history for this request's and principal's attribution, at most 64 commits back and
never before the intent was created. That walk is **positive evidence only**: a match answers
`committed`; a miss proves nothing, because a cap or a skewed clock can stop it early, so it never
supports `unknown`. Without it a write whose I2 never ran would answer `unknown` — the resend
authorization — for a publication that landed. And there is no claim-version comparison: the decider
does not consult the claim inventory, because the claim row is written by the gate, which this stage
does not own, and the marker-ordering rule already excludes the interleaving a version comparison
would have covered.

#### 2.3 Outcomes

`outcomes` is a JSON array in target input order:

```json
[{"collection": "mind_wren", "entry_id": "spec.policy", "published": true,
  "version": 3, "commit": "5f1c2d9e07ab34c8d61e0b9a7f3c48e2d5107b6a", "reason": null}]
```

`published: false` carries `version: null`, `commit: null` and `reason` one of `head_moved`,
`not_found`, `ref_busy` — the store's own `UnpublishedReason` vocabulary
(`crates/mindcore-spi/src/knowledge/mod.rs:132-144`). A caller branches on `reason`; it never parses
prose. `in_flight` carries no outcomes; `unknown` carries none.

#### 2.4 Retry

A write whose `(collection, principal_id, request_id)` resolves to `unknown` re-enters the gate under
the same request id. The retry's first step is to make the previous attempt unable to publish, and only then
to re-fence:

- the intent's `attempt` is NULL: no attempt exists, so the retry stages directly (transaction I1′);
- the intent's `attempt` is live: the retry releases it first (`## 5.3`), then stages under a new
  attempt (transaction I1′ sets `attempt`, `attempt_seq + 1`, `lease_expires_at`, `state='staging'`);
- the intent's `attempt` is already revoked: staging proceeds under a new attempt directly.

I1′ is one `UPDATE` guarded by the full intent identity and the observed sequence:
`WHERE collection = ? AND principal_id = ? AND request_id = ? AND state <> 'settled' AND attempt_seq = ?`
(the value the retry read), so a concurrent retry, the sweeper and this retry cannot both advance the
same request. The loser re-reads and re-decides from row 2 of `## 2.2`.

A write whose `(collection, principal_id, request_id)` resolves to `in_flight`, `committed` or
`incomplete`
does not stage: the answer is the receipt (`tenant-authority.md` §3, the put replay branch). An
`in_flight` answer that came from row 4 of `## 2.2` — a decided batch without a settled record — is
settled first: the replay branch runs `entry::sweep::settle_tenant` once — the same fenced entry a
sweeper pass uses (`## 2.6`) — and re-runs the decider, so a caller's own replay completes its batch
instead of waiting for a sweeper pass. The foreground replay waits for the fence; a background pass
that cannot take it skips and leaves the decision for the next pass. It is never settled without the
fence. The decider itself never mutates; the settlement
is the store's, and the receipt write it enables is I2.

#### 2.5 Operation ids

**Strings are bare; only typed values are qualified.** The frozen seam's operation argument is a
string and is therefore read as a bare id in every namespace — that is the 018 contract and it never
changes. A Mind-scoped operation reaches the store only through the provider's own typed method
(`OperationId`), which the gate composes from admission state: the digest covers
`collection\0request_id`, so one caller id in two Minds addresses two refs. One string can therefore
never address two different refs: `batch/<bare>` and `batch/<principal>/<digest>` are reached by
different arguments and different call shapes. A consequence worth stating: `write_lineage` and the
batch decision always agree on which ref a caller means, because both are told the shape rather than
guessing it.

The pre-0017 operation id (the digest over the bare request id) is a read-side alias only: the gate,
the receipt decider and the sweeper follow a decision or settled record under it when its targets or
outcomes name the asking Mind's collection, and a foreground replay settles that owned decision. New
decisions write the scoped id.

#### 2.6 The publication fence

Every Git head move — one `publish`, one `publish_batch`, one settlement roll-forward — runs inside
the gate's publication fence, one `BEGIN IMMEDIATE` on the tenant's authority
(`entry::gate::publish_fence`). The tenant has a single connection, so the transaction that holds it
is the process's one writer. A write waits for it; a background settlement waits briefly and then
leaves its decisions to the next pass rather than queueing behind a writer (below).

Three rules follow, and each one was a defect before it was a rule:

- **Nothing inside the fence acquires the tenant's connection again.** The transaction holds that
  connection's one lease; a lease request made while it is up waits for a connection that cannot
  arrive. A refusal that needs SQL —
  the release (`## 5.3`), the receipt read, the batch's decision read — therefore runs after the
  fence is dropped, so a refused publish still leaves its attempt recoverable instead of wedging
  the tenant for the acquire timeout.
- **The fence covers the head move, not the step.** The outcomes of a publication are read and
  recorded afterwards, and each of those reads acquires its own lease on the same tenant connection
  after the fence is dropped.
- **A settlement takes the fence too.** `settle_pending` moves heads without touching SQLite, so the
  fence is the only thing that orders it against a guarded row write: a served write holds one
  `BEGIN IMMEDIATE` across its guard, reads a head inside it, and commits against that head. The
  retry's own settlement (`## 2.4`) and the sweeper's (`## 5.2` step 1) are one entry,
  `entry::sweep::settle_tenant`, which takes that fence before the roll-forward — so no publish,
  retry or sweep can advance a head between that read and that commit. A held fence is ordinary
  contention, not a fault: the foreground replay waits for it; the sweeper waits
  `SETTLEMENT_FENCE_WAIT`, then answers `Settlement::Busy` and the pass skips **the whole tenant pass** — the release scan needs the same
  connection, so settlement and release both wait for the next tick, and nothing is counted as a
  failure. The sweeper's async half is
  `Sweeper::run_pass`, what `run_once_until` awaits and the daemon's pass task drives; a caller
  may poll it directly.

The fence carries no state: dropping it rolls back, so a settlement that skipped a held fence costs
no write. A fence that cannot be opened at all — as opposed to being held — is the only failure the
fence reports, and the decision still stays `in_flight` for the next pass, never a write that
silently advanced.

Opening a tenant's store runs recovery, which also moves refs. That is the boot path, not a request
path: `serve::run` calls `activate_tenants` (`crates/mindcore-daemon/src/serve.rs`) before the
surface exists and before the socket is bound, and that function opens every configured tenant and
every tenant the authority root already registers through `TenantRepos::for_tenant` — the call that
runs this recovery (`serve.rs:307`, `serve.rs:504-543`). The per-tenant cache then opens each store
once, so recovery has no concurrent guarded write to interleave with: a tenant created after startup
has no decisions to recover, and a tenant that could have one was warmed. A caller that opens a known
tenant's store lazily while it already serves writes is outside this contract.

#### 2.7 The uniform exported receipt

A receipt lookup is not the decider alone. `Mind::document_write_receipt` and
`Mind::knowledge_write_receipt` run the handle's live Mind admission before any intent row is read,
so a revoked or missing grant answers the fixed `NOT_AUTHORIZED` and a plain `Mind::open` handle,
which carries no authenticated frame, answers the same refusal. Only then does the decider run, under
the same `(collection, principal_id, request_id)` key, so a key recorded under another Mind or
another principal is invisible: the lookup answers `unknown`, never a conflict, and discloses neither
the record nor its digest. A caller-supplied digest that disagrees with the stored one is refused
`IDEMPOTENCY_CONFLICT` with `details.reason = "REQUEST_DIGEST_MISMATCH"`.

The ordinary Knowledge put is not a document and does not enter this gate. `Mind::knowledge_put` and
`Mind::knowledge_put_carrier` file their receipts in `memory_receipts` under `knowledge.put` and
`knowledge.put_carrier`, in the same transaction as the live admission, the anchor, carrier and CAS
checks and the store's `write_entry`; `adopt` files under `knowledge.adopt` in the adoption
transaction. Both stores are projected into one `WriteReceipt` / `WriteProvenance` shape at the Native
Shell boundary — the decider's `committed`, `incomplete`, `in_flight` and `unknown`, plus the target
outcomes for a document write and the principal, Mind, operation, artifact ids, revision and
timestamps — so a caller reads the same fields whichever store holds the row. `OUTCOME_UNCERTAIN`
keeps its meaning wherever a settlement is uncertain, and no path retries a receipt on its own.

#### 3. Commit trailers

#### 3.1 Keys

Every candidate commit composed by the gate carries, after the three `Document-*` trailers:

```
Write-Principal: <admitted principal id>
Write-Session: <host session id>
Write-Request: <request id>
Write-Digest: <64 lowercase hex>
Write-Tool: <calling surface name>
Write-Compiler: <compiler version>
Write-Dependencies: <enc(collection)>/<enc(entry_id)>@<version>[,<triple>]
```

`Write-Dependencies` is present only when the intent declares at least one dependency; its triples
are in the intent's canonical order (`## 4.1`). `enc` is the store's existing injective ref encoder
(`crates/mindcore-runtime/src/knowledge/store/refs.rs:42-62`): `a-z`, `0-9`, `-` and `_` verbatim, every other
byte as `%XX`. `,` and `@` are not verbatim, so both separators are unambiguous.

#### 3.2 Value grammar

| key | value |
|-----|-------|
| `Write-Principal`, `Write-Session`, `Write-Request`, `Write-Tool`, `Write-Compiler` | UTF-8, 1–256 bytes, no CR, LF or NUL, no leading or trailing space |
| `Write-Digest` | exactly 64 lowercase hex digits |
| `Write-Dependencies` | the encoded triple list above, 1–4096 bytes |

A value outside its grammar refuses the write at step 1 with
`INVALID_INPUT {reason: "ATTRIBUTION_UNENCODABLE"}` before anything is staged; a host-derived value
is in grammar by construction, so the refusal names a deployment fault rather than caller input.

#### 3.3 Composition and reading

`objects::write_document` (`store/objects.rs:136-178`) composes the message: the subject line
`mindcore document v<n>`, a blank line, then the trailers in the order above. The store owns the
composition, so a caller-supplied trailer string never reaches the commit.

The attribution reaches the store through a concrete-provider entry point, not through the frozen
seam (compass D9):

```rust
// crates/mindcore-runtime/src/knowledge/store/mod.rs, inherent on GitDocumentStore
pub async fn stage_attributed(
    &self,
    request: StageRequest<'_>,
    attribution: &store::Attribution,
) -> Result<StagedCandidate, KnowledgeError>;
```

`Attribution` (`store/objects.rs`) holds the six scalars and the dependency list;
`DocumentStore::stage` delegates with `Attribution::none()`, which composes no `Write-*` line. This
follows the pattern the provider already uses for concerns the seam deliberately omits — `open`,
`settle_pending`, `heads` and `settled_outcome` are inherent methods on the same type
(`store/mod.rs:415-476`) — and keeps `StageRequest` byte-identical to its 017 shape
(`crates/mindcore-spi/src/knowledge/mod.rs:91-99`).

`objects::read_attribution(commit)` reads the six scalars and the dependency list back. It refuses a
commit carrying a partial set (`ProviderFailed`), and it accepts a commit with none (the
trait-`stage` path), so the two readers stay separable: `read_trailers` proves a document commit,
`read_attribution` proves an *attributed* one.

#### 3.4 Non-collision and round-trip

- The three existing keys are `Document-Version: `, `Document-State: ` and `Document-Address: `
  (`store/objects.rs:33-40`). `Write-*` shares no prefix with any of them, so no value can be read
  as another key.
- `trailers_of` (`store/objects.rs:311-354`) strips the three exact `Document-*` prefixes, ignores
  every other line, and requires all three; an added trailer line therefore changes no existing
  parse and cannot make a document commit read as a record commit.
- `publish` compares only `Document-Version` and `Document-Address` against the staged record
  (`store/publish.rs:24-110`, `store/batch.rs:279-290`), so an attributed candidate satisfies the
  existing staged-record binding unchanged.
- `new_commit_as` writes the message bytes verbatim and `message_raw` returns them
  (`store/objects.rs:161-176`, `store/objects.rs:303-308`); with CR, LF and NUL excluded from every
  value the line set round-trips byte-exactly, which the `Document-Address` binding already
  demonstrates in fixtures (`store/batch.rs:1642-1643`).

#### 3.5 The caller proof

The ADR's "caller proof" is the host-attested tuple: `Write-Principal`, `Write-Session` and
`Write-Request`/`Write-Digest` are written from the host's own admission state, and the gate composes
the message, so a client cannot state any of them. The intent row holds the same tuple, and the
commit and the row agree on it.

Ablation: a cryptographic signature over the tuple is not built — no consumer verifies one, and
unforgeability by the client is already carried by host composition. Kept for the ADR's attribution
clause; upgrade when a third party must verify attribution without holding the host's key.

#### 4. Dependency declaration and the post-staging check

#### 4.1 Declaration

The writer names the versions it read, as `(collection, entry_id, version)` triples:

- wire: `entry.extensions.mindcore.dependencies`, an array of
  `{"collection": string, "entry_id": string, "version": integer >= 1}`, at most 64 entries
  (`tenant-authority.md` §3 fixes the extension namespace).
- storage: `write_intents.dependencies`, canonical JSON — entries sorted by
  `(collection, entry_id)`, members in the order `collection`, `entry_id`, `version`, no whitespace.
  The value is rebuilt from the parsed request, never copied from the request bytes.
- refusal set at step 1: two declarations of one document — the same `(collection, entry_id)` at any
  version — (`INVALID_INPUT {reason: "DEPENDENCY_DUPLICATE"}`), a triple naming one of the write's own
  targets (`DEPENDENCY_SELF`), a version below 1 or a malformed member (`INVALID_INPUT`). One
  document has one head, so §4.2 could never satisfy two declared versions of it; refusing the
  declaration is what keeps the parser and the check agreeing.
- the same triples ride the commit as `Write-Dependencies` (`## 3.1`), so a commit states what its
  publication was checked against.

#### 4.2 Check, between staging and the decision point

`gate::check_dependencies(store, intent)` runs once, after the last `stage` call returns and before
`publish`/`publish_batch`:

1. read each named dependency's head through `DocumentStore::head`;
2. compare `head.version` (absent head = version 0) with the declared version;
3. on any mismatch: `store.discard(attempt)` (revocation marker, then the staging set), then refuse
   `INVALID_INPUT {reason: "DEPENDENCY_MOVED"}` with details
   `{"moved": [{"collection", "entry_id", "declared_version", "observed_version"}]}` naming every
   mismatch in declaration order. Nothing publishes; the claim releases in transaction I3.

The check is the exact boundary between refusal and detection: a dependency that moves after it is
not prevented.

#### 4.3 After publication

Immediately after the publish returns (single document) or after settlement completes (related set),
the gate re-reads the same heads **before** I2 opens (`deps::observe_dependency_moves`) and hands
the moved set to I2 as data. One I2 write path exists: the transaction that moves the intent to
`settled` also writes one finding per published document (`Settlement` → `insert_finding_row`); a
repair that loses that guarded transition writes no finding. The write stands; a repeated
post-check of the same write inserts nothing because the key is
`(principal_id, request_id, document_collection, document_entry_id)`.

```sql
CREATE TABLE knowledge_write_findings (
    principal_id        TEXT NOT NULL CHECK (length(principal_id) > 0),
    request_id          TEXT NOT NULL,
    document_collection TEXT NOT NULL CHECK (length(document_collection) > 0),
    document_entry_id   TEXT NOT NULL CHECK (length(document_entry_id) > 0),
    document_version    INTEGER NOT NULL CHECK (document_version >= 1),
    document_commit     TEXT NOT NULL CHECK (length(document_commit) = 40),
    -- [{"collection","entry_id","declared_version","observed_version"}]
    moves               TEXT NOT NULL
                        CHECK (json_valid(moves) AND json_type(moves) = 'array'
                               AND json_array_length(moves) > 0),
    created_at          TEXT NOT NULL,
    -- The principal is part of the key: two principals may choose one request id, and each
    -- publication's finding is its own record (§1.1, D30).
    PRIMARY KEY (principal_id, request_id, document_collection, document_entry_id)
) WITHOUT ROWID;

CREATE INDEX idx_knowledge_write_findings_document
    ON knowledge_write_findings (document_collection, document_entry_id);
```

The primary key makes the write idempotent; a repeated post-check inserts nothing. The projection
stage (S5) consumes the rows; this iteration only records them.

#### 4.4 The dependency set never enters the seam

`StageRequest` gains no dependency member (compass D2, `## 7`): enforcement is orchestrator-side, and
the declared set reaches the commit as a trailer instead of as a stage parameter.

#### 5. Sweeper

The daemon sweeper owns attempt lease expiry (seam gap G4; the clock never enters the seam).

#### 5.1 Shape

```rust
// crates/mindcore-runtime/src/spoke/entry/sweep.rs
pub struct Sweeper {
    tenants: Arc<TenantAuthorities>,   // mindcore-sqlite: one owned connection per tenant
    repos: Arc<TenantRepos>,           // mindcore_runtime::spoke::entry: one GitDocumentStore per tenant
    ttl: Duration,                     // 600 s
    pass_budget: usize,                // 64 intents
}

pub struct SweepReport {
    pub settled: Vec<String>,          // operation ids settled this pass
    pub released: Vec<String>,         // request ids released this pass
    pub skipped: Vec<String>,          // request ids whose attempt a decided batch owns
    pub failures: usize,               // per-tenant refusals this pass; each is logged with its tenant
}

impl Sweeper { pub fn run_once(&self) -> Result<SweepReport, SpokeReject>; }
```

`ttl` and `pass_budget` are constructor parameters with the values above supplied by the daemon; no
config key exists, because both are availability knobs and the retry path (`## 2.4`) already releases
an expired attempt without a sweeper.

#### 5.2 One pass

For each opened tenant, in path order:

1. `GitDocumentStore::settle_pending()` under the publication fence (`## 2.6`) — every decided batch
   without a settled record rolls forward under the store's own exactly-once settlement
   (`store/recovery.rs`); the returned operation ids are the pass's `settled`.
2. Select at most `pass_budget` rows:
   `SELECT collection, principal_id, request_id, attempt FROM write_intents WHERE state='staging' AND lease_expires_at <= ?1 ORDER BY lease_expires_at, collection, principal_id, request_id LIMIT ?2`.
3. For each row: release it (`## 5.3`) unless its attempt is the attempt a decided batch owns, in
   which case `discard` answers `InvalidDocument("attempt decided a batch")`, the row is skipped
   (step 1 settles it on a later pass) and its request id lands in `skipped`.

The row limit is the per-pass work budget; the `ORDER BY` is total, so every pass makes progress and
no row starves. A `failures` entry is one tenant-level refusal; the pass continues with the next
tenant, and the daemon logs one line per failure with the tenant and the refusal.

**Ownership is re-read inside the attempt fence, and its cost is accepted.** A settlement re-lists
the tenant's live `batch/` namespace under its attempt fence and scans the listing for peers. That
listing is what makes ownership authoritative — a pass-start snapshot cannot be trusted, and the
listing must not be replaced by an index whose writes would have to be ordered against the decision
itself. The cost is therefore linear in the tenant's decided-but-unsettled set per settlement; the
measurement that decides whether it needs a different shape is the delivery record's catch-up and
settlement-cost bucket (S12), not a guess made here. A settlement index is out of scope for this
iteration and is captured as work, not implemented.

#### 5.3 Release, exact order and crash windows

Release is the ADR's order and is the same code the retry path calls:

| # | Effect | Crash after this step |
|---|--------|-----------------------|
| R1 | `store.discard(attempt)`: rewrite `attempts/<a>` live→revoked (`MustExistAndMatch(live)`), or create it revoked when the attempt never reached `begin_attempt` | attempt revoked, staging refs still present, intent `staging`, claim reserved. A retry proceeds — the marker already reads revoked. |
| R2 | staging refs deleted: `discard` does it on the live→revoked path, and `store.discard_staging(attempt)` does it on every later pass (idempotent, an empty set is success) | as R1; a later sweep pass re-runs R2 alone and then R3 |
| R3 | transaction I3: `UPDATE write_intents SET state='released'` guarded by `collection=? AND principal_id=? AND request_id=? AND state='staging' AND attempt_seq=?`; per target `DELETE FROM knowledge_claims WHERE state='reserved' AND principal_id=? AND request_id=? AND collection=? AND entry_id=?` (the reservation owner's principal and request, plus the target) | intent released, claim gone; nothing else to do |

R3 deletes a claim only after checking that the target has **no head** — not merely that the claim
reads `reserved`. A reservation left behind by a crash between a published compare-and-swap and its
I2 repair is `reserved` while the head exists; deleting it would strand the document, and the next
receipt would answer `INTERNAL_ERROR` instead of the truth. So R3 reads each target's head first: a
head exists → repair the claim to `published` (the same `publish_claim` the decider uses) and delete
nothing; no head → delete the reservation under the guards below. A head first, a claim second,
always in that direction, and a claim is never released while a head exists. No head can appear between the delete and the next write of that id, because a publish
requires a live attempt, and R1 already revoked this request's attempt while another request's
create is refused by the reservation.

**Collection is not revocation.** 018's `discard` is terminal on an already-revoked marker, so a pass
that crashes between R1 and R2 cannot repeat `discard`; the store therefore exposes
`discard_staging(attempt)` — delete the staging refs of an attempt whose marker is revoked
(idempotent, success on an empty set). The sweeper calls it on every pass whose intent is `staging`
with a revoked or absent marker, before R3, so an interrupted R2 is collected in-process rather than
waiting for a store reopen.

R1 with a NULL attempt (a crash between I1 and `begin_attempt`) creates no ref: `store.discard` is
not called, and R3 alone releases the row.

**A pass must not be starved or aborted by its own work.** Three rules make a pass useful:
one tenant's open or sweep failure is reported and the pass continues with the next tenant (it is
never an abort); a record skipped as busy (`RefBusy`, a decision that appeared after the batch read)
does not consume the per-tenant budget and is retried on the next pass; and a `discard` refusal
caused by a decision landing after the batch read is classified as skipped, not as failure — a
retried `has_batch` decides which.

#### 5.4 Daemon integration

The daemon has one supervisor loop and no periodic task today: `serve::run` waits on `accept()` and
two signal streams (`crates/mindcore-daemon/src/serve.rs:311-330`), and `accept` selects over the
listener and a `JoinSet` (`serve.rs:671-706`). The sweeper is one task:

- started in `serve::run` after `prepare()` returns and before `accept()` starts, so a started
  daemon sweeps;
- `tokio::time::interval(Duration::from_secs(30))` with `MissedTickBehavior::Delay`; each tick spawns
  one pass task, the pass hands its synchronous settlement to the host's blocking service, and the
  task awaits that pass before the next tick, so two passes never overlap and no executor thread is
  parked for filesystem work;
- stopped through a `tokio::sync::watch::Sender<bool>` held by `run` and signalled in the shutdown
  branch, and `run` awaits the task's `JoinHandle` **before** the store's connection is closed and
  before `drain_sessions`, so no pass holds the connection while it closes;
- logging: one line per pass with the report's counts, and one line per failure with the tenant and
  refusal.

#### 5.5 Observability

`GitDocumentStore::pending_batches()` — new inherent method beside `settle_pending` — answers the
operation ids that own a `batch/<op>` ref with no `settled/<op>` record. That set is the
decided-but-unsettled set the ADR makes observable, and the acceptance check reads it directly.

#### 6. Claim inventory and activation schema

#### 6.1 Table

```sql
CREATE TABLE knowledge_claims (
    collection   TEXT NOT NULL CHECK (length(collection) > 0),
    entry_id     TEXT NOT NULL CHECK (length(entry_id) > 0),
    state        TEXT NOT NULL CHECK (state IN ('reserved', 'published', 'legacy_occupied')),
    -- The reservation's owner; NULL in every other state.
    principal_id TEXT,
    request_id   TEXT,
    created_at   TEXT NOT NULL,
    updated_at   TEXT NOT NULL,
    PRIMARY KEY (collection, entry_id),
    CHECK ((state = 'reserved') = (principal_id IS NOT NULL AND request_id IS NOT NULL))
) WITHOUT ROWID;

CREATE INDEX idx_knowledge_claims_reserved
    ON knowledge_claims (principal_id, request_id)
    WHERE state = 'reserved';
```

| state | meaning | reached by |
|-------|---------|-----------|
| `reserved` | an attempt holds the id; no published document exists | I1 / I1′ |
| `published` | a file-store document owns it, live or tombstoned | I2 (and the I2 repair) |
| `legacy_occupied` | an existing SQLite row owns it | activation only |
| absent | unclaimed | I3 (release) only |

#### 6.2 Transitions, with the transaction each commits in

| transition | trigger | git effect first | SQLite transaction |
|------------|---------|------------------|--------------------|
| absent → `reserved` | step 1b | none | I1: insert intent + one claim per target |
| `reserved` → `reserved` (next attempt) | retry after release | `discard` of the previous attempt | I1′: guarded `UPDATE`, claim stays reserved under the same request |
| `reserved` → `published` | the head moved | head compare-and-swap / settlement | I2: claim update + intent `settled` + receipt + outcomes |
| `reserved` → absent | release | `discard` (R1, R2) | I3 |
| `reserved` → `published` (repair) | a by-id read or a receipt repair finds a head | none | I2-repair: claim update only |
| `legacy_occupied` → anything | never | none | none |
| `published` → anything | never | none | none |

Crash windows: a crash between the head compare-and-swap and I2 leaves `reserved` with a head, which
the by-id read repairs (`tenant-authority.md` §4) and the receipt repairs (`## 2.2` row 5); a crash
between R1 and I3 leaves `reserved` with a revoked attempt and no head, which I3 or the next release
pass completes and which the read routes as absent.

`legacy_occupied` is written once and never leaves the table: un-reserving would let a document
shadow a live citation, which the ADR forbids.

A claim also decides the one row exception under the reserved prefix: while it is `published`,
`write_entry` admits the document's own metadata row (entry type `spec`) — the disclosure record
review admission reads, written by `entry::review::write_document_metadata` — and `legacy_occupied`
keeps admitting the seeded row (`tenant-authority.md` §3.3). The row writes no claim and no head: every transition above, and the
gate's sole authorship of head moves, are unchanged.

#### 6.3 Activation

One transaction, idempotent, per tenant:

1. read `memory_provider_meta` for the key `knowledge.activation`; a present row ends the transaction
   with no effect;
2. `INSERT INTO knowledge_claims (collection, entry_id, state, principal_id, request_id, created_at, updated_at) SELECT collection, entry_id, 'legacy_occupied', NULL, NULL, ?1, ?1 FROM knowledge_entries WHERE entry_id LIKE 'spec.%' ON CONFLICT (collection, entry_id) DO NOTHING`;
3. `INSERT INTO memory_provider_meta (key, value, updated_at) VALUES ('knowledge.activation', 'active', ?1)`.

The marker reuses the provider-owned scalar metadata table
(`migrations/0001_init.sql:302-307`) instead of adding a one-row table. Steps 1 and 3 run inside one
`BEGIN IMMEDIATE`, so two processes cannot both activate: the single writer serializes them and the
second reads the marker. Before the marker exists every document write is refused
(`tenant-authority.md` §3) and every prefixed id stays a dynamic row.

Ablation: a dedicated `knowledge_activation` table — no requirement reads a second column, and the
provider metadata table exists for exactly one provider-owned scalar per key; the marker is one such
key.

`ON CONFLICT DO NOTHING` makes a re-run harmless without hiding a real conflict: before activation no
claim exists for a `spec.` id, so nothing is skipped in practice, and after activation step 1
returns first.

#### 7. Purity and placement

#### 7.1 Placement

| unit | crate / module | holds |
|------|----------------|-------|
| gate, intent, receipt, claims, dependencies, release, sweeper, activation, export | `crates/mindcore-runtime/src/spoke/entry/` | the state machines and the seven-step driver |
| intent/claim/finding SQL, per-tenant connections, migration | `crates/mindcore-sqlite/src/entry.rs`, `src/tenants.rs`, `migrations/0003_write_entry.sql` | statements over the tenant authority, one `sqlx::Transaction` per rule above |
| attribution, trailer keys, `stage_attributed`, `pending_batches` | `crates/mindcore-runtime/src/knowledge/store/` | commit composition and trailer reading |

Why not the `knowledge` module: it is a dependency-light provider (the `knowledge` feature in
`crates/mindcore-runtime/Cargo.toml` enables only `async-trait`, `blake3`, `gix`, `pulldown-cmark`,
`serde` and `serde_json` beside the non-optional `mindcore-spi`), and the write entry needs a SQLite
connection and a wall clock. Adding them would put two clock owners in the module whose purity note
exists to keep the clock out of the compile path. Why not a new crate: the protocol adapter is the
ADR-designated owner of replay and compare-and-swap rules
(`2026-11-20-storage-ir-layering.md:18`), the request digest already lives there
(`crates/mindcore-runtime/src/spoke/policy.rs:86-120`), the receipt shape already lives there
(`crates/mindcore-runtime/src/spoke/content.rs:1579-1640`), and no consumer outside the daemon and the
knowledge face exists. Ablation: an extracted `knowledge-entry` crate would separate the gate from the
digest and receipt machinery it shares with the adapter while adding one Cargo boundary, one
workspace member and one public surface for the same two consumers.

#### 7.2 The purity list is unchanged

The compile/validate domain is the six modules named at `crates/mindcore-runtime/src/knowledge/mod.rs:11-24`
— `compiler`, `grammar`, `metadata`, `digest`, `validator`, `lineage` — and the check is a scan of
those six files for `gix`, `serde_json`, `std::time`, `std::net` and a randomness source. This
iteration edits `store/objects.rs`, `store/mod.rs` and `store/stage.rs`, which are outside that list
and already read the clock (`store/objects.rs:150-154`). No dependency is added to the `knowledge`
module, so the scan's premise is unchanged.

The gate never reaches the compile path's inputs by a second route: it calls `Compiler::compile` and
`validator`, reads the clock itself, and lives in the `spoke` module, which the `knowledge` module
does not depend on, so no store or entry symbol can become a compile input.

#### 7.3 What the gate owns

| concern | owner | not owned by |
|---------|-------|--------------|
| attempt/staging/publish/settlement refs | `GitDocumentStore` | the gate |
| receipt, intent, claim, finding rows | the gate (SQL in `mindcore-sqlite`) | the store |
| lease expiry and release ordering | the gate's `Sweeper` and retry path | the store (no clock in the seam) |
| validation rules | `CanonicalCompiler` + `validator` | the gate |
| tenant selection | admission (`tenant-authority.md` §1) | the gate |

## Where it lives

`entry/gate.rs`, `entry/intent.rs`, `entry/receipt.rs`, `entry/deps.rs`, `entry/sweep.rs`, `entry/activation.rs`, `mindcore-sqlite/src/entry.rs`, migrations 0003 and 0004. Compass decisions D19–D43 record the tradeoffs; the ADRs `machine-owned-knowledge-writes` and `per-document-versioning` carry the constraints.

## Change obligations

- Any new path that moves a document head must take the publication fence (`## 2.6`), and nothing inside
  that fence may acquire the tenant's connection again: the tenant owns one connection and the fence transaction is its
  holder.
- Any change to the decider's read order or to a transaction must keep `unknown` unreachable for a landed write (D39, D43), keep the witness append-only (D40), and carry a fixture that fails when the rule is reverted. Test counts must not decrease.
- The publication fence (`## 2.6`) and a guarded row write's transaction are one lock on the tenant's
  authority: keep them on one tenant database, or the head-at-commit rule of the re-anchor
  (`knowledge-derived-views.md` §4.1.1) is lost.
- The scoped put has one boundary, `put_scoped_knowledge_entry_guarded` (`serving-seam.md`): the
  configured store owns the transaction, runs the row write and its rules, and calls the caller's
  object-safe guard before and after the write. The ordinary put is the same method with `NoGuard`,
  so there is no ordinary-only implementation and no second writer. A flow that must record rows
  beside a write passes a guard; it does not open its own transaction over the store. Any such flow
  refuses rather than committing a partial write, so a caller's claim, row and records land together
  or not at all.
- A change to how an exported write is keyed, digests its request, replays or conflicts, or projects
  its receipt across both stores updates `## 2.7` in the same change.
