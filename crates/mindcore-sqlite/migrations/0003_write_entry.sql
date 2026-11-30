-- The write entry's durable records: one intent per admitted write, one claim per occupied
-- document id, and one finding per dependency that moved after publication.
--
-- These three tables carry no tenant column: the tenant key is the database file, so migration
-- 0003 runs on each tenant's own authority database (`<root>/tenants/<tenant>/authority.sqlite3`)
-- and a handle that names one tenant cannot reach another's rows. The file is the boundary, the
-- same shape `knowledge_entries` and `minds` already have in the single-file store.

-- ── Write intents ──
-- `(principal_id, request_id)` is the admitted write's one identity: one principal reuses an id
-- only for the retries of one logical write, and two principals use the same id independently.
-- The store's batch operation id carries both members (enc(principal_id) + the request digest), so
-- the operation id needs no column of its own.
CREATE TABLE write_intents (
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
    -- The declared dependencies, (collection, entry_id, version) ascending; '[]' for none.
    dependencies     TEXT NOT NULL
                     CHECK (json_valid(dependencies) AND json_type(dependencies) = 'array'),
    state            TEXT NOT NULL CHECK (state IN ('staging', 'released', 'settled')),
    -- The live attempt credential of the most recent attempt, and how many attempts ran.
    attempt          TEXT,
    attempt_seq      INTEGER NOT NULL DEFAULT 0 CHECK (attempt_seq >= 0),
    lease_expires_at TEXT NOT NULL,
    -- The terminal receipt, written once by the decider's read repair.
    receipt          TEXT CHECK (receipt IS NULL OR receipt IN ('committed', 'incomplete')),
    outcomes         TEXT
                     CHECK (outcomes IS NULL
                            OR (json_valid(outcomes) AND json_type(outcomes) = 'array')),
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL,
    PRIMARY KEY (principal_id, request_id),
    CHECK ((attempt IS NULL) = (attempt_seq = 0)),
    CHECK ((state = 'settled') = (receipt IS NOT NULL)),
    CHECK ((receipt IS NULL) = (outcomes IS NULL))
) WITHOUT ROWID;

-- The sweeper reads `staging` rows by lease; the partial index keeps it off the settled rows
-- that are the table's long-lived majority.
CREATE INDEX idx_write_intents_lease
    ON write_intents (lease_expires_at)
    WHERE state = 'staging';

-- ── Publication witness ──
-- Append-only: step 4b inserts one row per (target, candidate) and nothing deletes it. A retry of one
-- request reuses the request key and, for a single-document write, adds no decision ref and no
-- settled record, so an earlier attempt's candidate is the only evidence that it published; a single
-- overwritten column could lose it. `base` is the head the attempt staged against, which makes an
-- in-flight poll one ref read with no ancestry query.
CREATE TABLE knowledge_staged_commits (
    principal_id        TEXT NOT NULL CHECK (length(principal_id) > 0),
    request_id          TEXT NOT NULL,
    document_collection TEXT NOT NULL CHECK (length(document_collection) > 0),
    document_entry_id   TEXT NOT NULL CHECK (length(document_entry_id) > 0),
    base                TEXT CHECK (base IS NULL OR length(base) = 40),
    candidate           TEXT NOT NULL CHECK (length(candidate) = 40),
    created_at          TEXT NOT NULL,
    PRIMARY KEY (principal_id, request_id, document_collection, document_entry_id, candidate)
) WITHOUT ROWID;

CREATE INDEX idx_knowledge_staged_commits_target
    ON knowledge_staged_commits (document_collection, document_entry_id);

-- ── Document id claims ──
-- `absent` is the unclaimed state and has no row. `legacy_occupied` is written once by activation
-- and never leaves the table: un-reserving would let a document shadow a live citation.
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

-- Release deletes a request's own reservations in one statement per target.
CREATE INDEX idx_knowledge_claims_reserved
    ON knowledge_claims (principal_id, request_id)
    WHERE state = 'reserved';

-- ── Post-publication dependency findings ──
-- One row per published document whose declared dependency moved after it was checked. The
-- principal is part of the key because two principals may use one request id independently; the
-- primary key still makes a repeated post-check of the same write insert nothing.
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
    PRIMARY KEY (principal_id, request_id, document_collection, document_entry_id)
) WITHOUT ROWID;

CREATE INDEX idx_knowledge_write_findings_document
    ON knowledge_write_findings (document_collection, document_entry_id);
