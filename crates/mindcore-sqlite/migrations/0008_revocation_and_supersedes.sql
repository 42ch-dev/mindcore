-- Revocation, the store-level knowledge revision counter and the source-first Supersedes index.
--
-- `revoked_at` is a storage-owned liveness marker beside `superseded_by`: a Fact can be withdrawn
-- without a successor, a submitted payload can neither set nor clear it, and the live predicate
-- becomes `superseded_by IS NULL AND revoked_at IS NULL` at every read site. The partial live index
-- is rebuilt on the wider predicate, so the live listing still reads only live rows.
--
-- `knowledge_rev` is one store-level counter, not a per-row revision: a watermark taken before a
-- revocation must not reproduce after it, and the revocation advances this counter. The revision
-- trigger of `0001_init.sql` is the precedent, because `write_entry` has several callers and no
-- single one may own the bump: an insert and any revision-changing update advance it, so a create,
-- a full put, a supersession and a revocation all move it.
--
-- `supersedes_index` is derived from the retained lineage records and keyed by the source section a
-- `Supersedes` binding overturns, because the read predicate asks it for a section's suppression,
-- never for its target's successors. A same-document binding (target `None`) indexes its own
-- document as the target, so the row always names the successor section.
--
-- `idx_minds_carrier` serves the carrier-registration guard: it asks `minds` for one entry id in
-- one collection on every entry write, and the registry's primary key (the space) offers no prefix
-- for that lookup.
--
-- Separate from `0007` because that file is already applied on authorities that run this build:
-- SQLx verifies an applied migration's bytes, so appending here would refuse to open them.

ALTER TABLE knowledge_entries ADD COLUMN revoked_at TEXT;

DROP INDEX idx_knowledge_entries_live;
CREATE INDEX idx_knowledge_entries_live
  ON knowledge_entries (collection, entry_id)
  WHERE superseded_by IS NULL AND revoked_at IS NULL;

CREATE TABLE knowledge_rev (
  id  INTEGER PRIMARY KEY CHECK (id = 1),
  rev INTEGER NOT NULL CHECK (rev >= 0)
);

-- Start at what the store already holds: a populated authority is not mistaken for an untouched
-- one, and every later write moves the counter on from here.
INSERT INTO knowledge_rev (id, rev) SELECT 1, COUNT(*) FROM knowledge_entries;

CREATE TRIGGER knowledge_rev_after_insert
AFTER INSERT ON knowledge_entries
BEGIN
  UPDATE knowledge_rev SET rev = rev + 1 WHERE id = 1;
END;

CREATE TRIGGER knowledge_rev_after_revision
AFTER UPDATE OF revision ON knowledge_entries
WHEN NEW.revision <> OLD.revision
BEGIN
  UPDATE knowledge_rev SET rev = rev + 1 WHERE id = 1;
END;

CREATE TABLE supersedes_index (
  source_collection TEXT NOT NULL CHECK (length(source_collection) > 0),
  source_entry_id   TEXT NOT NULL CHECK (length(source_entry_id) > 0),
  source_section_id TEXT NOT NULL CHECK (length(source_section_id) > 0),
  binding_id        TEXT NOT NULL CHECK (length(binding_id) > 0),
  target_collection TEXT NOT NULL CHECK (length(target_collection) > 0),
  target_entry_id   TEXT NOT NULL CHECK (length(target_entry_id) > 0),
  target_section_id TEXT NOT NULL CHECK (length(target_section_id) > 0),
  PRIMARY KEY (source_collection, source_entry_id, source_section_id, binding_id)
) WITHOUT ROWID;

-- The carrier-registration guard asks whether one entry id is the registered carrier of the
-- Mind's collection on every entry write. `minds`'s primary key is the space, so that lookup has
-- no usable prefix without this index and would walk the whole registry.
CREATE INDEX idx_minds_carrier
  ON minds (knowledge_collection, carrier_entry_id);
