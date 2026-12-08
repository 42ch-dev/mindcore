-- A failed review is not a reviewer decision: until a retry records the real reply, the reviewer's
-- digest, action and reason are absent, and the failed outcome plus the detail name the missing
-- review. SQLite cannot relax a NOT NULL/CHECK constraint, so the table is rebuilt with its rows
-- copied unchanged.

CREATE TABLE ingest_proposals_reviewer_absent (
    space_id            TEXT NOT NULL,
    requester           TEXT NOT NULL,
    run_id              TEXT NOT NULL,
    proposal_id         TEXT NOT NULL CHECK (length(proposal_id) > 0),
    chunk_id            TEXT NOT NULL CHECK (length(chunk_id) > 0),
    claim_index         INTEGER NOT NULL CHECK (claim_index >= 0),
    kind                TEXT NOT NULL,
    text                TEXT NOT NULL,
    anchor_json         TEXT NOT NULL
                        CHECK (json_valid(anchor_json) AND json_type(anchor_json) = 'object'),
    extractor_digest    TEXT NOT NULL
                        CHECK (length(extractor_digest) = 64
                               AND extractor_digest NOT GLOB '*[^0-9a-f]*'),
    -- NULL exactly when no reviewer output exists for this claim.
    reviewer_digest     TEXT
                        CHECK (reviewer_digest IS NULL
                               OR (length(reviewer_digest) = 64
                                   AND reviewer_digest NOT GLOB '*[^0-9a-f]*')),
    action              TEXT
                        CHECK (action IS NULL OR action IN ('accept', 'reject', 'revise')),
    reviewer_reason     TEXT,
    outcome             TEXT NOT NULL
                        CHECK (outcome IN ('committed', 'rejected', 'pending', 'failed')),
    detail              TEXT,
    retryable           INTEGER NOT NULL CHECK (retryable IN (0, 1)),
    candidate_id        TEXT,
    capture_receipt_id  TEXT,
    review_receipt_id   TEXT,
    record_ids_json     TEXT NOT NULL DEFAULT '[]'
                        CHECK (json_valid(record_ids_json)
                               AND json_type(record_ids_json) = 'array'),
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL,
    PRIMARY KEY (space_id, requester, run_id, proposal_id),
    FOREIGN KEY (space_id, requester, run_id)
        REFERENCES ingest_runs (space_id, requester, run_id)
) WITHOUT ROWID;

INSERT INTO ingest_proposals_reviewer_absent
SELECT * FROM ingest_proposals;

DROP TABLE ingest_proposals;

ALTER TABLE ingest_proposals_reviewer_absent RENAME TO ingest_proposals;
