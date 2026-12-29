-- Identity-partitioned vector caches for document sections and knowledge entries.
--
-- `vectors` was a derived cache keyed by section alone (0005), so only one embedding identity
-- could exist per section. It is rebuilt with the section fingerprint and the canonical
-- `identity_hash` in the key; the old derived rows are disposable and dropped. A stored section
-- vector is usable only while its fingerprint matches the projected section's fingerprint.
-- `knowledge_vectors` is the matching cache for knowledge entries, keyed by entry and identity
-- with the entry revision as freshness. Both mirror `memory_embedding_vectors` (0001): integer
-- revision/dimension checks and a blob length equal to four bytes per dimension.

DROP TABLE vectors;

CREATE TABLE vectors (
    collection          TEXT NOT NULL CHECK (length(collection) > 0),
    entry_id            TEXT NOT NULL CHECK (length(entry_id) > 0),
    section_id          TEXT NOT NULL CHECK (length(section_id) > 0),
    section_fingerprint TEXT NOT NULL CHECK (length(section_fingerprint) = 32),
    identity_hash       TEXT NOT NULL CHECK (length(identity_hash) > 0),
    provider            TEXT NOT NULL CHECK (length(provider) > 0),
    model               TEXT NOT NULL CHECK (length(model) > 0),
    model_version       TEXT NOT NULL CHECK (length(model_version) > 0),
    -- `INTEGER` affinity keeps a fractional value as REAL, so `typeof` enforces integral storage.
    dimensions          INTEGER NOT NULL
                        CHECK (typeof(dimensions) = 'integer' AND dimensions > 0),
    embedding           BLOB NOT NULL
                        CHECK (typeof(embedding) = 'blob' AND length(embedding) = 4 * dimensions),
    PRIMARY KEY (collection, entry_id, section_id, identity_hash)
) WITHOUT ROWID;

CREATE INDEX vectors_identity ON vectors (identity_hash);

CREATE TABLE knowledge_vectors (
    collection    TEXT NOT NULL CHECK (length(collection) > 0),
    entry_id      TEXT NOT NULL CHECK (length(entry_id) > 0),
    identity_hash TEXT NOT NULL CHECK (length(identity_hash) > 0),
    revision      INTEGER NOT NULL
                  CHECK (typeof(revision) = 'integer' AND revision > 0),
    provider_id   TEXT NOT NULL CHECK (length(provider_id) > 0),
    model_id      TEXT NOT NULL CHECK (length(model_id) > 0),
    model_version TEXT NOT NULL CHECK (length(model_version) > 0),
    dim           INTEGER NOT NULL CHECK (typeof(dim) = 'integer' AND dim > 0),
    embedding     BLOB NOT NULL
                  CHECK (typeof(embedding) = 'blob' AND length(embedding) = 4 * dim),
    PRIMARY KEY (collection, entry_id, identity_hash)
) WITHOUT ROWID;

CREATE INDEX knowledge_vectors_identity ON knowledge_vectors (identity_hash);
