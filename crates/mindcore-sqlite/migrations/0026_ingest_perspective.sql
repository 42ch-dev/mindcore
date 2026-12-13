-- The perspective contract's two extra checkpoints in the same producer journal (integration §5):
-- one access decision per document, taken on the document's first chunk, and one answered judgment
-- batch per run ordinal. Both are written once and never rewritten, so a resume revalidates the
-- stored answer instead of asking the role again.
--
-- The access columns are nullable and the batch table is new, so every v1 row and every v1 read
-- keeps its bytes and its outcome: an old chunk has no decision, and a run with no judgment leg has
-- no batch.
ALTER TABLE ingest_chunks ADD COLUMN access_json TEXT
    CHECK (access_json IS NULL
           OR (json_valid(access_json) AND json_type(access_json) = 'object'));

-- Lowercase JCS SHA-256 of the checkpointed access reply; `NULL` exactly while `access_json` is.
ALTER TABLE ingest_chunks ADD COLUMN access_digest TEXT
    CHECK (access_digest IS NULL
           OR (length(access_digest) = 64 AND access_digest NOT GLOB '*[^0-9a-f]*'));

-- One answered judgment batch: the digest of the inputs it answered and its answer, so a resume
-- proves the batch it holds is the batch that was answered before reusing it. `ordinal` orders the
-- batches of one run, and a run over the batch bound takes several in that order.
CREATE TABLE ingest_batches (
    space_id      TEXT NOT NULL,
    requester     TEXT NOT NULL,
    run_id        TEXT NOT NULL,
    ordinal       INTEGER NOT NULL CHECK (ordinal >= 0),
    input_digest  TEXT NOT NULL
                  CHECK (length(input_digest) = 64 AND input_digest NOT GLOB '*[^0-9a-f]*'),
    output_json   TEXT NOT NULL
                  CHECK (json_valid(output_json) AND json_type(output_json) = 'object'),
    output_digest TEXT NOT NULL
                  CHECK (length(output_digest) = 64 AND output_digest NOT GLOB '*[^0-9a-f]*'),
    created_at    TEXT NOT NULL,
    PRIMARY KEY (space_id, requester, run_id, ordinal),
    FOREIGN KEY (space_id, requester, run_id)
        REFERENCES ingest_runs (space_id, requester, run_id)
) WITHOUT ROWID;
