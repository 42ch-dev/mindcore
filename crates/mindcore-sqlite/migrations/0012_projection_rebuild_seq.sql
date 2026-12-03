-- Every projection replacement is one rebuild event, even when it leaves the version, the commit
-- and the compiler unchanged (a same-version rebuild) or restores rows an earlier rebuild
-- displaced. The per-document counter makes that event observable to readers who must tell
-- "nothing changed" from "changed back": the S6 layered search reads its candidate sections twice
-- around the ranking statement and hashes this stamp, so any rebuild under the ranking read
-- refuses the read instead of answering rows the ranking statement never saw.
ALTER TABLE projection_cursors ADD COLUMN rebuild_seq INTEGER NOT NULL DEFAULT 0;
