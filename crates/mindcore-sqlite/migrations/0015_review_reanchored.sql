-- One more review status: `reanchored`.
--
-- A re-anchor is an explicit review decision (`knowledge-derived-views.md` §4.1, drift review OD-6):
-- the reviewer moved the finding's owner anchor to the document's current text, and the decision
-- says so. Recording it as `accepted` would lose which repair a human chose, so the status set
-- grows by exactly this one value.
--
-- SQLite cannot widen a `CHECK` in place, so this migration rebuilds the table around the same
-- composite primary key. The rows are copied verbatim: no decision changes status, reviewer,
-- timestamp or note, and no derived table is touched — the authoritative half is moved, never
-- recomputed.
CREATE TABLE finding_review_decisions_v15 (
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
                        CHECK (status IN ('dismissed', 'accepted', 'acknowledged', 'reanchored')),
    reviewer            TEXT NOT NULL CHECK (length(reviewer) > 0),
    decided_at          TEXT NOT NULL,
    note                TEXT,
    PRIMARY KEY (collection, owner_kind, owner_identity, document_collection, document_entry_id,
                 section_id, finding_kind, document_version),
    CHECK ((owner_kind = 'cognition_record') = (json_array_length(owner_identity) = 3)),
    CHECK (owner_kind <> 'document' OR section_id = '')
) WITHOUT ROWID;

INSERT INTO finding_review_decisions_v15 (
    collection, owner_kind, owner_identity, document_collection, document_entry_id,
    section_id, finding_kind, document_version, status, reviewer, decided_at, note
)
SELECT collection, owner_kind, owner_identity, document_collection, document_entry_id,
       section_id, finding_kind, document_version, status, reviewer, decided_at, note
FROM finding_review_decisions;

DROP TABLE finding_review_decisions;

ALTER TABLE finding_review_decisions_v15 RENAME TO finding_review_decisions;
