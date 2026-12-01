-- Derived views and the review state they join: finding evidence, review decisions, the inbound
-- lineage index and the container cache identity.
--
-- 0006 is separate from the core plan's 0005 and names no projection row by foreign key: the
-- tenant pool opens with `foreign_keys(true)` (`store.rs:23`), so a key into `0005` would stop this
-- migration from applying on an authority that has not run `0005` yet, while the migrator applies
-- by version number and does not require the sequence to be contiguous (`store.rs:11`). A document
-- is named here only by `(document_collection, document_entry_id, document_version)`.
--
-- Four of these tables are derived and dropped by name on a rebuild: `finding_evidence`,
-- `anchor_cited_shapes`, `lineage_inbound`, `container_cache_keys`. `finding_review_decisions` is
-- authoritative: a human decision is not a function of any bytes, so no rebuild drops it, reopens
-- it or loses it (`derived-views-and-review.md` §1, §4.2).

-- ── Finding evidence (derived) ──
-- One row per finding: the classification the projection recomputes at the active compiler
-- version. Every member of the join key is NOT NULL and in the primary key, so a recompute that
-- produces the same key replaces its row and a new document version produces a new key.
--
-- `section_id` is the empty string for a document-level finding, never NULL: SQL NULL never equals
-- another NULL, so a nullable member would let the composite key admit duplicate rows and would
-- make the join to `finding_review_decisions` miss every document-level decision (D14).
--
-- `owner_identity` is the owner's address as a canonical JSON array, because `entry_id` may contain
-- `/` and no joined spelling is comparable: `["collection","entry_id"]` for `document`, `fact` and
-- `adopted_copy`, and `["collection","entry_id","record_id"]` for `cognition_record`, whose
-- `cognition_records` uniqueness is `(collection, entry_id, record_id)` (D14).
CREATE TABLE finding_evidence (
    collection          TEXT NOT NULL CHECK (length(collection) > 0),
    owner_kind          TEXT NOT NULL
                        CHECK (owner_kind IN ('document', 'fact', 'adopted_copy', 'cognition_record')),
    owner_identity      TEXT NOT NULL
                        CHECK (json_valid(owner_identity) AND json_type(owner_identity) = 'array'
                               AND json_array_length(owner_identity) IN (2, 3)),
    document_collection TEXT NOT NULL CHECK (length(document_collection) > 0),
    document_entry_id   TEXT NOT NULL CHECK (length(document_entry_id) > 0),
    section_id          TEXT NOT NULL,
    finding_kind        TEXT NOT NULL CHECK (length(finding_kind) > 0),
    document_version    INTEGER NOT NULL CHECK (document_version >= 1),
    -- The computed detail: successors, the drift classification's own members.
    evidence            TEXT NOT NULL CHECK (json_valid(evidence)),
    compiler_version    TEXT NOT NULL CHECK (length(compiler_version) > 0),
    -- What this row was classified *against*, so a later refresh can recompute it without
    -- recompiling the source at either version (§5.2): the cited version's fingerprint for the
    -- anchored section, and the cited version's whole-document digest for a document-level anchor.
    -- One of the two is meaningful per row; both stay NULL when the cited version carries no such
    -- section.
    -- `cited_version` is the version the anchor named, which the key's `document_version` is not: the
    -- key names the source's head, and a finding is classified against the older version its owner
    -- read. Storing the cited version is what lets a refresh read the cited shape instead of
    -- compiling that version.
    cited_version       INTEGER CHECK (cited_version IS NULL OR cited_version >= 1),
    cited_fingerprint   TEXT CHECK (cited_fingerprint IS NULL OR length(cited_fingerprint) = 32),
    cited_digest        TEXT CHECK (cited_digest IS NULL OR length(cited_digest) = 32),
    PRIMARY KEY (collection, owner_kind, owner_identity, document_collection, document_entry_id,
                 section_id, finding_kind, document_version),
    -- One fixed identity shape per owner kind; an owner whose shape varies by row breaks the join.
    CHECK ((owner_kind = 'cognition_record') = (json_array_length(owner_identity) = 3)),
    -- A document-level finding is about the whole document and carries no section.
    CHECK (owner_kind <> 'document' OR section_id = '')
) WITHOUT ROWID;

-- The review listing reads one source document's evidence; the primary key cannot serve it.
CREATE INDEX idx_finding_evidence_document
    ON finding_evidence (document_collection, document_entry_id, document_version);

-- ── Review decisions (authoritative) ──
-- Written only by the review path. A rebuild recomputes the evidence and joins these rows on the
-- same key, so no decision is reopened, duplicated or lost because its evidence was recomputed;
-- a decision whose owner is gone stays here and reads as orphaned.
CREATE TABLE finding_review_decisions (
    collection          TEXT NOT NULL CHECK (length(collection) > 0),
    owner_kind          TEXT NOT NULL
                        CHECK (owner_kind IN ('document', 'fact', 'adopted_copy', 'cognition_record')),
    owner_identity      TEXT NOT NULL
                        CHECK (json_valid(owner_identity) AND json_type(owner_identity) = 'array'
                               AND json_array_length(owner_identity) IN (2, 3)),
    document_collection TEXT NOT NULL CHECK (length(document_collection) > 0),
    document_entry_id   TEXT NOT NULL CHECK (length(document_entry_id) > 0),
    section_id          TEXT NOT NULL,
    finding_kind        TEXT NOT NULL CHECK (length(finding_kind) > 0),
    document_version    INTEGER NOT NULL CHECK (document_version >= 1),
    status              TEXT NOT NULL
                        CHECK (status IN ('dismissed', 'accepted', 'acknowledged')),
    reviewer            TEXT NOT NULL CHECK (length(reviewer) > 0),
    decided_at          TEXT NOT NULL,
    note                TEXT,
    PRIMARY KEY (collection, owner_kind, owner_identity, document_collection, document_entry_id,
                 section_id, finding_kind, document_version),
    CHECK ((owner_kind = 'cognition_record') = (json_array_length(owner_identity) = 3)),
    CHECK (owner_kind <> 'document' OR section_id = '')
) WITHOUT ROWID;

-- ── Inbound lineage index (derived) ──
-- From the retained lineage records: one row per move or split binding whose target section is
-- here, so a target projection finds the source findings it must refresh. No finding key is stored:
-- a record names no anchor owner and no version, and one binding produces several findings of
-- different kinds (`section_deleted` and `lineage_target_unpublished`, a split's `section_split`),
-- so a single key column would be an invented or a lossy value. The refresh recomputes the source
-- document's findings from the record and the target's chain, and the review decision joins on the
-- recomputed key (`derived-views-and-review.md` §3.4, §5.2).
CREATE TABLE lineage_inbound (
    target_collection TEXT NOT NULL CHECK (length(target_collection) > 0),
    target_entry_id   TEXT NOT NULL CHECK (length(target_entry_id) > 0),
    target_section_id TEXT NOT NULL,
    binding_id        TEXT NOT NULL CHECK (length(binding_id) > 0),
    source_collection TEXT NOT NULL CHECK (length(source_collection) > 0),
    source_entry_id   TEXT NOT NULL CHECK (length(source_entry_id) > 0),
    PRIMARY KEY (target_collection, target_entry_id, target_section_id, binding_id)
) WITHOUT ROWID;

-- ── Container cache identity (derived) ──
-- One row per computed container cache identity: the path, the visible child set and their
-- versions, the path-derived metadata, the authorization fingerprint and the compiler version.
-- Two identities differ when a child moves or changes version, when the visible set changes, when
-- the caller's privilege changes or when the compiler changes, so a view computed for one
-- privilege is never served to another. The fingerprint is a column of this table and of no wire
-- shape (`derived-views-and-review.md` §2.3).
CREATE TABLE container_cache_keys (
    identity                  TEXT NOT NULL CHECK (length(identity) > 0),
    path                      TEXT NOT NULL CHECK (length(path) > 0),
    -- [{"collection":…,"entry_id":…,"version":…}] ascending, the visible child set.
    visible_children          TEXT NOT NULL
                              CHECK (json_valid(visible_children)
                                     AND json_type(visible_children) = 'array'),
    metadata                  TEXT NOT NULL
                              CHECK (json_valid(metadata) AND json_type(metadata) = 'object'),
    authorization_fingerprint TEXT NOT NULL CHECK (length(authorization_fingerprint) > 0),
    compiler_version          TEXT NOT NULL CHECK (length(compiler_version) > 0),
    PRIMARY KEY (identity)
) WITHOUT ROWID;

-- Every identity of one path, so a container's stale keys are evicted after a child catches up.
CREATE INDEX idx_container_cache_keys_path
    ON container_cache_keys (path);

-- ── Cited shapes (derived) ──
-- The shape each anchor was classified against, stored independently of the finding row. A
-- recompute that finds no drift deletes the finding, and a shape that lived only on that row
-- would die with it: the next recompute could no longer classify the anchor it had just
-- classified (an anchor citing v1, a finding at v2, v3 restoring v1's content). Keyed by the
-- cited version and the section the anchor names — the empty section for a whole-document
-- anchor's digest — every classification writes the shape it used and every refresh reads from
-- here, so the recompute's input no longer depends on what the previous pass wrote. A row is
-- removed only by the derived-set drop.
CREATE TABLE anchor_cited_shapes (
    collection    TEXT NOT NULL CHECK (length(collection) > 0),
    entry_id      TEXT NOT NULL CHECK (length(entry_id) > 0),
    section_id    TEXT NOT NULL,
    cited_version INTEGER NOT NULL CHECK (cited_version >= 1),
    fingerprint   TEXT CHECK (fingerprint IS NULL OR length(fingerprint) = 32),
    digest        TEXT CHECK (digest IS NULL OR length(digest) = 32),
    PRIMARY KEY (collection, entry_id, section_id, cited_version),
    CHECK (fingerprint IS NOT NULL OR digest IS NOT NULL)
) WITHOUT ROWID;

-- ── Pending refresh obligations (derived) ──
-- One row per advanced target whose derived refresh is still owed: the collection and entry id of
-- the target, and the version whose advance caused it.
--
-- The obligation is durable because an advance is committed in `projection_cursors` long before
-- anything refreshes the sources bound to it, and the walk that made it can end anywhere — a later
-- step refusing, an index read failing in the caller, a refresh refusing on the first of several
-- sources. A tally held in the call stack loses exactly those advances, and no later pass can see
-- them: the cursor already reads `Current`, so nothing re-triggers the refresh. The row and the
-- cursor advance are written in one transaction (`projection::advance_cursor`'s caller), which is
-- the point where an advance becomes committed, so the two cannot disagree.
--
-- The row is deleted when the refresh of that target succeeds, and left behind when it refuses, so
-- the next access retries a whole obligation rather than an in-memory remainder.
CREATE TABLE projection_refresh_pending (
    collection TEXT NOT NULL CHECK (length(collection) > 0),
    entry_id   TEXT NOT NULL CHECK (length(entry_id) > 0),
    version    INTEGER NOT NULL CHECK (version >= 1),
    PRIMARY KEY (collection, entry_id)
) WITHOUT ROWID;
