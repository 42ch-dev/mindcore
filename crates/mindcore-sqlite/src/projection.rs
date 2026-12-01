//! The projection's statement layer over one tenant authority database.
//!
//! Every row here is disposable: a function of a document's chain at a compiler version, droppable
//! and replayable (`projection-engine.md` §1.1). The names live in [`DERIVED_SET`]; authoritative
//! tables (`finding_review_decisions`, `write_intents`, receipts, claims) are absent from it by
//! construction, so a rebuild cannot reach one even by mistake.
//!
//! The step's shape is fixed by the fence (compass D12): [`replace_document`] opens one
//! `BEGIN IMMEDIATE`, runs the cursor's compare-and-swap **first**, and writes the document's
//! derived rows only when its `rows_affected` is `1`. Rows are therefore never written under a
//! fence that did not hold, and a lost fence commits nothing.
//!
//! The tables carry no tenant column — the database file is the tenant — so each function takes the
//! tenant's pool and nothing else selects rows. No store read happens here: the caller supplies the
//! compiled rows, so a file-store call is never issued while a transaction is open.

use spoke_operations::{spoke_reject, SpokeReject, SpokeRejectCode, SpokeResult};
use sqlx::sqlite::{Sqlite, SqliteConnection};
use sqlx::{AssertSqlSafe, Connection, Row, SqlitePool};

/// Unwrap a [`SpokeResult`], returning its refusal from the enclosing function.
///
/// `SpokeResult` carries no `Try`, so the unwrap is one macro instead of a match at each call —
/// the same shape `entry.rs` uses over the same envelope.
macro_rules! ok {
    ($result:expr) => {
        match $result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    };
}

/// The tables a rebuild drops, by name.
///
/// A name may be listed before its migration lands: the drop enumerates `sqlite_master` and takes
/// the intersection, so this list is safe on a tenant that has `0005` but not `0006` (compass D17).
/// The derived-views plan appends its three names when its migration lands.
pub const DERIVED_SET: &[&str] = &[
    "documents",
    "sections",
    "document_index",
    "section_index",
    "vectors",
    "projection_cursors",
    "projection_meta",
];

/// The one row per `(collection, entry)` at its projected version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentRow {
    pub collection: String,
    pub entry_id: String,
    pub path: String,
    pub version: u64,
    pub commit: String,
    pub compiler: String,
    /// BLAKE3-128 of the document's normalised bytes, as 32 lowercase hex.
    pub span_digest: String,
}

/// One compiled section: its identity, kind, byte range and the two digests drift compares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionRow {
    pub section_id: String,
    pub kind: String,
    pub byte_start: u64,
    pub byte_end: u64,
    pub title: String,
    pub span_digest: String,
    pub fingerprint: String,
}

/// The document-level lexical input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentIndexRow {
    pub title: String,
    pub summary: String,
    /// The token set with positions, encoded as one JSON object per token.
    pub tokens: String,
}

/// The section-level lexical input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionIndexRow {
    pub section_id: String,
    pub text: String,
    /// The token set with positions, encoded as one JSON object per token.
    pub tokens: String,
}

/// One section's embedding under one serving identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VectorRow {
    pub section_id: String,
    pub provider: String,
    pub model: String,
    pub model_version: String,
    pub dimensions: u64,
    /// Little-endian IEEE 754 binary32 components, `4 * dimensions` bytes.
    pub embedding: Vec<u8>,
}

/// A cursor's predecessor triple: what a step compares itself against.
///
/// All three fields are in the compare set. Version alone would let a same-version,
/// different-commit writer through, and a set without `compiler_version` would let a rebuild and an
/// apply overwrite each other at one version without being noticed (compass D12).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CursorFence {
    pub version: u64,
    pub commit: String,
    pub compiler: String,
}

/// One document's cursor: the version whose rows are in place, and how they were produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub version: u64,
    pub commit: String,
    pub compiler: String,
    /// Whether that version's index rows were written in the same step.
    pub index_ready: bool,
}

impl Cursor {
    /// This cursor as the fence a later step compares against.
    pub fn fence(&self) -> CursorFence {
        CursorFence {
            version: self.version,
            commit: self.commit.clone(),
            compiler: self.compiler.clone(),
        }
    }
}

/// One document's whole derived set, as a step writes or a rebuild replays it.
///
/// The collection and entry id come from `document`; `vectors` holds only sections an embedding
/// provider produced, so it may be empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionRows {
    pub document: DocumentRow,
    pub sections: Vec<SectionRow>,
    pub document_index: Option<DocumentIndexRow>,
    pub section_index: Vec<SectionIndexRow>,
    pub vectors: Vec<VectorRow>,
}

/// One document's stored rows, as a read or a rebuild proof sees them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredProjection {
    pub document: DocumentRow,
    pub sections: Vec<SectionRow>,
    pub document_index: Option<DocumentIndexRow>,
    pub section_index: Vec<SectionIndexRow>,
    pub vectors: Vec<VectorRow>,
    pub cursor: Option<Cursor>,
}

/// One document's whole derived set, read at one snapshot.
///
/// The six statements run inside one `BEGIN DEFERRED` transaction on one connection, so a
/// replacement committed by another process between them is never half-visible: the caller sees
/// every row of one version or the state that preceded it, never old documents beside new sections.
///
/// `None` when the document has no projected row.
pub async fn read_document(
    pool: &SqlitePool,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<Option<StoredProjection>> {
    let mut conn = match pool.acquire().await {
        Ok(conn) => conn,
        Err(error) => return storage("a connection could not be taken from the pool", &error),
    };
    let mut tx = match conn.begin_with("BEGIN DEFERRED").await {
        Ok(tx) => tx,
        Err(error) => return storage("the projection read could not be started", &error),
    };
    let stored = match read_document_in(&mut tx, collection, entry_id).await {
        SpokeResult::Ok(stored) => stored,
        SpokeResult::Reject(reject) => {
            let _ = tx.rollback().await;
            return SpokeResult::Reject(reject);
        }
    };
    if let Err(error) = tx.rollback().await {
        return storage("the projection read could not be ended", &error);
    }
    SpokeResult::Ok(stored)
}

/// One document's whole derived set, inside the caller's transaction.
///
/// Every statement takes the caller's connection, so a caller holding a transaction reads one
/// snapshot regardless of what another process commits between the statements.
pub async fn read_document_in(
    conn: &mut SqliteConnection,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<Option<StoredProjection>> {
    let document = sqlx::query(
        "SELECT collection, entry_id, path, version, commit_sha, compiler, span_digest \
         FROM documents WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(&mut *conn)
    .await;
    let document = match document {
        Ok(row) => row,
        Err(error) => return storage("the projected document could not be read", &error),
    };
    let Some(row) = document else {
        return SpokeResult::Ok(None);
    };
    let document = DocumentRow {
        collection: row.get(0),
        entry_id: row.get(1),
        path: row.get(2),
        version: ok!(version(row.get::<i64, _>(3))),
        commit: row.get(4),
        compiler: row.get(5),
        span_digest: row.get(6),
    };

    let sections = match sqlx::query(
        "SELECT section_id, kind, byte_start, byte_end, title, span_digest, fingerprint \
         FROM sections WHERE collection = ? AND entry_id = ? ORDER BY byte_start, section_id",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_all(&mut *conn)
    .await
    {
        Ok(rows) => rows,
        Err(error) => return storage("the projected sections could not be read", &error),
    };
    let mut section_rows = Vec::with_capacity(sections.len());
    for row in &sections {
        section_rows.push(SectionRow {
            section_id: row.get(0),
            kind: row.get(1),
            byte_start: ok!(offset(row.get::<i64, _>(2), "byte_start")),
            byte_end: ok!(offset(row.get::<i64, _>(3), "byte_end")),
            title: row.get(4),
            span_digest: row.get(5),
            fingerprint: row.get(6),
        });
    }

    let document_index = match sqlx::query(
        "SELECT title, summary, tokens FROM document_index \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(&mut *conn)
    .await
    {
        Ok(Some(row)) => Some(DocumentIndexRow {
            title: row.get(0),
            summary: row.get(1),
            tokens: row.get(2),
        }),
        Ok(None) => None,
        Err(error) => return storage("the document index could not be read", &error),
    };

    let section_index = match sqlx::query(
        "SELECT section_id, text, tokens FROM section_index \
         WHERE collection = ? AND entry_id = ? ORDER BY section_id",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_all(&mut *conn)
    .await
    {
        Ok(rows) => rows
            .iter()
            .map(|row| SectionIndexRow {
                section_id: row.get(0),
                text: row.get(1),
                tokens: row.get(2),
            })
            .collect(),
        Err(error) => return storage("the section index could not be read", &error),
    };

    let vectors = match sqlx::query(
        "SELECT section_id, provider, model, model_version, dimensions, embedding \
         FROM vectors WHERE collection = ? AND entry_id = ? ORDER BY section_id",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_all(&mut *conn)
    .await
    {
        Ok(rows) => {
            let mut vectors = Vec::with_capacity(rows.len());
            for row in &rows {
                vectors.push(VectorRow {
                    section_id: row.get(0),
                    provider: row.get(1),
                    model: row.get(2),
                    model_version: row.get(3),
                    dimensions: ok!(offset(row.get::<i64, _>(4), "dimensions")),
                    embedding: row.get(5),
                });
            }
            vectors
        }
        Err(error) => return storage("the projected vectors could not be read", &error),
    };

    let cursor = match sqlx::query(
        "SELECT projected_version, projected_commit, compiler_version, index_ready \
         FROM projection_cursors WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(&mut *conn)
    .await
    {
        Ok(Some(row)) => Some(Cursor {
            version: ok!(version(row.get::<i64, _>(0))),
            commit: row.get(1),
            compiler: row.get(2),
            index_ready: row.get::<i64, _>(3) == 1,
        }),
        Ok(None) => None,
        Err(error) => return storage("the projection cursor could not be read", &error),
    };

    SpokeResult::Ok(Some(StoredProjection {
        document,
        sections: section_rows,
        document_index,
        section_index,
        vectors,
        cursor,
    }))
}

/// One document's cursor, or `None` when it has never been projected.
///
/// Reads `projection_cursors` by its own key rather than through the document row: a cursor whose
/// derived rows were dropped — the state a rebuild starts from — still answers here, and the
/// classification it feeds must see it.
pub async fn read_cursor(
    pool: &SqlitePool,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<Option<Cursor>> {
    let row = sqlx::query(
        "SELECT projected_version, projected_commit, compiler_version, index_ready \
         FROM projection_cursors WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(pool)
    .await;
    match row {
        Ok(Some(row)) => SpokeResult::Ok(Some(Cursor {
            version: ok!(version(row.get::<i64, _>(0))),
            commit: row.get(1),
            compiler: row.get(2),
            index_ready: row.get::<i64, _>(3) == 1,
        })),
        Ok(None) => SpokeResult::Ok(None),
        Err(error) => storage("the projection cursor could not be read", &error),
    }
}

/// Advance one document's cursor through its fence, inside the caller's transaction.
///
/// `predecessor` is the triple the caller last read: the update matches it exactly and reports
/// whether it held. `None` admits the cursor with no predecessor — the first projection of a
/// document, which has nothing that could have been lost.
///
/// A held fence is not by itself permission to write: the caller gates its row write on this
/// answer, so a lost fence leaves the transaction with nothing in it.
pub async fn advance_cursor(
    conn: &mut SqliteConnection,
    document: (&str, &str),
    predecessor: Option<&CursorFence>,
    next: &Cursor,
) -> SpokeResult<bool> {
    let (collection, entry_id) = document;
    let next_version = ok!(stored_integer(next.version, "version"));
    let index_ready = i64::from(next.index_ready);
    let held = match predecessor {
        None => sqlx::query(
            "INSERT INTO projection_cursors \
             (collection, entry_id, projected_version, projected_commit, compiler_version, \
              index_ready) \
             VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (collection, entry_id) DO NOTHING",
        )
        .bind(collection)
        .bind(entry_id)
        .bind(next_version)
        .bind(&next.commit)
        .bind(&next.compiler)
        .bind(index_ready)
        .execute(&mut *conn)
        .await
        .map(|result| result.rows_affected() == 1),
        Some(fence) => {
            let fence_version = ok!(stored_integer(fence.version, "projected_version"));
            sqlx::query(
                "UPDATE projection_cursors SET projected_version = ?, projected_commit = ?, \
                 compiler_version = ?, index_ready = ? \
                 WHERE collection = ? AND entry_id = ? AND projected_version = ? \
                   AND projected_commit = ? AND compiler_version = ?",
            )
            .bind(next_version)
            .bind(&next.commit)
            .bind(&next.compiler)
            .bind(index_ready)
            .bind(collection)
            .bind(entry_id)
            .bind(fence_version)
            .bind(&fence.commit)
            .bind(&fence.compiler)
            .execute(&mut *conn)
            .await
            .map(|result| result.rows_affected() == 1)
        }
    };
    match held {
        Ok(held) => SpokeResult::Ok(held),
        Err(error) => storage("the projection cursor could not be advanced", &error),
    }
}

/// Replace one document's derived set in one transaction, gated on its cursor's fence.
///
/// The fence runs first and its `rows_affected` decides the rest (compass D12): held, the set is
/// deleted and rewritten and the cursor advanced in the same commit; lost, the transaction writes
/// nothing and answers `false`. `predecessor` is `None` for a document's first projection.
///
/// No file-store call is issued here — the caller supplies the compiled rows — so the pool's single
/// connection is never held across store I/O.
pub async fn replace_document(
    pool: &SqlitePool,
    predecessor: Option<&CursorFence>,
    rows: &ProjectionRows,
) -> SpokeResult<bool> {
    let document = &rows.document;
    let next = Cursor {
        version: document.version,
        commit: document.commit.clone(),
        compiler: document.compiler.clone(),
        index_ready: index_ready(rows),
    };
    let mut tx = match pool.begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        Err(error) => return storage("the projection transaction could not be started", &error),
    };

    let held = match advance_cursor(
        &mut tx,
        (&document.collection, &document.entry_id),
        predecessor,
        &next,
    )
    .await
    {
        SpokeResult::Ok(held) => held,
        SpokeResult::Reject(reject) => return rollback(tx, Some(reject)).await,
    };
    if !held {
        return rollback(tx, None).await;
    }
    if let SpokeResult::Reject(reject) = write_rows(&mut tx, rows).await {
        return rollback(tx, Some(reject)).await;
    }
    match tx.commit().await {
        Ok(()) => SpokeResult::Ok(true),
        Err(error) => storage("the projection transaction could not be committed", &error),
    }
}

/// Whether this step wrote the version's index rows.
///
/// The column means "the index rows for that version were written in the same step" (§1.2), not
/// "the step committed": a document whose index cannot be computed leaves the lexical channel
/// unready, and a search must not treat it as projected.
fn index_ready(rows: &ProjectionRows) -> bool {
    rows.document_index.is_some() && (rows.sections.is_empty() || !rows.section_index.is_empty())
}

/// Write one document's derived rows as its current set, inside the caller's transaction.
///
/// The delete makes the write a replacement rather than an accumulation: a section this version
/// dropped leaves no row behind, and a vector for it is not kept either.
async fn write_rows(conn: &mut SqliteConnection, rows: &ProjectionRows) -> SpokeResult<()> {
    let document = &rows.document;
    for statement in [
        "DELETE FROM documents WHERE collection = ?1 AND entry_id = ?2",
        "DELETE FROM sections WHERE collection = ?1 AND entry_id = ?2",
        "DELETE FROM document_index WHERE collection = ?1 AND entry_id = ?2",
        "DELETE FROM section_index WHERE collection = ?1 AND entry_id = ?2",
        "DELETE FROM vectors WHERE collection = ?1 AND entry_id = ?2",
    ] {
        if let Err(error) = sqlx::query(statement)
            .bind(&document.collection)
            .bind(&document.entry_id)
            .execute(&mut *conn)
            .await
        {
            return storage(
                "the document's previous derived rows could not be cleared",
                &error,
            );
        }
    }

    let written = sqlx::query(
        "INSERT INTO documents \
         (collection, entry_id, path, version, commit_sha, compiler, section_count, span_digest) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&document.collection)
    .bind(&document.entry_id)
    .bind(&document.path)
    .bind(ok!(stored_integer(document.version, "version")))
    .bind(&document.commit)
    .bind(&document.compiler)
    .bind(ok!(count(rows.sections.len(), "section_count")))
    .bind(&document.span_digest)
    .execute(&mut *conn)
    .await;
    if let Err(error) = written {
        return storage("the projected document row could not be written", &error);
    }

    for section in &rows.sections {
        let written = sqlx::query(
            "INSERT INTO sections \
             (collection, entry_id, section_id, kind, byte_start, byte_end, title, span_digest, \
              fingerprint) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&document.collection)
        .bind(&document.entry_id)
        .bind(&section.section_id)
        .bind(&section.kind)
        .bind(ok!(stored_integer(section.byte_start, "byte_start")))
        .bind(ok!(stored_integer(section.byte_end, "byte_end")))
        .bind(&section.title)
        .bind(&section.span_digest)
        .bind(&section.fingerprint)
        .execute(&mut *conn)
        .await;
        if let Err(error) = written {
            return storage("a projected section row could not be written", &error);
        }
    }

    if let Some(index) = &rows.document_index {
        let written = sqlx::query(
            "INSERT INTO document_index (collection, entry_id, title, summary, tokens) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&document.collection)
        .bind(&document.entry_id)
        .bind(&index.title)
        .bind(&index.summary)
        .bind(&index.tokens)
        .execute(&mut *conn)
        .await;
        if let Err(error) = written {
            return storage("the document index row could not be written", &error);
        }
    }

    for index in &rows.section_index {
        let written = sqlx::query(
            "INSERT INTO section_index (collection, entry_id, section_id, text, tokens) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&document.collection)
        .bind(&document.entry_id)
        .bind(&index.section_id)
        .bind(&index.text)
        .bind(&index.tokens)
        .execute(&mut *conn)
        .await;
        if let Err(error) = written {
            return storage("a section index row could not be written", &error);
        }
    }

    for vector in &rows.vectors {
        let written = sqlx::query(
            "INSERT INTO vectors \
             (collection, entry_id, section_id, provider, model, model_version, dimensions, \
              embedding) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&document.collection)
        .bind(&document.entry_id)
        .bind(&vector.section_id)
        .bind(&vector.provider)
        .bind(&vector.model)
        .bind(&vector.model_version)
        .bind(ok!(stored_integer(vector.dimensions, "dimensions")))
        .bind(&vector.embedding)
        .execute(&mut *conn)
        .await;
        if let Err(error) = written {
            return storage("a projected vector row could not be written", &error);
        }
    }
    SpokeResult::Ok(())
}

/// Drop the derived set by name, answering the names this database held.
///
/// The names are `DERIVED_SET ∩ sqlite_master`: a name listed before its migration landed is
/// skipped rather than refused, so a rebuild is safe on a tenant that has `0005` without `0006`
/// (compass D17). Authoritative tables are not in the constant, so no drop here can reach one.
pub async fn drop_derived(pool: &SqlitePool) -> SpokeResult<Vec<String>> {
    let present: Result<Vec<String>, sqlx::Error> =
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table'")
            .fetch_all(pool)
            .await;
    let present = match present {
        Ok(names) => names,
        Err(error) => return storage("the database's table names could not be listed", &error),
    };
    let held: Vec<&str> = DERIVED_SET
        .iter()
        .copied()
        .filter(|name| present.iter().any(|present| present == name))
        .collect();
    drop_tables(pool, &held).await
}

/// Delete every named table's rows in one transaction, so a drop is all-or-nothing.
///
/// A drop that commits table by table leaves an interrupted rebuild with documents but no
/// sections — a state `read_document` would answer as projected. One transaction means a failure
/// anywhere leaves every derived row exactly as it was.
async fn drop_tables(pool: &SqlitePool, names: &[&str]) -> SpokeResult<Vec<String>> {
    if names.is_empty() {
        return SpokeResult::Ok(Vec::new());
    }
    let mut tx = match pool.begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        Err(error) => return storage("the rebuild transaction could not be started", &error),
    };
    for name in names {
        // The names are this module's constant, never a caller's input.
        let statement = format!("DELETE FROM \"{name}\"");
        if let Err(error) = sqlx::query(AssertSqlSafe(statement))
            .execute(&mut *tx)
            .await
        {
            let _ = tx.rollback().await;
            return storage(
                &format!("the derived table {name} could not be dropped"),
                &error,
            );
        }
    }
    match tx.commit().await {
        Ok(()) => SpokeResult::Ok(names.iter().map(|name| (*name).to_string()).collect()),
        Err(error) => storage("the rebuild transaction could not be committed", &error),
    }
}

/// End the transaction without committing, answering `held = false` when nothing was refused.
async fn rollback(
    tx: sqlx::Transaction<'_, Sqlite>,
    rejection: Option<SpokeReject>,
) -> SpokeResult<bool> {
    match (tx.rollback().await, rejection) {
        (Err(error), None) => storage("the projection transaction could not be ended", &error),
        (_, Some(reject)) => SpokeResult::Reject(reject),
        (Ok(()), None) => SpokeResult::Ok(false),
    }
}

/// A stored version or byte offset: `CHECK`-guarded non-negative, so the cast only fails on a row
/// no statement here wrote.
fn version(stored: i64) -> SpokeResult<u64> {
    non_negative(stored, "projected_version")
}

fn offset(stored: i64, column: &str) -> SpokeResult<u64> {
    non_negative(stored, column)
}

fn non_negative(stored: i64, column: &str) -> SpokeResult<u64> {
    match u64::try_from(stored) {
        Ok(value) => SpokeResult::Ok(value),
        Err(_) => corrupt(column, &stored.to_string()),
    }
}

/// A `u64` the schema stores as a non-negative `INTEGER`: above `i64::MAX` no row can hold it.
fn stored_integer(value: u64, column: &str) -> SpokeResult<i64> {
    match i64::try_from(value) {
        Ok(stored) => SpokeResult::Ok(stored),
        Err(_) => invalid(format!(
            "{column} {value} does not fit the stored integer domain"
        )),
    }
}

fn count(len: usize, column: &str) -> SpokeResult<i64> {
    match i64::try_from(len) {
        Ok(stored) => SpokeResult::Ok(stored),
        Err(_) => invalid(format!(
            "{column} {len} does not fit the stored integer domain"
        )),
    }
}

fn invalid<T>(message: String) -> SpokeResult<T> {
    spoke_reject(SpokeRejectCode::InvalidInput, message, None)
}

fn corrupt<T>(column: &str, value: &str) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!("stored {column} {value:?} is not a value this layer writes"),
        None,
    )
}

fn storage<T>(context: &str, error: &sqlx::Error) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!("{context}: {error}"),
        None,
    )
}
