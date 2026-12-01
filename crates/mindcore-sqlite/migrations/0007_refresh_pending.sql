-- The derived refresh's durable obligation: one row per advanced target whose refresh is still
-- owed, the collection and entry id of the target and the version whose advance caused it.
--
-- The obligation is durable because an advance is committed in `projection_cursors` long before
-- anything refreshes the sources bound to it, and the walk that made it can end anywhere — a later
-- step refusing, an index read failing in the caller, a refresh refusing on the first of several
-- sources. A tally held in the call stack loses exactly those advances, and no later pass can see
-- them: the cursor already reads `Current`, so nothing re-triggers the refresh.
--
-- The row is written in the same transaction as the cursor advance — the point where an advance
-- becomes committed — so the two cannot disagree. It is deleted only when the refresh of that
-- target and that exact version succeeds, so a refusal leaves it for the next access to retry.
--
-- Separate from `0006` because that file is already applied on authorities that run this build:
-- SQLx verifies an applied migration's bytes, so appending here would refuse to open them.
CREATE TABLE projection_refresh_pending (
    collection TEXT NOT NULL CHECK (length(collection) > 0),
    entry_id   TEXT NOT NULL CHECK (length(entry_id) > 0),
    version    INTEGER NOT NULL CHECK (version >= 1),
    PRIMARY KEY (collection, entry_id)
) WITHOUT ROWID;
