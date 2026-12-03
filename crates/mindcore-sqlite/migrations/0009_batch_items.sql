-- The product producer journal: one row per non-skipped item of a Facts or Cognition batch.
--
-- Only the two families whose boundary answers no request receipt keep rows here. A document is
-- attributed by the write gate's own receipt (`write_intents`, 0003) and a Memory item by its
-- idempotency receipt (`memory_receipts`, 0001); a row for either would be a second record of a
-- fact those tables already own.
--
-- The tenant key is the database file, as in 0003: no tenant column, one authority database per
-- tenant, and a handle that names one tenant cannot reach another's rows.
CREATE TABLE batch_items (
    principal_id     TEXT NOT NULL CHECK (length(principal_id) > 0),
    -- The Mind the batch writes. One tenant database holds every Mind, so the scope is part of
    -- the key exactly as it is part of a memory grant's.
    scope_id         TEXT NOT NULL CHECK (length(scope_id) > 0),
    family           TEXT NOT NULL CHECK (family IN ('facts', 'cognition')),
    batch_id         TEXT NOT NULL CHECK (length(batch_id) BETWEEN 1 AND 128),
    correction_round INTEGER NOT NULL CHECK (correction_round >= 0),
    -- Declared list position, 0-based; a skipped item leaves a gap because it keeps no row.
    position         INTEGER NOT NULL CHECK (position >= 0),
    -- The caller's item id. Unique inside one batch: the request id derives from it.
    item_id          TEXT NOT NULL CHECK (length(item_id) BETWEEN 1 AND 128),
    -- The derived per-item request id: 'b.' + 64 hex, 66 bytes.
    request_id       TEXT NOT NULL CHECK (length(request_id) BETWEEN 1 AND 128),
    -- The item's operation digest.
    item_digest      TEXT NOT NULL
                     CHECK (length(item_digest) = 64
                            AND item_digest NOT GLOB '*[^0-9a-f]*'),
    -- The batch's item_list_digest, identical on every row of one batch.
    list_digest      TEXT NOT NULL
                     CHECK (length(list_digest) = 64
                            AND list_digest NOT GLOB '*[^0-9a-f]*'),
    state            TEXT NOT NULL
                     CHECK (state IN ('prepared', 'settled', 'refused',
                                      'conflict', 'unconfirmed')),
    -- Family-specific: what `prepared` expects, then what the boundary answered.
    evidence         TEXT NOT NULL
                     CHECK (json_valid(evidence) AND json_type(evidence) = 'object'),
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL,
    PRIMARY KEY (principal_id, scope_id, family, batch_id, correction_round, position),
    UNIQUE (principal_id, scope_id, family, batch_id, correction_round, item_id)
) WITHOUT ROWID;
