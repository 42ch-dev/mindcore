-- The s02 executor's producer journal: the two role checkpoints each chunk carries, the chunk
-- vocabulary a reviewed and settled chunk moves through, and one row per settled proposal.
--
-- These rows are producer state. They are never assets and never proof that a record exists: the
-- capture and review receipts stay the write authority, so a resumed run re-reads them instead of
-- trusting a chunk's state here.

-- `ingest_chunks` gains both role checkpoints and the plan's chunk vocabulary: a chunk that yielded
-- no record is `rejected`, one held for a human is `pending`. SQLite cannot widen a CHECK
-- constraint, so the table is rebuilt with its rows copied in ordinal order.
CREATE TABLE ingest_chunks_s02 (
    space_id              TEXT NOT NULL,
    requester             TEXT NOT NULL,
    run_id                TEXT NOT NULL,
    ordinal               INTEGER NOT NULL CHECK (ordinal >= 0),
    document_id           TEXT NOT NULL CHECK (length(document_id) > 0),
    document_version      INTEGER NOT NULL CHECK (document_version > 0),
    chunk_id              TEXT NOT NULL CHECK (length(chunk_id) > 0),
    byte_start            INTEGER NOT NULL CHECK (byte_start >= 0),
    byte_end              INTEGER NOT NULL CHECK (byte_end > byte_start),
    digest                TEXT NOT NULL
                          CHECK (length(digest) = 64 AND digest NOT GLOB '*[^0-9a-f]*'),
    state                 TEXT NOT NULL
                          CHECK (state IN ('declared', 'extracting', 'reviewing', 'committed',
                                           'rejected', 'pending', 'failed')),
    -- The validated role replies, kept exactly as the provider answered them, so a resume
    -- revalidates a completed checkpoint instead of paying for the call again.
    extractor_output_json TEXT
                          CHECK (extractor_output_json IS NULL
                                 OR (json_valid(extractor_output_json)
                                     AND json_type(extractor_output_json) = 'object')),
    extractor_digest      TEXT
                          CHECK (extractor_digest IS NULL
                                 OR (length(extractor_digest) = 64
                                     AND extractor_digest NOT GLOB '*[^0-9a-f]*')),
    reviewer_output_json  TEXT
                          CHECK (reviewer_output_json IS NULL
                                 OR (json_valid(reviewer_output_json)
                                     AND json_type(reviewer_output_json) = 'object')),
    reviewer_digest       TEXT
                          CHECK (reviewer_digest IS NULL
                                 OR (length(reviewer_digest) = 64
                                     AND reviewer_digest NOT GLOB '*[^0-9a-f]*')),
    -- Why this chunk ended without a record: a provider/validation error, or the reason the run
    -- recorded for it.
    reason                TEXT,
    created_at            TEXT NOT NULL,
    updated_at            TEXT NOT NULL,
    PRIMARY KEY (space_id, requester, run_id, ordinal),
    UNIQUE (space_id, requester, run_id, chunk_id),
    FOREIGN KEY (space_id, requester, run_id)
        REFERENCES ingest_runs (space_id, requester, run_id)
) WITHOUT ROWID;

INSERT INTO ingest_chunks_s02
    (space_id, requester, run_id, ordinal, document_id, document_version, chunk_id, byte_start,
     byte_end, digest, state, created_at, updated_at)
SELECT space_id, requester, run_id, ordinal, document_id, document_version, chunk_id, byte_start,
       byte_end, digest, state, created_at, updated_at
FROM ingest_chunks;

DROP TABLE ingest_chunks;

ALTER TABLE ingest_chunks_s02 RENAME TO ingest_chunks;

-- One claimed proposal of one chunk: the extractor's claim, the reviewer's decision about it and
-- the outcome settlement reached. `proposal_id` is derived from the run, the chunk, the extractor
-- output digest and the claim index, so a resumed pass names the same proposal it named before.
--
-- `retryable` separates the two pending outcomes: a policy deferral is a human's decision and is
-- never retried, while an uncertain capture/review is retried under its original identity and
-- resolved from the existing receipt.
CREATE TABLE ingest_proposals (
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
    reviewer_digest     TEXT NOT NULL
                        CHECK (length(reviewer_digest) = 64
                               AND reviewer_digest NOT GLOB '*[^0-9a-f]*'),
    action              TEXT NOT NULL CHECK (action IN ('accept', 'reject', 'revise')),
    reviewer_reason     TEXT NOT NULL,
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
