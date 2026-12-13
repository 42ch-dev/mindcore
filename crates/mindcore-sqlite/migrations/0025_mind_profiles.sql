-- The Mind's definition, written once under a live space-wide `admin` grant, and the one primary
-- Subject the production contract binds to it. A Mind without a row is an unfinished setup; the
-- row is never rewritten, so a second save with other content is refused instead of overwriting
-- the definition a run pinned. Neither the row nor the Subject is a grant, and neither filters a
-- role: tags and the description describe the entity, they admit nothing.
CREATE TABLE mind_profiles (
    space_id       TEXT PRIMARY KEY CHECK (length(space_id) > 0),
    -- The canonical definition: name, tags, description and aliases as JCS bytes.
    profile_json   TEXT NOT NULL
                   CHECK (json_valid(profile_json) AND json_type(profile_json) = 'object'),
    profile_digest TEXT NOT NULL
                   CHECK (length(profile_digest) = 64
                          AND profile_digest NOT GLOB '*[^0-9a-f]*'),
    subject_id     TEXT NOT NULL CHECK (length(subject_id) > 0),
    created_at     TEXT NOT NULL,
    FOREIGN KEY (space_id) REFERENCES minds (space_id)
) WITHOUT ROWID;
