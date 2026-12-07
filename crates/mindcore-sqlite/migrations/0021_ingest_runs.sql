-- The producer-side ingest journal: one immutable run manifest and the deterministic source
-- chunks it fixes, in the same tenant authority database as the document gate. These rows are
-- producer state, never assets and never proof that a document exists.
--
-- No tenant column, for the same reason as 0003: the database file is the tenant boundary. A run
-- is keyed by the Mind that owns it and the principal that started it, so two requesters can
-- choose the same run id without sharing a row, and a lookup filtered by those two never sees
-- another caller's run.
--
-- The state vocabulary is the journal's for runs and chunks alike: `declared` is the only state
-- this plan emits, the rest are reserved for the executor that resumes from these rows.
CREATE TABLE ingest_runs (
    space_id        TEXT NOT NULL CHECK (length(space_id) > 0),
    requester       TEXT NOT NULL CHECK (length(requester) > 0),
    run_id          TEXT NOT NULL CHECK (length(run_id) BETWEEN 1 AND 128),
    -- The canonical input, methodology, role/policy binding and concurrency manifest. It is
    -- written once with the row and never rewritten.
    manifest_json   TEXT NOT NULL
                    CHECK (json_valid(manifest_json) AND json_type(manifest_json) = 'object'),
    manifest_digest TEXT NOT NULL
                    CHECK (length(manifest_digest) = 64
                           AND manifest_digest NOT GLOB '*[^0-9a-f]*'),
    state           TEXT NOT NULL
                    CHECK (state IN ('declared', 'extracting', 'reviewing', 'failed', 'partial',
                                     'completed')),
    -- The production report a finished run carries; this plan writes none.
    report_json     TEXT
                    CHECK (report_json IS NULL
                           OR (json_valid(report_json) AND json_type(report_json) = 'object')),
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    PRIMARY KEY (space_id, requester, run_id)
) WITHOUT ROWID;

-- One deterministic span of one pinned source document version. `ordinal` orders the run's
-- chunks across its whole source list, and `chunk_id` is the versioned identity over the span;
-- both are unique per run so a resume can neither duplicate nor renumber a chunk.
CREATE TABLE ingest_chunks (
    space_id         TEXT NOT NULL,
    requester        TEXT NOT NULL,
    run_id           TEXT NOT NULL,
    ordinal          INTEGER NOT NULL CHECK (ordinal >= 0),
    document_id      TEXT NOT NULL CHECK (length(document_id) > 0),
    document_version INTEGER NOT NULL CHECK (document_version > 0),
    chunk_id         TEXT NOT NULL CHECK (length(chunk_id) > 0),
    byte_start       INTEGER NOT NULL CHECK (byte_start >= 0),
    byte_end         INTEGER NOT NULL CHECK (byte_end > byte_start),
    digest           TEXT NOT NULL
                     CHECK (length(digest) = 64 AND digest NOT GLOB '*[^0-9a-f]*'),
    state            TEXT NOT NULL
                     CHECK (state IN ('declared', 'extracting', 'reviewing', 'failed', 'partial',
                                      'completed')),
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL,
    PRIMARY KEY (space_id, requester, run_id, ordinal),
    UNIQUE (space_id, requester, run_id, chunk_id),
    FOREIGN KEY (space_id, requester, run_id)
        REFERENCES ingest_runs (space_id, requester, run_id)
) WITHOUT ROWID;
