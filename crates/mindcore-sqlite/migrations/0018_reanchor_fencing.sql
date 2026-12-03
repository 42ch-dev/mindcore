-- The re-anchor operation gains the two identifiers that make a replay honest and a claim fenced.
--
-- `generation` is the operation's own write marker. The boundary write stamps it into the owner's
-- anchor, so a later read can prove that *this* operation's write landed — an anchor that merely
-- names the target, moved by some other writer, carries no generation and proves nothing.
--
-- `claim_token` is the live claim's fencing token. `claim_reanchor` mints a new one per claim, and
-- release, clear and finish each compare it, so a holder whose lease expired cannot touch the
-- operation its successor now owns.
--
-- SQLite cannot add the state-dependent CHECKs in place, so the table is rebuilt. A row written before
-- this file keeps a generation of its own (minted here, unique per row) so every operation carries a
-- usable marker — but no anchor was ever stamped with it, so the operation's own write cannot be
-- *proven*: a retry writes once under that generation before it records anything. A row left `writing`
-- by an interrupted caller is reopened as `pending`: the previous schema kept no fence, so no claim
-- can be proven and the key is safer open than wedged.
CREATE TABLE finding_reanchor_operations_v18 (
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
    -- The operation's own write marker; the empty string for an operation opened before it existed.
    generation          TEXT NOT NULL,
    state               TEXT NOT NULL CHECK (state IN ('pending', 'writing', 'written')),
    attempted_at        TEXT,
    -- The live claim's fencing token; NULL in every other state.
    claim_token         TEXT,
    revision            INTEGER CHECK (revision IS NULL OR revision >= 1),
    started_at          TEXT NOT NULL,
    finished_at         TEXT,
    PRIMARY KEY (collection, owner_kind, owner_identity, document_collection, document_entry_id,
                 section_id, finding_kind, document_version),
    CHECK (owner_kind <> 'document' OR section_id = ''),
    CHECK ((state = 'written') = (revision IS NOT NULL AND finished_at IS NOT NULL)),
    CHECK ((state = 'writing') = (attempted_at IS NOT NULL)),
    CHECK ((state = 'writing') = (claim_token IS NOT NULL))
) WITHOUT ROWID;

INSERT INTO finding_reanchor_operations_v18 (
    collection, owner_kind, owner_identity, document_collection, document_entry_id,
    section_id, finding_kind, document_version, reviewer, owner_collection, owner_entry_id,
    target_version, target_section, generation, state, attempted_at, claim_token, revision,
    started_at, finished_at
)
SELECT collection, owner_kind, owner_identity, document_collection, document_entry_id,
       section_id, finding_kind, document_version, reviewer, owner_collection, owner_entry_id,
       target_version, target_section,
       'rgn_' || lower(hex(randomblob(16))),
       CASE WHEN state = 'writing' THEN 'pending' ELSE state END,
       NULL, NULL, revision, started_at, finished_at
FROM finding_reanchor_operations;

DROP TABLE finding_reanchor_operations;

ALTER TABLE finding_reanchor_operations_v18 RENAME TO finding_reanchor_operations;
