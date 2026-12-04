-- The re-anchor's own write record: one row per finding key a reviewer re-anchored, carrying the
-- reviewer, the owner row, the target, the operation's generation and the revision the ordinary
-- boundary write settled at.
--
-- It exists for one reason: a re-anchor may be replayed after the owner already names the target,
-- and the *replay* must not fabricate a `reanchored` decision for a key nobody re-anchored. The
-- record is created only when the finding is still evidence of its document, so a forged key can
-- never get one, and a second principal can never adopt one.
--
-- Two states, because a write and its decision commit in one transaction: `pending` is opened and
-- not written, `written` is the boundary's write plus its decision. `generation` is the operation's
-- own write marker — the boundary stamps it into the owner's anchor, so an anchor that merely names
-- the target, moved by another writer, proves nothing.
--
-- Authoritative, like `finding_review_decisions`: no derived-set drop names it.
CREATE TABLE finding_reanchor_operations (
    collection          TEXT NOT NULL CHECK (length(collection) > 0),
    owner_kind          TEXT NOT NULL
                        CHECK (owner_kind IN ('adopted_copy', 'fact', 'cognition_record')),
    owner_identity      TEXT NOT NULL
                        CHECK (json_valid(owner_identity) AND json_type(owner_identity) = 'array'),
    document_collection TEXT NOT NULL CHECK (length(document_collection) > 0),
    document_entry_id   TEXT NOT NULL CHECK (length(document_entry_id) > 0),
    section_id          TEXT NOT NULL,
    finding_kind        TEXT NOT NULL CHECK (length(finding_kind) > 0),
    document_version    INTEGER NOT NULL CHECK (document_version >= 1),
    reviewer            TEXT NOT NULL CHECK (length(reviewer) > 0),
    -- The owner row this operation writes, named separately from the key: a record whose owner
    -- moved is not this operation's replay.
    owner_collection    TEXT NOT NULL CHECK (length(owner_collection) > 0),
    owner_entry_id      TEXT NOT NULL CHECK (length(owner_entry_id) > 0),
    target_version      INTEGER NOT NULL CHECK (target_version >= 1),
    -- The anchor's section, the empty string for a whole-document anchor (never NULL, so the
    -- record compares without a NULL-equality trap).
    target_section      TEXT NOT NULL,
    -- The operation's own write marker, stamped into the owner's anchor by the boundary write.
    generation          TEXT NOT NULL CHECK (length(generation) > 0),
    state               TEXT NOT NULL CHECK (state IN ('pending', 'written')),
    revision            INTEGER CHECK (revision IS NULL OR revision >= 1),
    started_at          TEXT NOT NULL,
    finished_at         TEXT,
    PRIMARY KEY (collection, owner_kind, owner_identity, document_collection, document_entry_id,
                 section_id, finding_kind, document_version),
    -- A Fact and an adopted copy name a collection and an entry; a Cognition record names its
    -- record beside the carrier that holds it.
    CHECK (json_array_length(owner_identity) =
           CASE owner_kind WHEN 'cognition_record' THEN 3 ELSE 2 END),
    -- A written operation names the revision its boundary write settled at.
    CHECK ((state = 'written') = (revision IS NOT NULL AND finished_at IS NOT NULL))
) WITHOUT ROWID;
