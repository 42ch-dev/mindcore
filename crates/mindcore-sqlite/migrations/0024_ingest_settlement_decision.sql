-- The one settlement decision a proposal was staged under, kept as producer metadata. A resumed
-- pass replays that decision through the existing authorized review operation instead of asking the
-- policy again, and the rationale a drop carries survives a receipt recovered after the proposal
-- row was never written. The review receipt stays the write authority for the outcome, the record
-- ids and the candidate; this column only says what the producer asked for.
ALTER TABLE ingest_proposals ADD COLUMN decision_json TEXT
    CHECK (decision_json IS NULL
           OR (json_valid(decision_json) AND json_type(decision_json) = 'object'));
