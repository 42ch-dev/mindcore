-- The high-water mark of the per-document rebuild stamp (`0012`), in a table the rebuild's drop
-- never takes: `entry::rebuild` drops `projection_cursors` together with the projection rows and
-- replays, and a replayed cursor that restarted its stamp would repeat values an earlier read had
-- already hashed, hiding an A→B→A move behind matching digests. Every replacement draws
-- `seq + 1` from this row and stamps its cursor with it, so stamps strictly increase across
-- drops; the seed keeps that true for authorities that already carry stamps.
CREATE TABLE projection_rebuild_water (
    id  INTEGER PRIMARY KEY CHECK (id = 1),
    seq INTEGER NOT NULL CHECK (seq >= 0)
);
INSERT INTO projection_rebuild_water (id, seq)
SELECT 1, COALESCE((SELECT MAX(rebuild_seq) FROM projection_cursors), 0);
