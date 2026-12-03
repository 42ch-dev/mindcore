-- The shared-collection authorization rows OD-10's admitted read set reads (`shared-knowledge-
-- read-authority.md`): a Mind's read set names its own registered collection and only those
-- shared containers a row explicitly grants that space, under the caller's live `knowledge_read`
-- grant. There is no default: no row, no shared read. The rows are authority data, so they live
-- beside the grants and minds tables in the tenant authority database, and like those tables they
-- carry no tenant column — the tenant key is the database file.
CREATE TABLE shared_collection_access (
    collection TEXT NOT NULL CHECK (length(collection) > 0),
    space_id   TEXT NOT NULL CHECK (length(space_id) > 0),
    PRIMARY KEY (collection, space_id)
) WITHOUT ROWID;
