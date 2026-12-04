-- The write intent becomes Mind-scoped: one logical write belongs to the collection it names, so
-- two Minds that reuse one caller request id are two operations, not one retried operation.
--
-- The previous key `(principal_id, request_id)` made a request id principal-wide, so a delete in
-- Mind B could not reuse an id already recorded by Mind A without inheriting A's conflict, and a
-- Mind-scoped lookup could not see its own row without also seeing A's. The row already stores its
-- targets; the collection of the (single) named target is promoted to the key and every read that
-- decides a write is filtered by it. The stored `targets` stay authoritative for addressing.
--
-- No tenant column, for the same reason as 0003: the database file is the tenant boundary.
ALTER TABLE write_intents RENAME TO write_intents_principal_wide;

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
    PRIMARY KEY (collection, principal_id, request_id),
    CHECK ((attempt IS NULL) = (attempt_seq = 0)),
    CHECK ((state = 'settled') = (receipt IS NOT NULL)),
    CHECK ((receipt IS NULL) = (outcomes IS NULL))
) WITHOUT ROWID;

-- Existing rows name one collection in their targets; the gate admits one collection per write, so
-- the first target's collection is that row's Mind. A legacy row with mixed targets keeps its first
-- collection and remains readable by that Mind only, which is the safe direction: no other Mind
-- inherits it.
INSERT INTO write_intents (
    collection, principal_id, request_id, session_id, request_digest, tool, compiler, targets,
    dependencies, state, attempt, attempt_seq, lease_expires_at, receipt, outcomes, created_at,
    updated_at
)
SELECT
    json_extract(targets, '$[0].collection'), principal_id, request_id, session_id, request_digest,
    tool, compiler, targets, dependencies, state, attempt, attempt_seq, lease_expires_at, receipt,
    outcomes, created_at, updated_at
FROM write_intents_principal_wide;

DROP TABLE write_intents_principal_wide;

-- The sweeper reads `staging` rows by lease; the partial index keeps it off the settled rows
-- that are the table's long-lived majority.
CREATE INDEX idx_write_intents_lease
    ON write_intents (lease_expires_at)
    WHERE state = 'staging';
