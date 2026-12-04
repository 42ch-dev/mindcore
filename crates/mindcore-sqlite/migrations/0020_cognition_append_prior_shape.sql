-- no-transaction
-- Widen the dedicated-append classification by one class. `3` says the cognition module was
-- absent while the `modules` member itself was present (even if empty); `1` keeps meaning the
-- whole `modules` member was absent. A replay of the revision before the first append needs that
-- difference to decide whether an emptied `modules` member is restored or removed, and the two
-- post-append payloads are otherwise identical.
--
-- SQLite cannot widen a CHECK in place, so the table is rebuilt with its rows copied verbatim:
-- no record changes `append_seq`, `record_id`, `payload` or its existing shape, and nothing else
-- is recomputed. The rebuild must run with foreign keys off because `knowledge_entries` names
-- `cognition_records` in its `cognition_head_seq` foreign key, and `PRAGMA foreign_keys` is a
-- no-op inside a transaction; the file therefore opts out of the migrator's transaction, brackets
-- its own, and restores the connection setting afterwards. Dropping a parent table under
-- enforcement would have to delete rows the referencing table still names.
--
-- `knowledge_entries_capture_revision` reads `cognition_records`, and SQLite recompiles every
-- trigger that names a renamed table, so the trigger is dropped before the rebuild and restored
-- with the exact definition from `0001_init.sql` afterwards.
PRAGMA foreign_keys = OFF;

BEGIN;

DROP TRIGGER knowledge_entries_capture_revision;

CREATE TABLE cognition_records_v20 (
  collection TEXT NOT NULL,
  entry_id   TEXT NOT NULL,
  append_seq INTEGER NOT NULL CHECK (append_seq > 0),
  record_id  TEXT NOT NULL,
  payload    TEXT NOT NULL,
  append_prior_shape INTEGER CHECK (append_prior_shape IN (0, 1, 2, 3)),
  PRIMARY KEY (collection, entry_id, append_seq),
  UNIQUE (collection, entry_id, record_id),
  FOREIGN KEY (collection, entry_id) REFERENCES knowledge_entries (collection, entry_id)
);

INSERT INTO cognition_records_v20
  (collection, entry_id, append_seq, record_id, payload, append_prior_shape)
SELECT collection, entry_id, append_seq, record_id, payload, append_prior_shape
FROM cognition_records;

DROP TABLE cognition_records;

ALTER TABLE cognition_records_v20 RENAME TO cognition_records;

CREATE TRIGGER knowledge_entries_capture_revision
BEFORE UPDATE OF revision ON knowledge_entries
WHEN NEW.revision <> OLD.revision
 AND NOT (
   NEW.cognition_head_seq IS COALESCE(OLD.cognition_head_seq, 0) + 1
   AND (
     SELECT append_prior_shape FROM cognition_records
     WHERE collection = OLD.collection
       AND entry_id = OLD.entry_id
       AND append_seq = NEW.cognition_head_seq
   ) IS NOT NULL
 )
BEGIN
  INSERT INTO knowledge_entry_revisions
    (collection, entry_id, revision, payload, cognition_head_seq, recorded_at)
  VALUES
    (OLD.collection, OLD.entry_id, OLD.revision, OLD.payload, OLD.cognition_head_seq, OLD.updated_at);
END;

COMMIT;

PRAGMA foreign_keys = ON;
