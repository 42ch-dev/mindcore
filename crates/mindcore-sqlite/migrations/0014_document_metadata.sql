-- The declared document metadata a layer card carries.
--
-- `kind` and `tags` are the compiler's `MetadataCard` fields (`2026-11-27-canonical-knowledge-format.md`);
-- `byte_size` is the pinned version's own length. They live in the projection so an L0/L1 card is
-- built from derived rows and never from a Git read. A document with no metadata card keeps a NULL
-- `kind` and an empty tag array, and a rebuild replays exactly the values the step wrote.
ALTER TABLE document_index ADD COLUMN kind TEXT;

ALTER TABLE document_index ADD COLUMN tags TEXT NOT NULL DEFAULT '[]'
    CHECK (json_valid(tags) AND json_type(tags) = 'array');

ALTER TABLE document_index ADD COLUMN byte_size INTEGER NOT NULL DEFAULT 0
    CHECK (byte_size >= 0);

-- A projection that was already current before this migration has index rows without the three
-- fields above, and catch-up would answer `Current` for it and never refresh them. Mark every
-- cursor not ready: the next catch-up reindexes each head from its pinned bytes (the reindex plan),
-- so a card is never served from the migration's defaults.
UPDATE projection_cursors SET index_ready = 0;
