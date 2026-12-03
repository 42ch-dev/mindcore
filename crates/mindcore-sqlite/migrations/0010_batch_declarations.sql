-- The durable declaration of a document batch identity.
--
-- The batch gate's own identity record is its write intent: one request per batch, one
-- `request_digest` over the declared list and fence, so a replay with other bytes is
-- `IDEMPOTENCY_CONFLICT` before anything publishes. A sequential fallback has no such single
-- record — it writes one document put per item — so both mechanisms bind the declaration here
-- first and refuse a changed one before any write. `mechanism` names the runner that bound the
-- identity: the other mechanism refuses it by name, so a set is never run twice over. The first
-- declaration after an upgrade is coordinated with the batch's existing write intent in the same
-- transaction: other bytes refuse, equal bytes are adopted. `gate_request_id` is the batch's own
-- gate request id, so an admission for that request consults this row in its own transaction and
-- refuses while the declaration names the sequential fallback — the gate cannot re-acquire an
-- identity the sequence owns. This is a declaration, not item attribution: every document item is
-- still attributed by the gate's own receipt, and no document item keeps a row.
--
-- The tenant key is the database file, as in 0003 and 0009: no tenant column, one authority
-- database per tenant, and a handle that names one tenant cannot reach another's rows.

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
    -- The gate request id hashes the identity without the principal, so uniqueness is
    -- principal-qualified: two authorized principals of one tenant that choose the same batch id
    -- declare two independent batches, and neither collides on the other's row.
    UNIQUE (principal_id, gate_request_id)
) WITHOUT ROWID;
