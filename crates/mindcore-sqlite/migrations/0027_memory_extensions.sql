-- Persist opaque caller and application `extensions` maps on memory candidates and retained
-- records so values supplied at capture survive review (promote and fragment) and readback
-- through recall, record reads, and candidate reads.
--
-- Existing rows written before this migration default to `'{}'`, preserving every v1 row and
-- read outcome without rewriting stored payloads.
ALTER TABLE memory_candidates ADD COLUMN extensions_json TEXT NOT NULL DEFAULT '{}'
    CHECK (json_valid(extensions_json) AND json_type(extensions_json) = 'object');

ALTER TABLE memory_records ADD COLUMN extensions_json TEXT NOT NULL DEFAULT '{}'
    CHECK (json_valid(extensions_json) AND json_type(extensions_json) = 'object');
