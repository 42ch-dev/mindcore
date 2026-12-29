# Data: store schema and migration policy

## Scope

The SQLite schema a host gets from `MindStore::open`. The page states the schema the embedded migration set produces — the published files plus any file appended since the last release — and how a database written by an earlier set reaches it; which files are published is `tooling/migrations/migrations.lock.json` at the latest release tag — the working tree's lock may also carry files that no release tag has published — and the upgrade rules are `docs/storage-compatibility.md`. It does not define protocol semantics (those live with the adapter and repository) or persistence for remote faces.

## Current state

`crates/mindcore-sqlite/migrations/` holds the appended SQL files tracked in
`tooling/migrations/migrations.lock.json`, applied in order (`0001_init.sql` onward). `0001_init.sql`
and `0002_minds.sql` together create:

- the fourteen protocol memory tables — `memory_spaces`, `memory_subjects`, `memory_grants`, `memory_candidates`, `memory_records`, `memory_receipts`, `memory_journal`, `memory_profiles`, `memory_reflections`, `memory_provider_meta`, `memory_exports`, `memory_export_chunks`, `memory_imports`, `memory_import_chunks` — with the column names, types, `CHECK` clauses, `WITHOUT ROWID` declarations and indexes that `SqliteMemoryRepository` and the transfer module decode;
- the four transfer-plane tables. `memory_exports` is one committed export: `export_id` primary key, `space_id`, `requester_principal_id`, nullable `subject_id` (`NULL` for a whole-space export) and `selection_json` (the canonical `ReadSelection`, with `CHECK (selection_json IS NULL OR subject_id IS NOT NULL)`, so a selection without a subject is unreachable), `include_tombstoned IN (0, 1)` for the admin recheck a later page read performs, a 64-character `bundle_digest`, `chunk_count >= 1`, and `created_at`/`expires_at` fixed at creation and never reset by a replay or a page read, plus `state IN ('live', 'expired')` — the persisted expiry decision a reclaim writes, so a page read answers `EXPORT_EXPIRED` from the row rather than from a clock that may have rolled back. It stores metadata only: no whole-bundle blob is duplicated. `memory_export_chunks` stores each complete immutable wire chunk keyed `(export_id, ordinal)` with `ordinal >= 0` and a non-empty `payload`; ordinal zero carries the header. An `(expires_at)` index drives the export expiry decision: every successful transfer write of a space marks that space's expired exports `expired` and releases their chunks, while the header stays so a later read still answers `EXPORT_EXPIRED`. `memory_imports` is the single live staging row per source export: `import_id` primary key, target `space_id`, `requester_principal_id`, `source_export_id`, the `bundle_digest` and `expected_count` fixed by ordinal zero, the durable `next_ordinal` (`BETWEEN 0 AND expected_count`), `conflict_policy IN ('fail', 'rename_subject')`, `adopt_grants_json`, `reference_translations_json` (ordinal zero's translation pairs, applied to transferred content at staging), `state IN ('staging', 'staged', 'activated', 'discarded', 'expired')`, the translated `staged_payload_json`/`staged_report_json` frozen by final verification, `provenance_json`, `created_at`/`expires_at` and `activated_at`, with `CHECK ((state = 'activated') = (activated_at IS NOT NULL))` and `CHECK (state NOT IN ('staged', 'activated') OR next_ordinal = expected_count)`. A unique partial index on `(space_id, requester_principal_id, source_export_id) WHERE state IN ('staging', 'staged')` makes the tail-chunk lookup single-valued — the wire tail carries no import id — and holds one live import per source export across both non-terminal states, so a second idempotency key cannot open a second import that would activate the same export twice. An `(expires_at)` index drives the expiry decision: every successful transfer write of a space reclaims that space's expired rows to the content-free `expired` state and releases their payload and chunks, so a later stage of the same source export starts a fresh sequence. `memory_import_chunks` keys each accepted inbound chunk by `(import_id, ordinal)`; final verification consumes and removes them, and activation applies the frozen `staged_payload_json` instead of re-reading them. No foreign key joins the four tables to each other or to the older ones: the composite primary keys already carry the association, matching the rest of the protocol schema, and chunk-row immutability is write discipline rather than a trigger because the host-only `immutable_*` triggers stay out of this set;
- `knowledge_entries` then `cognition_records`, two tables that reference each other: the entry's composite foreign key from `cognition_head_seq` points at the record primary key, and each record points back at its entry. Neither orders the other, and `knowledge_entries` is created first, so its cross-reference is a forward reference SQLite accepts without resolving at creation time. `knowledge_entries.superseded_by TEXT` is the nullable liveness marker: its composite foreign key `(collection, superseded_by)` references the entry primary key, so a marker can only name an entry of the same collection, and no cascade removes a successor. Its `NULL` means current; an ordinary payload write never sets or clears it. `knowledge_entries.history_floor_revision INTEGER NOT NULL DEFAULT 1 CHECK (typeof(history_floor_revision) = 'integer' AND history_floor_revision >= 1)` is the first revision above the newest deleted preimage — the earliest revision the entry can still answer: explicit pruning advances it, and every new row starts at `1`, so "nothing pruned" needs no back-fill. `cognition_records.append_prior_shape` is `NULL` for a record a full-entry put committed and, for a dedicated append, classifies what that append replaced: `0` the module kept `records`, `1` the module was absent, `2` the module existed without `records`. A partial index, `idx_knowledge_entries_live` on `(collection, entry_id) WHERE superseded_by IS NULL`, serves the live listing: the collection's current rows are read in `entry_id` order from the index alone, so retired rows are never scanned for that page;
- `knowledge_entry_revisions`, the preimage of every revision a full-entry update displaces: one row per `(collection, entry_id, revision)` holding the replaced payload, its cognition head and the instant that state was written (`recorded_at` copies the replaced row's `updated_at`, not the instant it was displaced). A `BEFORE UPDATE OF revision` trigger on `knowledge_entries` — `knowledge_entries_capture_revision` — inserts it, and skips only a dedicated cognition append — the head advanced by exactly one and the record now indexed by it carries a non-null `append_prior_shape`. A full put, even one whose head advances by one, saves its preimage. There is no conflict suppression: a replayed revision assignment surfaces as a constraint failure instead of overwriting history. The parent key is non-cascading, so an entry holding history is never deleted out from under it; an explicit `prune_history` deletes the checkpoints below the kept window and advances the entry's `history_floor_revision`, and nothing else removes a row;
- `history_dedup`, the served history's prune dedup record: one row per retry identity, `namespace TEXT NOT NULL` (the admitted Mind's registered collection, resolved per call from the retry key), `key TEXT NOT NULL` (Connect's retry key), `principal TEXT NOT NULL` (the requester the key names), `payload_digest` and `outcome_json`, with `PRIMARY KEY (namespace, key)`, `CHECK ((payload_digest IS NULL) = (outcome_json IS NULL))` and `WITHOUT ROWID`. The namespace is a column rather than a prefix inside `key`: a collection name is arbitrary, so no separator makes a framed string unambiguous, and the capacity count needs an exact namespace equality instead of a prefix range. The column holds a collection, not a Mind: the store takes no namespace at construction, and `SqliteHistoryDedupStore`'s `namespace_of` reads the retry key's effective-scope `scope_id` — the Mind — and resolves that Mind's registered collection through `registered_collection` on every `lookup` and `record`, so a Mind created after assembly is deduplicated from its first prune. `principal` makes the quota per caller: it is not derivable from `key` in SQL, so `lookup` and `record` store it from the retry identity's third member, and every key that does not parse — unparsable, truncated, a non-string member — is charged to one shared `unknown` bucket instead, so such keys cannot mint fresh quotas. A key that names no Mind, or a Mind with no registry row, resolves no namespace and claims no row, so its prune never runs. A row inserted with both payload columns `NULL` is a claim; `record` fills both in one upsert, so a second record for a key replaces the first. Nothing orders or expires rows and the table carries no timestamp column — no clock is read and nothing deletes — but each `(namespace, principal)` pair is capped at 4096 rows: a claim past the bound inserts nothing, so a fresh key answers `RECEIPT_EXPIRED` and `record` grows no quota beyond it. The bound is per principal inside the collection's namespace, so every Mind registered to one collection shares that collection's namespaces while each caller holds its own quota. `idx_history_dedup_principal` on `(namespace, principal)` serves both quota counts — the claim gate and `record`'s guard — as a covering-index seek: the primary key is `(namespace, key)`, so without it the count would seek the namespace and filter `principal` over every key the collection holds.
- `memory_embedding_vectors`, keyed `(record_id, identity_hash)` with the record revision, dimension and little-endian `f32` bytes, plus the identity index.
- `minds`, the Mind registry, created by `0002_minds.sql` — one row per Mind, keyed by `space_id`, because a Mind is one memory space and the row's key is the space's id; `knowledge_collection` and `carrier_entry_id`, each `TEXT NOT NULL CHECK (length(..) > 0)`; `WITHOUT ROWID`; two foreign keys that do not cascade, `space_id` to `memory_spaces(space_id)` and `(knowledge_collection, carrier_entry_id)` to `knowledge_entries(collection, entry_id)`; no column for what the space row already states (display name, status, creation time); no index on the listing path, because the read that lists Minds filters `memory_grants` by principal and joins `minds` on its primary key; `idx_memory_grants_principal_space` is available for the grant lookup, and `0008` adds `idx_minds_carrier (knowledge_collection, carrier_entry_id)` for the carrier-registration guard every entry write consults.

Later files add, in order: the write entry's durable records (`0003_write_entry.sql`,
`0004_publication_witness.sql`), the projection's disposable rows (`0005_projection.sql`), the
derived views and review state (`0006_derived_views.sql`), the durable refresh obligations
(`0007_refresh_pending.sql`), and (`0008_revocation_and_supersedes.sql`) the revocation marker
`knowledge_entries.revoked_at TEXT`, the rebuilt partial live index, the store-level `knowledge_rev`
counter and the `supersedes_index` table. `revoked_at` is storage-owned and names no successor, so
it carries no foreign key: with `superseded_by` it forms the live predicate
`superseded_by IS NULL AND revoked_at IS NULL`, and the partial live index is rebuilt on that wider
predicate. `knowledge_rev` is one checked row (`id = 1`, `rev >= 0`) holding a monotonic counter
that an `AFTER INSERT` and an `AFTER UPDATE OF revision` trigger advance, so a watermark taken
before a revocation cannot reproduce after it. It is initialized to `COUNT(*)` of the entries the
authority already holds — it is a store-level change counter, not an entry revision, so
`MAX(revision)` would conflate the two scales — and every later insert or revision-changing update
adds one. `supersedes_index` is derived state keyed by the
source section a `Supersedes` binding overturns — `WITHOUT ROWID`, with a same-document binding
(target `None`) indexing its own document as the target — and it is named in `DERIVED_SET`. The
file also adds `idx_minds_carrier` on `minds (knowledge_collection, carrier_entry_id)`: the
carrier-registration guard consults it on every entry write, and the registry's primary key (the
space) offers no prefix for that lookup.

`0009_batch_items.sql` onward add, in order: the product
producer journal `batch_items`, one row per non-skipped item of a Facts or Cognition batch (`0009`);
`batch_declarations`, the durable declaration of a document batch's identity and mechanism
(`0010`); `shared_collection_access`, the authorization rows a Mind's admitted read set consults
(`0011`); the per-document projection rebuild stamp `projection_cursors.rebuild_seq` (`0012`) and
the `projection_rebuild_water` high-water mark that survives the projection's drop (`0013`); the
document card's `kind`, `tags` and `byte_size` columns on `document_index`, with every cursor marked
not ready so catch-up reindexes it (`0014`); the `reanchored` review status, widened by rebuilding
`finding_review_decisions` with its rows copied verbatim (`0015`), and the re-anchor write record
`finding_reanchor_operations` (`0016`); `write_intents` re-keyed by collection, so one caller request
id is one operation per Mind, with `idx_write_intents_lease` for the sweeper (`0017`), and
`batch_declarations` uniqueness moved to `(principal_id, scope_id, gate_request_id)` (`0018`); the
`documents_container_path` index over `(collection, path, entry_id)` (`0019`); the widened
`cognition_records.append_prior_shape` classification, rebuilt with foreign keys off and the
revision-capture trigger restored verbatim (`0020`); the ingest journal `ingest_runs` and
`ingest_chunks` (`0021`); the chunk role checkpoints and wider chunk vocabulary, again by rebuilding
`ingest_chunks`, plus `ingest_proposals` (`0022`); the reviewer-absent shape of `ingest_proposals`,
rebuilt so a failed review carries no reviewer decision (`0023`); the staged
`ingest_proposals.decision_json` a resumed pass replays (`0024`); the immutable per-Mind definition
table `mind_profiles` (`0025_mind_profiles.sql`); perspective-contract access checkpoint columns on
`ingest_chunks` (`access_json`, `access_digest`) and `ingest_batches` (`0026_ingest_perspective.sql`);
and opaque `extensions_json` columns (defaulting to `'{}'`) on `memory_candidates` and
`memory_records` (`0027_memory_extensions.sql`, see `tooling/migrations/migrations.lock.json`).
`0028_knowledge_vectors.sql` rebuilds the derived document-section cache `vectors` with a
`section_fingerprint TEXT NOT NULL` column carrying the projected section fingerprint the
embedding was computed for, and a canonical `identity_hash TEXT NOT NULL` in its primary key
`(collection, entry_id, section_id, identity_hash)`; a stored section vector is usable only while
its `section_fingerprint` equals the current `sections.fingerprint`. It also creates
`knowledge_vectors` keyed `(collection, entry_id, identity_hash)` with the entry `revision`, the
identity's provider/model/version/dim fields, a blob-length check `length(embedding) = 4 * dim`,
and the `knowledge_vectors_identity` index. `memory_embedding_vectors` keeps its existing shape.
The rebuilt `vectors` table drops the previous derived cache rows; the earlier migration files are
immutable, and a store written by the previous published set reopens through the appended file.

`MindStore::open` applies the embedded set with `PRAGMA foreign_keys` on, so every foreign key is enforced from the first write. `minds` is created by the second file, so both of its foreign keys reference tables the first file created. The set's one forward reference, `knowledge_entries` naming `cognition_records`, resolves when that table is created, since no row can be written before the migration finishes. The protocol memory tables carry no fixture-only foreign keys: the Nexus writer guards, outbox/immutability triggers, `nexus_writer_*` UDFs and the three `core_*` tables remain caller-owned and are not installed here.

There is one schema source: the migration. Tests open a temporary database through `MindStore::open` and seed rows; no test file declares `CREATE TABLE` for a table `open` creates — the bounded `registry_pool` exception is recorded under Invariants. SQLx preparation reads the same migration into an empty file.

## Migration policy

The published set is `tooling/migrations/migrations.lock.json` at the latest release tag, and the working tree's lock may also carry files that no release tag has published. Migration files are immutable once published. A schema change appends a file named `NNNN_<description>.sql` whose prefix follows every locked one, and `0002_minds.sql` is the first such file; an appended file may merge unlocked, and its lock entry is added by hand in the same change or by the release pull request's `--write-lock` before its tag, while the file is published only when a release tag ships with that entry — until then a change to the file and its hash is visible to review, not to the script. `MindStore::open` applies the appended files in order to a database recorded at an earlier set, so a database written by an earlier published migration set reopens with its records. The accepted applied sets, and the rule that `open` never repairs, downgrades or converts a database, are `docs/storage-compatibility.md`.

`MindStore::open` refuses a database it cannot serve with one of the typed refusals `SchemaRefusalKind::{NewerSchema, DivergentSchema, UnrecognizedSchema, DirtySchema}`; each carries the applied and embedded version sets and the first offending version, and `mindcore-nshm` projects them into its refusal details; `UnrecognizedSchema` carries an empty `applied` set and `version: None`, because there is no usable applied history to read — the migration table is absent or empty (an existing empty table beside user tables refuses the same way, before WAL setup and the migrator). None of them recreates, rewrites or converts the store: a refusal preserves the main database and any pending `-wal`. Recovery is per kind and never a downgrade: a newer store opens under a build that embeds every applied version; a changed checksum opens only under a build whose embedded file for that version has exactly the recorded checksum; a gap is refused by a build whose embedded set still names the missing version (the producing build included, while it does), and opens under a build whose embedded set begins with the observed applied versions and matches their checksums; and a recorded dirty state needs a known-good copy or a diagnosed repair. `docs/storage-compatibility.md` is the contract for the matrix and for recovery per refusal kind. The one `-- no-transaction` file (`0020_cognition_append_prior_shape.sql`, which must bracket its own transaction around `PRAGMA foreign_keys = OFF`) is outside the migrator's per-file unit: a failure after its commit but before its row is recorded leaves the schema applied without the row, so the next open reruns it and fails — keep that store; do not delete it. A failure of the update that records `execution_time`, which runs after the row's commit, leaves the row at `-1` while the store still serves; the error surfaces once and the next open accepts the set. A busy or locked database, an I/O error or a permissions problem is not a migration mismatch: fix the cause and retry; never delete a valid file.

## Invariants

- One schema source: the migration. Tests seed data, never tables — with one recorded exception
  below.
- `crates/mindcore-runtime/src/tools/tests.rs::registry_pool` declares its own in-memory tables
  (`minds`, `memory_grants`, `knowledge_entries`, `cognition_records`). Its subject is the
  cognition tool's argument decoding and carrier resolution against a registry row, not the
  migration, and it needs a registry and grant shape the store API does not create in one call.
  The exception is bounded: the fixture carries every `knowledge_entries` column the production
  read selects, so a migration that adds a selected column updates it in the same change
  (`revoked_at` was added for exactly this reason), and it never stands in for migration coverage —
  the open-path and upgrade tests above remain the schema's evidence.
- The production open path is the only way a test obtains the schema, so a regression in the migration fails the end-to-end test instead of passing through a fixture that supplies the missing table.
- A history preimage is written by the update that displaces it, in that update's transaction: a refused, stale or rolled-back write leaves none.
- Both liveness markers are storage-owned and only a marking or revocation update writes them: a
  payload write can neither forge nor clear `superseded_by` or `revoked_at`, and each such update
  advances the entry revision, so the revision trigger saves its preimage like any other displaced
  state. A revocation names no successor and leaves the row and its history readable at their
  pinned revisions.
- The public Fact put's anchor rule is stored-row aware: a create always requires the source anchor
  (a payload `adoption_anchor` exempts nothing), and an update may omit it only over a stored
  adopted copy whose `adoption_anchor` is preserved exactly — a changed or dropped anchor is
  `ADOPTION_ANCHOR_IMMUTABLE` from the same helper both put paths run. The internal adoption seam
  creates the copy without the rule, because the copy's provenance is its `adoption_anchor`. Neither
  rule is payload- or `entry_type`-based, and no write path reads `revoked_at` from a submitted
  payload.
- `revision` and `cognition_head_seq` are signed SQLite integers: a writer refuses a next revision it cannot represent before writing any row, so every committed revision stays addressable by the preimage table and replay.
- Saved preimages and committed cognition records are immutable; replay reads them and never rewrites them.
- A migration change and the code that reads it land together; an intermediate state where the schema moved and the readers did not is not a deliverable.
- Column names, types and constraints are shared with the borrowed-transaction repository; changing one without the other breaks decoding at runtime, not at compile time.
- A `minds` row exists only beside the space and the carrier entry it names, and nothing deletes a Mind, so neither foreign key needs a cascade.
- A Mind's status is its space row's `status`, and the registry holds no state of its own.

## Where it lives

- The whole embedded set: `crates/mindcore-sqlite/migrations/` (indexed by
  `tooling/migrations/migrations.lock.json`), applied in order by `MindStore::open` in
  `crates/mindcore-sqlite/src/store.rs`.
- The revocation marker, the store-level counter and the `Supersedes` index writer:
  `crates/mindcore-sqlite/src/knowledge.rs` (`revoke_entry`, the live reads) and
  `crates/mindcore-sqlite/src/derived_views.rs`; the adoption seam is
  `crates/mindcore-base/src/knowledge.rs` (`AdoptionWritePort`) with the SQLite implementation in
  `crates/mindcore-sqlite/src/knowledge.rs`.
- Readers of the tables it creates: `crates/mindcore-sqlite/src/repository.rs` (`SqliteMemoryRepository`, the ten older `memory_*` tables), `crates/mindcore-runtime/src/spoke/transfer/` (the four transfer-plane tables, plus the subject and content-free receipt scans the bundle builder performs), `crates/mindcore-sqlite/src/knowledge.rs` and `crates/mindcore-sqlite/src/cognition.rs` (`knowledge_entries`, `cognition_records`), `crates/mindcore-runtime/src/history_dedup.rs` (`history_dedup`, through the tenant's `ConnectionHandle` (`TenantDb.connection`) it selects from the key's principal and acquires per call, with its namespace resolved per call by `registered_collection` on that same lease), `crates/mindcore-sqlite/src/vectors.rs` (`vectors`, `knowledge_vectors`, `memory_embedding_vectors`), `crates/mindcore-sqlite/src/retrieval.rs` (`vectors` under the query identity hash), and `crates/mindcore-sqlite/src/minds.rs` (`minds`).
- Open-path tests that seed rows through `MindStore::open`: `crates/mindcore-sqlite/tests/store_bootstrap.rs` and the seed helpers beside them.
- `crates/mindcore-sqlite/tests/minds.rs`, and `crates/mindcore-sqlite/tests/store_migrations.rs`, the latter proving that the appended file applies to a database written by the previous published set, including the `0028_knowledge_vectors.sql` rebuild of `vectors` and the new `knowledge_vectors` table.
- Decision records: `.agents/adr/implemented/architecture/2026-11-21-single-migration-store-bootstrap.md`, and `.agents/adr/implemented/architecture/2026-11-25-mind-is-one-memory-space.md`, the decision record of the registry and the appended file.

## Change obligations

A migration edit lands together with this page, the reader that decodes the changed table, and the tests that open the database through `MindStore::open` — a schema without its reader, or a reader without its schema, is not a deliverable. An appended migration lands together with this page, the reader that decodes its table and the open-path test that proves a database written by the previous published set reopens through it; its lock entry is added by hand in the same change, or by the release pull request's `--write-lock` before its tag; and changing the published set, or the refusal shapes `open` reports, changes this page in
the same commit. A change to the live predicate, the revocation marker or the store-level counter
lands with every read site that spells the predicate, the migration that owns it and
`crates/mindcore-sqlite/tests/store_migrations.rs`'s upgrade proof.

## Adoption anchor storage

Adoption writes a copy of a shared entry into the served destination collection, carrying the protocol's `KnowledgeEntry.adoption_anchor`. The destination slot, not the source id, decides where the copy lands: the copy's `entry_id` is the request's `destination_entry_id` when supplied — which may be the resolved terminal's own id — and that terminal's id otherwise. Storage-wise the anchor is a field inside `knowledge_entries.payload`, so the schema gains no column for it; no legacy `extensions` encoding is read or written, and a database written by an earlier published set reopens through the appended files, while `MindStore::open` refuses a set it cannot reconcile rather than recreating the database. The immutable-anchor put rule belongs to `.agents/specs/data/knowledge-lifecycle.md` § Adoption; the destination default, the terminal resolution and every served refusal rule belong to `.agents/specs/architecture/serving-seam.md`. This page keeps only what the schema itself must guarantee: no column, index or trigger serves adoption.

`mindcore_base::knowledge::adoption_anchor` is the shape's single builder and
`adoption_anchor_parts` its single parser; the SQLite resolver reads back through that parser rather
than owning a second copy. The schema adds no column, index or trigger for the anchor itself: it
stays a field inside `knowledge_entries.payload`.

The copy's **create** is not a public Fact put: it goes through
`mindcore_base::knowledge::AdoptionWritePort::write_adopted_entry`, which the SQLite store
implements over `write_entry`, because a create of an anchor-less entry is always refused by the
public put. A later **update** of an adopted copy is an ordinary public put: the stored-row-aware
rule admits it while the stored `adoption_anchor` is preserved exactly (`ADOPTION_ANCHOR_IMMUTABLE`
otherwise), so the copy keeps `source_anchor` absent and stays writable through the same seam every
other Fact uses.
