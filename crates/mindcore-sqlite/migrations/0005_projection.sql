-- The projection's disposable rows: one tenant authority database holds them beside the
-- authoritative state they are derived from.
--
-- Nothing here is an authority. Every row is a function of a document's chain at a compiler
-- version and may be dropped and replayed (`projection-engine.md` §1.1, §5.3). The names live in
-- `DERIVED_SET` in `src/projection.rs`; `finding_review_decisions`, `write_intents`, receipts and
-- claims are excluded from that constant by construction.
--
-- Like 0003, these tables carry no tenant column: the tenant key is the database file.

-- ── One row per (collection, entry) at its projected version ──
-- The document-level row the cursor's version names: canonical path, version, the commit that
-- carries it, the compiler that produced it, how many sections it has, and the document's span
-- digest.
CREATE TABLE documents (
    collection    TEXT NOT NULL CHECK (length(collection) > 0),
    entry_id      TEXT NOT NULL CHECK (length(entry_id) > 0),
    path          TEXT NOT NULL,
    version       INTEGER NOT NULL CHECK (version >= 1),
    commit_sha    TEXT NOT NULL CHECK (length(commit_sha) = 40),
    compiler      TEXT NOT NULL CHECK (length(compiler) > 0),
    section_count INTEGER NOT NULL CHECK (section_count >= 0),
    span_digest   TEXT NOT NULL CHECK (length(span_digest) = 32),
    PRIMARY KEY (collection, entry_id)
) WITHOUT ROWID;

-- ── One row per compiled section ──
-- `byte_start`/`byte_end` are the half-open byte range in the source document; `span_digest` is
-- BLAKE3-128 of those bytes and `fingerprint` is BLAKE3-128 of the normalised body, the pair the
-- drift classification compares.
CREATE TABLE sections (
    collection  TEXT NOT NULL CHECK (length(collection) > 0),
    entry_id    TEXT NOT NULL CHECK (length(entry_id) > 0),
    section_id  TEXT NOT NULL CHECK (length(section_id) > 0),
    kind        TEXT NOT NULL CHECK (length(kind) > 0),
    byte_start  INTEGER NOT NULL CHECK (byte_start >= 0),
    byte_end    INTEGER NOT NULL CHECK (byte_end >= byte_start),
    title       TEXT NOT NULL,
    span_digest TEXT NOT NULL CHECK (length(span_digest) = 32),
    fingerprint TEXT NOT NULL CHECK (length(fingerprint) = 32),
    PRIMARY KEY (collection, entry_id, section_id)
) WITHOUT ROWID;

-- ── Document-level lexical input ──
-- `tokens` is the token set with positions: one JSON object per token, value an ascending position
-- array — {"policy": [0, 7], …}.
CREATE TABLE document_index (
    collection TEXT NOT NULL CHECK (length(collection) > 0),
    entry_id   TEXT NOT NULL CHECK (length(entry_id) > 0),
    title      TEXT NOT NULL,
    summary    TEXT NOT NULL,
    tokens     TEXT NOT NULL CHECK (json_valid(tokens) AND json_type(tokens) = 'object'),
    PRIMARY KEY (collection, entry_id)
) WITHOUT ROWID;

-- ── Section-level lexical input ──
-- The section's own text and its token positions, in the same encoding as `document_index`.
CREATE TABLE section_index (
    collection TEXT NOT NULL CHECK (length(collection) > 0),
    entry_id   TEXT NOT NULL CHECK (length(entry_id) > 0),
    section_id TEXT NOT NULL CHECK (length(section_id) > 0),
    text       TEXT NOT NULL,
    tokens     TEXT NOT NULL CHECK (json_valid(tokens) AND json_type(tokens) = 'object'),
    PRIMARY KEY (collection, entry_id, section_id)
) WITHOUT ROWID;

-- ── One vector row per section, under one embedding identity ──
-- Written only when an embedding provider exists; `embedding` is little-endian IEEE 754 binary32
-- with no header, the shape `memory_embedding_vectors` uses.
CREATE TABLE vectors (
    collection    TEXT NOT NULL CHECK (length(collection) > 0),
    entry_id      TEXT NOT NULL CHECK (length(entry_id) > 0),
    section_id    TEXT NOT NULL CHECK (length(section_id) > 0),
    provider      TEXT NOT NULL CHECK (length(provider) > 0),
    model         TEXT NOT NULL CHECK (length(model) > 0),
    model_version TEXT NOT NULL CHECK (length(model_version) > 0),
    dimensions    INTEGER NOT NULL CHECK (dimensions > 0),
    embedding     BLOB NOT NULL
                  CHECK (typeof(embedding) = 'blob' AND length(embedding) = 4 * dimensions),
    PRIMARY KEY (collection, entry_id, section_id)
) WITHOUT ROWID;

-- ── One cursor per document ──
-- A cursor names exactly one document and exactly one version. The conditional update in
-- `src/projection.rs` fences on the exact triple (projected_version, projected_commit,
-- compiler_version); `index_ready` says whether that version's index rows were written with it.
CREATE TABLE projection_cursors (
    collection        TEXT NOT NULL CHECK (length(collection) > 0),
    entry_id          TEXT NOT NULL CHECK (length(entry_id) > 0),
    projected_version INTEGER NOT NULL CHECK (projected_version >= 1),
    projected_commit  TEXT NOT NULL CHECK (length(projected_commit) = 40),
    compiler_version  TEXT NOT NULL CHECK (length(compiler_version) > 0),
    index_ready       INTEGER NOT NULL CHECK (index_ready IN (0, 1)),
    PRIMARY KEY (collection, entry_id)
) WITHOUT ROWID;

-- The fence columns in version order, for the rebuild's and the desync scan's reads across
-- documents. The per-document lookup the CAS performs is the primary key, and every section-level
-- table is keyed on (collection, entry_id, …) first, so no second copy of that index exists.
CREATE INDEX idx_projection_cursors_fence
    ON projection_cursors (projected_version, projected_commit);

-- ── The compiler version the projection was last rebuilt for ──
-- A rebuild marker, not an epoch: it fences no write and never appears in a receipt.
CREATE TABLE projection_meta (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    updated_at TEXT NOT NULL
) WITHOUT ROWID;
