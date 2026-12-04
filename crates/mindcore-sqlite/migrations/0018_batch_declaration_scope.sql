-- The batch declaration's gate-request uniqueness becomes Mind-scoped.
--
-- 0017 made a write intent one Mind's operation, so one principal may hold the same request id in
-- two Minds as two operations. The declaration's unique gate request id followed the intent's old
-- principal-wide key and would refuse the second Mind's batch before the gate's own record was
-- even read. Uniqueness is now `(principal_id, scope_id, gate_request_id)`: two Minds of one
-- principal declare independently, while the same Mind still binds one declaration per gate
-- request and never adopts another Mind's bytes.
--
-- The table's other key and every column stay as declared in 0010.
ALTER TABLE batch_declarations RENAME TO batch_declarations_principal_wide;

CREATE TABLE batch_declarations (
    principal_id     TEXT NOT NULL CHECK (length(principal_id) > 0),
    scope_id         TEXT NOT NULL CHECK (length(scope_id) > 0),
    batch_id         TEXT NOT NULL CHECK (length(batch_id) BETWEEN 1 AND 128),
    correction_round INTEGER NOT NULL CHECK (correction_round >= 0),
    request_digest   TEXT NOT NULL CHECK (length(request_digest) = 64),
    gate_request_id  TEXT NOT NULL CHECK (length(gate_request_id) BETWEEN 1 AND 128),
    mechanism        TEXT NOT NULL CHECK (mechanism IN ('gate', 'sequence')),
    created_at       TEXT NOT NULL,
    PRIMARY KEY (principal_id, scope_id, batch_id, correction_round),
    UNIQUE (principal_id, scope_id, gate_request_id)
) WITHOUT ROWID;

INSERT INTO batch_declarations (
    principal_id, scope_id, batch_id, correction_round, request_digest, gate_request_id,
    mechanism, created_at
)
SELECT
    principal_id, scope_id, batch_id, correction_round, request_digest, gate_request_id,
    mechanism, created_at
FROM batch_declarations_principal_wide;

DROP TABLE batch_declarations_principal_wide;
