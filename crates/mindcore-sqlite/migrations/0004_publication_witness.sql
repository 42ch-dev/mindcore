-- Additive changes to the write entry's records, appended rather than edited into 0003.
--
-- `0003_write_entry.sql` landed in this same iteration and has never shipped in a release, but it is
-- already applied in development authorities and in every checkout that ran a build carrying it, so
-- it is treated as published: `store.rs` states the embedded set is append-only, and sqlx refuses a
-- changed applied migration with `VersionMismatch`, which would stop the tenant from opening at all.
-- A schema change therefore appends here.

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

-- ── Post-publication dependency findings ──
-- The principal joins the primary key because two principals may use one request id independently.
-- SQLite cannot widen a primary key in place, so the table is rebuilt; it holds no rows to carry
-- over, because 0003 created it in this same unshipped stack and only the settlement path writes it.
DROP TABLE knowledge_write_findings;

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
