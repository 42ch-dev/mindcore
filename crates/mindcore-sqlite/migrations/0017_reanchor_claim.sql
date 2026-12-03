-- A re-anchor operation gets a third state, `writing`, and the instant its write attempt was claimed.
--
-- `pending` means the operation was opened and no boundary write has been attempted; `writing` means
-- one caller claimed the write and a put may or may not have landed; `written` means the put landed
-- and its decision is recorded. The distinction is what lets a retry finish an interrupted call
-- without a second put while a concurrent retry is refused instead of racing it — and what keeps an
-- operation whose compensation failed from being deleted.
--
-- SQLite cannot widen a `CHECK` in place, so the table is rebuilt around the same primary key with
-- every row copied verbatim: a `pending` row stays pending, a `written` row keeps its revision, and
-- `attempted_at` starts NULL for both.
CREATE TABLE finding_reanchor_operations_v17 (
    collection          TEXT NOT NULL CHECK (length(collection) > 0),
    owner_kind          TEXT NOT NULL
                        CHECK (owner_kind IN ('adopted_copy', 'fact')),
    owner_identity      TEXT NOT NULL
                        CHECK (json_valid(owner_identity) AND json_type(owner_identity) = 'array'
                               AND json_array_length(owner_identity) = 2),
    document_collection TEXT NOT NULL CHECK (length(document_collection) > 0),
    document_entry_id   TEXT NOT NULL CHECK (length(document_entry_id) > 0),
    section_id          TEXT NOT NULL,
    finding_kind        TEXT NOT NULL CHECK (length(finding_kind) > 0),
    document_version    INTEGER NOT NULL CHECK (document_version >= 1),
    reviewer            TEXT NOT NULL CHECK (length(reviewer) > 0),
    owner_collection    TEXT NOT NULL CHECK (length(owner_collection) > 0),
    owner_entry_id      TEXT NOT NULL CHECK (length(owner_entry_id) > 0),
    target_version      INTEGER NOT NULL CHECK (target_version >= 1),
    target_section      TEXT NOT NULL,
    state               TEXT NOT NULL CHECK (state IN ('pending', 'writing', 'written')),
    -- The instant the current write attempt was claimed; NULL while the operation is only opened.
    attempted_at        TEXT,
    revision            INTEGER CHECK (revision IS NULL OR revision >= 1),
    started_at          TEXT NOT NULL,
    finished_at         TEXT,
    PRIMARY KEY (collection, owner_kind, owner_identity, document_collection, document_entry_id,
                 section_id, finding_kind, document_version),
    CHECK (owner_kind <> 'document' OR section_id = ''),
    -- A written operation names the revision its boundary write settled at.
    CHECK ((state = 'written') = (revision IS NOT NULL AND finished_at IS NOT NULL)),
    -- A claim names its instant; an operation that was never claimed names none.
    CHECK ((state = 'writing') = (attempted_at IS NOT NULL))
) WITHOUT ROWID;

INSERT INTO finding_reanchor_operations_v17 (
    collection, owner_kind, owner_identity, document_collection, document_entry_id,
    section_id, finding_kind, document_version, reviewer, owner_collection, owner_entry_id,
    target_version, target_section, state, attempted_at, revision, started_at, finished_at
)
SELECT collection, owner_kind, owner_identity, document_collection, document_entry_id,
       section_id, finding_kind, document_version, reviewer, owner_collection, owner_entry_id,
       target_version, target_section, state, NULL, revision, started_at, finished_at
FROM finding_reanchor_operations;

DROP TABLE finding_reanchor_operations;

ALTER TABLE finding_reanchor_operations_v17 RENAME TO finding_reanchor_operations;
