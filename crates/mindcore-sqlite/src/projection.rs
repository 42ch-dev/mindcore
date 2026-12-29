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
//! tenant's one connection and nothing else selects rows. No store read happens here: the caller supplies the
//! compiled rows, so a file-store call is never issued while a transaction is open.

use spoke_operations::{spoke_reject, SpokeReject, SpokeRejectCode, SpokeResult};
use sqlx::sqlite::SqliteConnection;
use sqlx::{AssertSqlSafe, Row};

use crate::connection::{ConnectionHandle, ConnectionLease};

/// The seam a unit test uses to hold one projection read between its document row and its
/// sections, so a replacement committed in that window proves the read is one snapshot.
///
/// The slot belongs to the test thread, which is also the thread of its current-thread runtime and
/// of the read task it spawns, so a test running beside others can never consume another's step.
/// Production builds carry nothing at all.
#[cfg(test)]
pub(crate) mod read_seam {
    use std::cell::RefCell;
    use tokio::sync::mpsc;

    pub(crate) type Pair = (
        mpsc::UnboundedSender<&'static str>,
        mpsc::UnboundedReceiver<&'static str>,
    );

    thread_local! {
        static SLOT: RefCell<Option<Pair>> = const { RefCell::new(None) };
    }

    /// Install the test's channels: the next projection read suspends at the seam.
    pub(crate) fn install(pair: Pair) {
        SLOT.with(|slot| *slot.borrow_mut() = Some(pair));
    }

    /// Suspend the read until the test answers, if a test installed a seam.
    pub(crate) async fn interleave() {
        let installed = SLOT.with(|slot| slot.borrow_mut().take());
        let (to_test, mut from_test) = match installed {
            Some(pair) => pair,
            None => return,
        };
        if to_test.send("at_read_seam").is_err() {
            return;
        }
        let _ = from_test.recv().await;
    }
}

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

/// The tables a rebuild drops, by name: the projection's tables, then the derived views' tables.
///
/// A name may be listed before its migration lands: the drop enumerates `sqlite_master` and takes
/// the intersection, so this list is safe on a tenant that has `0005` but not `0006` (compass D17).
/// The derived-views plan appended its names when `0006` landed; this is the one list a rebuild
/// reads, and adding a derived table means adding its name here in the same change.
pub const DERIVED_SET: &[&str] = &[
    "documents",
    "sections",
    "document_index",
    "section_index",
    "vectors",
    "projection_cursors",
    "projection_meta",
    "finding_evidence",
    "anchor_cited_shapes",
    "lineage_inbound",
    "supersedes_index",
    "container_cache_keys",
    "projection_refresh_pending",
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

/// The document-level lexical input and the declared metadata a layer card carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentIndexRow {
    pub title: String,
    pub summary: String,
    /// The token set with positions, encoded as one JSON object per token.
    pub tokens: String,
    /// The compiler's declared document `kind`, or `None` when the document has no card.
    pub kind: Option<String>,
    /// The compiler's declared document tags, in declaration order.
    pub tags: Vec<String>,
    /// The pinned version's own byte length.
    pub byte_size: u64,
}

/// The section-level lexical input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionIndexRow {
    pub section_id: String,
    pub text: String,
    /// The token set with positions, encoded as one JSON object per token.
    pub tokens: String,
}

/// One section's embedding under one serving identity for the section fingerprint embedded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VectorRow {
    pub section_id: String,
    pub section_fingerprint: String,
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
/// **Never call this from inside a transaction on the same single connection.** It takes its own
/// lease for the read's duration, and a tenant handle owns one connection (`tenants.rs`), so a
/// caller already inside a transaction deadlocks against itself — a failure it cannot see from
/// outside.
/// A caller holding a transaction calls [`read_document_in`] instead.
///
/// `None` when the document has no projected row.
pub async fn read_document(
    connection: &ConnectionHandle,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<Option<StoredProjection>> {
    let mut lease = ok!(acquire(connection).await);
    if let Err(error) = lease.begin_transaction("BEGIN DEFERRED").await {
        return storage("the projection read could not be started", &error);
    }
    let stored = match read_document_in(&mut lease, collection, entry_id).await {
        SpokeResult::Ok(stored) => stored,
        SpokeResult::Reject(reject) => {
            let _ = lease.rollback_transaction().await;
            return SpokeResult::Reject(reject);
        }
    };
    if let Err(error) = lease.rollback_transaction().await {
        return storage("the projection read could not be ended", &error);
    }
    SpokeResult::Ok(stored)
}

/// One document's whole derived set, inside the caller's transaction.
///
/// Every statement takes the caller's connection, so a caller holding a transaction reads one
/// snapshot regardless of what another process commits between the statements. **The caller must
/// already hold a transaction** for that to be true: on a bare connection each statement is its own
/// autocommit read, and a replacement landing between two of them is read half-old, half-new.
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

    // The stitch point: a replacement committing after this row and before the next read is what a
    // caller without a transaction would observe. The seam suspends here for the unit test.
    #[cfg(test)]
    read_seam::interleave().await;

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
        "SELECT title, summary, tokens, kind, tags, byte_size FROM document_index \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(&mut *conn)
    .await
    {
        Ok(Some(row)) => {
            let tags: String = row.get(4);
            Some(DocumentIndexRow {
                title: row.get(0),
                summary: row.get(1),
                tokens: row.get(2),
                kind: row.get(3),
                tags: serde_json::from_str(&tags).unwrap_or_default(),
                byte_size: row.get::<i64, _>(5).max(0) as u64,
            })
        }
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
        "SELECT section_id, section_fingerprint, provider, model, model_version, dimensions, \
         embedding FROM vectors WHERE collection = ? AND entry_id = ? \
         ORDER BY section_id, identity_hash",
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
                    section_fingerprint: row.get(1),
                    provider: row.get(2),
                    model: row.get(3),
                    model_version: row.get(4),
                    dimensions: ok!(offset(row.get::<i64, _>(5), "dimensions")),
                    embedding: row.get(6),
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
    connection: &ConnectionHandle,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<Option<Cursor>> {
    let mut lease = ok!(acquire(connection).await);
    let row = sqlx::query(
        "SELECT projected_version, projected_commit, compiler_version, index_ready \
         FROM projection_cursors WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(&mut *lease)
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
    // The rebuild stamp advances on every replacement, including one that writes the triple it
    // already names, and it draws from the persistent high-water the rebuild's drop never takes:
    // a replayed cursor after `drop_derived` must continue above every stamp an earlier read has
    // hashed, not restart at one. The water update and the stamped cursor commit in this one
    // transaction, so stamps are strictly increasing across drops and replays.
    let water: Result<i64, sqlx::Error> =
        sqlx::query_scalar("SELECT seq FROM projection_rebuild_water WHERE id = 1")
            .fetch_one(&mut *conn)
            .await;
    let stamp = match water {
        Ok(water) => water + 1,
        Err(error) => return storage("the rebuild stamp could not be read", &error),
    };
    match sqlx::query("UPDATE projection_rebuild_water SET seq = ? WHERE id = 1")
        .bind(stamp)
        .execute(&mut *conn)
        .await
    {
        Ok(_) => {}
        Err(error) => return storage("the rebuild stamp could not advance", &error),
    }
    let held = match predecessor {
        None => sqlx::query(
            "INSERT INTO projection_cursors \
             (collection, entry_id, projected_version, projected_commit, compiler_version, \
              index_ready, rebuild_seq) \
             VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (collection, entry_id) DO NOTHING",
        )
        .bind(collection)
        .bind(entry_id)
        .bind(next_version)
        .bind(&next.commit)
        .bind(&next.compiler)
        .bind(index_ready)
        .bind(stamp)
        .execute(&mut *conn)
        .await
        .map(|result| result.rows_affected() == 1),
        Some(fence) => {
            let fence_version = ok!(stored_integer(fence.version, "projected_version"));
            sqlx::query(
                "UPDATE projection_cursors SET projected_version = ?, projected_commit = ?, \
                 compiler_version = ?, index_ready = ?, rebuild_seq = ? \
                 WHERE collection = ? AND entry_id = ? AND projected_version = ? \
                   AND projected_commit = ? AND compiler_version = ?",
            )
            .bind(next_version)
            .bind(&next.commit)
            .bind(&next.compiler)
            .bind(index_ready)
            .bind(stamp)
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

/// Record that `document`'s advance to `version` still owes a derived refresh, in the caller's
/// transaction.
///
/// Called from inside the transaction that advanced the cursor, which is the only point an advance
/// becomes committed: the row and the cursor therefore cannot disagree about whether the obligation
/// exists. The primary key admits one row per target, so a second advance before the first refresh
/// rewrites the version — the newest advance is the one a refresh reads the target's head for.
///
/// The version is also the clearing proof: a refresh that read `(target, v)` deletes only that
/// row, so an obligation a later advance recorded at `(target, v+1)` survives it.
pub async fn record_refresh(
    conn: &mut SqliteConnection,
    document: (&str, &str),
    version: u64,
) -> SpokeResult<()> {
    let (collection, entry_id) = document;
    let version = ok!(stored_integer(version, "version"));
    let written = sqlx::query(
        "INSERT INTO projection_refresh_pending (collection, entry_id, version) VALUES (?, ?, ?) \
         ON CONFLICT (collection, entry_id) DO UPDATE SET version = excluded.version",
    )
    .bind(collection)
    .bind(entry_id)
    .bind(version)
    .execute(&mut *conn)
    .await;
    match written {
        Ok(_) => SpokeResult::Ok(()),
        Err(error) => storage("the pending refresh could not be recorded", &error),
    }
}

/// Every target whose derived refresh is still owed, in key order.
pub async fn read_pending_refreshes(
    connection: &ConnectionHandle,
) -> SpokeResult<Vec<(String, String, u64)>> {
    let mut lease = ok!(acquire(connection).await);
    let rows = sqlx::query(
        "SELECT collection, entry_id, version FROM projection_refresh_pending \
         ORDER BY collection, entry_id",
    )
    .fetch_all(&mut *lease)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => return storage("the pending refreshes could not be read", &error),
    };
    let mut pending = Vec::with_capacity(rows.len());
    for row in rows {
        pending.push((row.get(0), row.get(1), ok!(version(row.get::<i64, _>(2)))));
    }
    SpokeResult::Ok(pending)
}

/// Forget the obligations one refresh discharged, in its own transaction.
///
/// Each entry is the exact `(collection, entry_id, version)` this pass read and refreshed, and the
/// delete is conditional on all three. A newer advance that rewrote the row between the read and
/// this call names a different version, so its obligation survives — deleting by target alone
/// would discard work no refresh has done.
pub async fn clear_refreshes(
    connection: &ConnectionHandle,
    discharged: &[(String, String, u64)],
) -> SpokeResult<()> {
    if discharged.is_empty() {
        return SpokeResult::Ok(());
    }
    let mut lease = ok!(acquire(connection).await);
    if let Err(error) = lease.begin_transaction("BEGIN IMMEDIATE").await {
        return storage("the refresh transaction could not be started", &error);
    }
    for (collection, entry_id, version) in discharged {
        let stored = match stored_integer(*version, "version") {
            SpokeResult::Ok(stored) => stored,
            SpokeResult::Reject(reject) => {
                let _ = lease.rollback_transaction().await;
                return SpokeResult::Reject(reject);
            }
        };
        if let Err(error) = sqlx::query(
            "DELETE FROM projection_refresh_pending \
             WHERE collection = ? AND entry_id = ? AND version = ?",
        )
        .bind(collection)
        .bind(entry_id)
        .bind(stored)
        .execute(&mut *lease)
        .await
        {
            let _ = lease.rollback_transaction().await;
            return storage("a discharged refresh could not be cleared", &error);
        }
    }
    match lease.commit_transaction().await {
        Ok(()) => SpokeResult::Ok(()),
        Err(error) => storage("the refresh transaction could not be committed", &error),
    }
}

/// Replace one document's derived set in one transaction, gated on its cursor's fence.
///
/// The fence runs first and its `rows_affected` decides the rest (compass D12): held, the set is
/// deleted and rewritten and the cursor advanced in the same commit; lost, the transaction writes
/// nothing and answers `false`. `predecessor` is `None` for a document's first projection.
///
/// A predecessor whose compiler differs from the one these rows carry makes this a rebuild
/// (`projection-engine.md` §3.2): the stamp moves in the same commit, so `projection_meta` never
/// names a rebuild that rolled back and no reader sees rows at one compiler beside a stamp for
/// another.
///
/// No file-store call is issued here — the caller supplies the compiled rows — so the tenant's one
/// connection is never held across store I/O.
pub async fn replace_document(
    connection: &ConnectionHandle,
    predecessor: Option<&CursorFence>,
    rows: &ProjectionRows,
) -> SpokeResult<bool> {
    let mut lease = ok!(acquire(connection).await);
    let document = &rows.document;
    let next = Cursor {
        version: document.version,
        commit: document.commit.clone(),
        compiler: document.compiler.clone(),
        index_ready: index_ready(rows),
    };
    if let Err(error) = lease.begin_transaction("BEGIN IMMEDIATE").await {
        return storage("the projection transaction could not be started", &error);
    }

    let held = match advance_cursor(
        &mut lease,
        (&document.collection, &document.entry_id),
        predecessor,
        &next,
    )
    .await
    {
        SpokeResult::Ok(held) => held,
        SpokeResult::Reject(reject) => return rollback(&mut lease, Some(reject)).await,
    };
    if !held {
        return rollback(&mut lease, None).await;
    }
    if let SpokeResult::Reject(reject) = write_rows(&mut lease, rows).await {
        return rollback(&mut lease, Some(reject)).await;
    }
    // The advance and the refresh it owes commit together: a walk that dies after this point
    // leaves an obligation some later access discharges, never an advance nobody knows about.
    //
    // **Only a version that moved owes one.** A rebuild at the cursor replaces the rows at the
    // version it already held (§3.2), so no successor can have changed and no source needs the
    // patch — recording one there would rewrite findings a rebuild had just computed identically.
    let advanced = predecessor.is_none_or(|fence| fence.version != document.version);
    if advanced {
        if let SpokeResult::Reject(reject) = record_refresh(
            &mut lease,
            (&document.collection, &document.entry_id),
            document.version,
        )
        .await
        {
            return rollback(&mut lease, Some(reject)).await;
        }
    }
    if predecessor.is_some_and(|fence| fence.compiler != next.compiler) {
        if let SpokeResult::Reject(reject) = stamp_compiler(&mut lease, &next.compiler).await {
            return rollback(&mut lease, Some(reject)).await;
        }
    }
    match lease.commit_transaction().await {
        Ok(()) => SpokeResult::Ok(true),
        Err(error) => storage("the projection transaction could not be committed", &error),
    }
}

/// Replace one document's derived rows while preserving its existing section vectors when the
/// supplied rows carry none.
///
/// This is the catch-up/reindex path: a step that recompiles content writes no embeddings, yet
/// the identity-partitioned `vectors` rows already stored for sections whose `(section_id,
/// fingerprint)` pair survives the replacement keep their exact `identity_hash` partition. A
/// section whose body changed carries a new fingerprint, so its old vector is dropped. When
/// `rows.vectors` is non-empty the supplied set wins unchanged.
pub async fn replace_document_preserving_vectors(
    connection: &ConnectionHandle,
    predecessor: Option<&CursorFence>,
    rows: &ProjectionRows,
) -> SpokeResult<bool> {
    if !rows.vectors.is_empty() {
        return replace_document(connection, predecessor, rows).await;
    }
    let mut preserved = ok!(acquire(connection).await);
    let document = &rows.document;
    let stored = sqlx::query(
        "SELECT section_id, section_fingerprint, provider, model, model_version, dimensions, \
         embedding FROM vectors WHERE collection = ? AND entry_id = ? \
         ORDER BY section_id, identity_hash",
    )
    .bind(&document.collection)
    .bind(&document.entry_id)
    .fetch_all(&mut *preserved)
    .await;
    drop(preserved);
    let stored = match stored {
        Ok(rows) => rows,
        Err(error) => return storage("the existing section vectors could not be read", &error),
    };
    let live: std::collections::BTreeMap<&str, &str> = rows
        .sections
        .iter()
        .map(|section| (section.section_id.as_str(), section.fingerprint.as_str()))
        .collect();
    let mut vectors = Vec::with_capacity(stored.len());
    for row in &stored {
        let section_id: String = row.get(0);
        let section_fingerprint: String = row.get(1);
        if live.get(section_id.as_str()).copied() != Some(section_fingerprint.as_str()) {
            continue;
        }
        vectors.push(VectorRow {
            section_id,
            section_fingerprint,
            provider: row.get(2),
            model: row.get(3),
            model_version: row.get(4),
            dimensions: ok!(offset(row.get::<i64, _>(5), "dimensions")),
            embedding: row.get(6),
        });
    }
    let preserved_rows = ProjectionRows {
        vectors,
        ..rows.clone()
    };
    replace_document(connection, predecessor, &preserved_rows).await
}

/// Record the compiler version the projection was last rebuilt for (`projection-engine.md` §3.2).
///
/// A rebuild marker, not an epoch: it fences no write and never appears in a receipt, so only the
/// commit that replaced a foreign compiler's rows writes it.
async fn stamp_compiler(conn: &mut SqliteConnection, compiler: &str) -> SpokeResult<()> {
    let written = sqlx::query(
        "INSERT INTO projection_meta (key, value, updated_at) \
         VALUES ('compiler', ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) \
         ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(compiler)
    .execute(&mut *conn)
    .await;
    match written {
        Ok(_) => SpokeResult::Ok(()),
        Err(error) => storage("the compiler stamp could not be written", &error),
    }
}

/// Whether this step wrote the version's index rows.
///
/// The column means "the index rows for that version were written in the same step" (§1.2), not
/// "the step committed": a document whose index cannot be computed leaves the lexical channel
/// unready, and a search must not treat it as projected.
fn index_ready(rows: &ProjectionRows) -> bool {
    if rows.document_index.is_none() {
        return false;
    }
    // Coverage, not presence: every section this step writes has a section-index row, and no
    // section-index row names a section it did not write. `(projection-engine.md` §3.4.)
    let written: std::collections::BTreeSet<&str> = rows
        .sections
        .iter()
        .map(|section| section.section_id.as_str())
        .collect();
    let indexed: std::collections::BTreeSet<&str> = rows
        .section_index
        .iter()
        .map(|index| index.section_id.as_str())
        .collect();
    written == indexed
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

    for vector in &rows.vectors {
        let dimensions = ok!(stored_integer(vector.dimensions, "dimensions"));
        let dim = match usize::try_from(vector.dimensions) {
            Ok(dim) => dim,
            Err(_) => {
                return invalid(format!(
                    "dimensions {} are not representable",
                    vector.dimensions
                ))
            }
        };
        let hash = ok!(crate::vectors::identity_hash(
            &vector.provider,
            &vector.model,
            &vector.model_version,
            dim,
        ));
        let written = sqlx::query(
            "INSERT INTO vectors \
             (collection, entry_id, section_id, section_fingerprint, identity_hash, provider, \
              model, model_version, dimensions, embedding) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&document.collection)
        .bind(&document.entry_id)
        .bind(&vector.section_id)
        .bind(&vector.section_fingerprint)
        .bind(hash)
        .bind(&vector.provider)
        .bind(&vector.model)
        .bind(&vector.model_version)
        .bind(dimensions)
        .bind(&vector.embedding)
        .execute(&mut *conn)
        .await;
        if let Err(error) = written {
            return storage("a projected vector row could not be written", &error);
        }
    }
    write_index(conn, rows).await
}

/// Write one document's index rows, inside the caller's transaction.
///
/// Both the step and the reindex share this half; a document index the step could not compute
/// writes no row, which is what the cursor's `index_ready` records.
async fn write_index(conn: &mut SqliteConnection, rows: &ProjectionRows) -> SpokeResult<()> {
    let document = &rows.document;
    if let Some(index) = &rows.document_index {
        let written = sqlx::query(
            "INSERT INTO document_index \
             (collection, entry_id, title, summary, tokens, kind, tags, byte_size) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&document.collection)
        .bind(&document.entry_id)
        .bind(&index.title)
        .bind(&index.summary)
        .bind(&index.tokens)
        .bind(&index.kind)
        .bind(serde_json::to_string(&index.tags).unwrap_or_else(|_| "[]".to_owned()))
        .bind(index.byte_size as i64)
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
    SpokeResult::Ok(())
}

/// Replace one document's index rows in one transaction, gated on its cursor's fence.
///
/// The reindex step (§3.4): the content rows the cursor names are already correct, so only
/// `document_index` and `section_index` are rewritten — `documents`, `sections` and `vectors` are
/// never written here. `rows` still carries the stored content set, because readiness is coverage
/// of the sections the step that wrote them covered, not of the index rows this one writes; and
/// the fence still runs first, so an apply that landed in the meantime wins and this commits
/// nothing.
pub async fn replace_index(
    connection: &ConnectionHandle,
    predecessor: Option<&CursorFence>,
    rows: &ProjectionRows,
) -> SpokeResult<bool> {
    let mut lease = ok!(acquire(connection).await);
    let document = &rows.document;
    let next = Cursor {
        version: document.version,
        commit: document.commit.clone(),
        compiler: document.compiler.clone(),
        index_ready: index_ready(rows),
    };
    if let Err(error) = lease.begin_transaction("BEGIN IMMEDIATE").await {
        return storage("the reindex transaction could not be started", &error);
    }

    let held = match advance_cursor(
        &mut lease,
        (&document.collection, &document.entry_id),
        predecessor,
        &next,
    )
    .await
    {
        SpokeResult::Ok(held) => held,
        SpokeResult::Reject(reject) => return rollback(&mut lease, Some(reject)).await,
    };
    if !held {
        return rollback(&mut lease, None).await;
    }
    for statement in [
        "DELETE FROM document_index WHERE collection = ?1 AND entry_id = ?2",
        "DELETE FROM section_index WHERE collection = ?1 AND entry_id = ?2",
    ] {
        if let Err(error) = sqlx::query(statement)
            .bind(&document.collection)
            .bind(&document.entry_id)
            .execute(&mut *lease)
            .await
        {
            return rollback(
                &mut lease,
                Some(SpokeReject {
                    code: SpokeRejectCode::InternalError,
                    message: format!(
                        "the document's previous index rows could not be cleared: {error}"
                    ),
                    details: None,
                }),
            )
            .await;
        }
    }
    if let SpokeResult::Reject(reject) = write_index(&mut lease, rows).await {
        return rollback(&mut lease, Some(reject)).await;
    }
    // A reindex rewrites one version's index rows and advances nothing (§3.4), so it owes no
    // refresh: no successor moved. A row already standing for this target is untouched — its own
    // obligation is discharged by the refresh that reads it, at the version it names.
    match lease.commit_transaction().await {
        Ok(()) => SpokeResult::Ok(true),
        Err(error) => storage("the reindex transaction could not be committed", &error),
    }
}

/// Drop the derived set by name, answering the names this database held.
///
/// The names are `DERIVED_SET ∩ sqlite_master`: a name listed before its migration landed is
/// skipped rather than refused, so a rebuild is safe on a tenant that has `0005` without `0006`
/// (compass D17). Authoritative tables are not in the constant, so no drop here can reach one.
pub async fn drop_derived(connection: &ConnectionHandle) -> SpokeResult<Vec<String>> {
    let present: Result<Vec<String>, sqlx::Error> = {
        let mut lease = ok!(acquire(connection).await);
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table'")
            .fetch_all(&mut *lease)
            .await
    };
    let present = match present {
        Ok(names) => names,
        Err(error) => return storage("the database's table names could not be listed", &error),
    };
    let held: Vec<&str> = DERIVED_SET
        .iter()
        .copied()
        .filter(|name| present.iter().any(|present| present == name))
        .collect();
    drop_tables(connection, &held).await
}

/// Delete every named table's rows in one transaction, so a drop is all-or-nothing.
///
/// A drop that commits table by table leaves an interrupted rebuild with documents but no
/// sections — a state `read_document` would answer as projected. One transaction means a failure
/// anywhere leaves every derived row exactly as it was.
async fn drop_tables(connection: &ConnectionHandle, names: &[&str]) -> SpokeResult<Vec<String>> {
    if names.is_empty() {
        return SpokeResult::Ok(Vec::new());
    }
    let mut lease = ok!(acquire(connection).await);
    if let Err(error) = lease.begin_transaction("BEGIN IMMEDIATE").await {
        return storage("the rebuild transaction could not be started", &error);
    }
    for name in names {
        // The names are this module's constant, never a caller's input.
        let statement = format!("DELETE FROM \"{name}\"");
        if let Err(error) = sqlx::query(AssertSqlSafe(statement))
            .execute(&mut *lease)
            .await
        {
            let _ = lease.rollback_transaction().await;
            return storage(
                &format!("the derived table {name} could not be dropped"),
                &error,
            );
        }
    }
    match lease.commit_transaction().await {
        Ok(()) => SpokeResult::Ok(names.iter().map(|name| (*name).to_string()).collect()),
        Err(error) => storage("the rebuild transaction could not be committed", &error),
    }
}

/// End the transaction without committing, answering `held = false` when nothing was refused.
async fn rollback(
    lease: &mut ConnectionLease,
    rejection: Option<SpokeReject>,
) -> SpokeResult<bool> {
    match (lease.rollback_transaction().await, rejection) {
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

/// Takes the store's one connection, or answers the shared refusal for a contended store.
async fn acquire(connection: &ConnectionHandle) -> SpokeResult<ConnectionLease> {
    match connection.acquire().await {
        Ok(lease) => SpokeResult::Ok(lease),
        Err(error) => spoke_reject(
            SpokeRejectCode::InternalError,
            format!("the store connection could not be acquired: {error}"),
            None,
        ),
    }
}

fn storage<T>(context: &str, error: &sqlx::Error) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!("{context}: {error}"),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const COMMIT_1: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const COMMIT_2: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const COMPILER: &str = "canonical-knowledge/2";

    /// Two sections and their matching index rows at one version.
    fn rows(version: u64, commit: &str) -> ProjectionRows {
        ProjectionRows {
            document: DocumentRow {
                collection: "c1".to_string(),
                entry_id: "spec.a".to_string(),
                path: "spec/a.md".to_string(),
                version,
                commit: commit.to_string(),
                compiler: COMPILER.to_string(),
                span_digest: "22222222222222222222222222222222".to_string(),
            },
            sections: (1..=2)
                .map(|n| SectionRow {
                    section_id: format!("s{version}-{n}"),
                    kind: "definition".to_string(),
                    byte_start: n,
                    byte_end: n + 1,
                    title: format!("S{n}"),
                    span_digest: "33333333333333333333333333333333".to_string(),
                    fingerprint: "44444444444444444444444444444444".to_string(),
                })
                .collect(),
            document_index: Some(DocumentIndexRow {
                title: "Spec A".to_string(),
                summary: "the a document".to_string(),
                tokens: r#"{"a":[0]}"#.to_string(),
                kind: None,
                tags: Vec::new(),
                byte_size: 0,
            }),
            section_index: (1..=2)
                .map(|n| SectionIndexRow {
                    section_id: format!("s{version}-{n}"),
                    text: format!("section {n}"),
                    tokens: r#"{"section":[0]}"#.to_string(),
                })
                .collect(),
            vectors: Vec::new(),
        }
    }

    fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
        match result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("{context}: rejected with {reject:?}"),
        }
    }

    /// The store's owned connection on a migrated file, for the fixture statements.
    async fn connection_on(path: &Path) -> ConnectionHandle {
        crate::store::MindStore::open(path)
            .await
            .expect("a migrated store")
            .connection()
    }

    /// A second physical connection on the fixture file, outside the process ownership claim: the
    /// shape a second process's writer has beside this store's owner.
    async fn unowned_connection_on(path: &Path) -> ConnectionHandle {
        let connection =
            <SqliteConnection as sqlx::Connection>::connect_with(&crate::store::base_options(path))
                .await
                .expect("a second physical connection");
        ConnectionHandle::adopt(connection, ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT)
            .expect("adopt the second connection")
    }

    /// Runs one fixture statement on the fixture's own connection.
    async fn execute(connection: &ConnectionHandle, sql: &str) {
        let mut lease = connection.acquire().await.expect("a lease");
        sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&mut *lease)
            .await
            .expect("the fixture statement");
    }

    /// Readiness is coverage: a set is ready only when the index rows name exactly the sections the
    /// step wrote.
    #[test]
    fn readiness_is_coverage_of_the_written_sections() {
        let complete = rows(1, COMMIT_1);
        assert!(index_ready(&complete), "a complete set is ready");

        let mut none = complete.clone();
        none.document_index = None;
        assert!(!index_ready(&none), "no document index is not ready");

        let mut partial = complete.clone();
        partial.section_index.pop();
        assert!(
            !index_ready(&partial),
            "one of two sections indexed is not ready"
        );

        let mut foreign = complete.clone();
        foreign.section_index[0].section_id = "s9-9".to_string();
        assert!(
            !index_ready(&foreign),
            "an index row naming an unwritten section is not ready"
        );

        let mut extra = complete.clone();
        extra.section_index.push(SectionIndexRow {
            section_id: "s1-3".to_string(),
            text: "not written".to_string(),
            tokens: r#"{}"#.to_string(),
        });
        assert!(
            !index_ready(&extra),
            "a surplus index row is not ready, even with every written section covered"
        );

        let mut empty = complete;
        empty.sections.clear();
        empty.section_index.clear();
        assert!(
            index_ready(&empty),
            "a document with no sections and a document index is ready"
        );
    }

    /// The step records readiness on the cursor, so a partially covered set is never written as
    /// current.
    #[tokio::test]
    async fn a_partially_covered_step_records_an_unready_cursor() {
        let temp = tempfile::TempDir::with_prefix("projection-ready").expect("a temporary root");
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;

        let mut partial = rows(1, COMMIT_1);
        partial.section_index.pop();
        expect_ok(replace_document(&connection, None, &partial).await, "apply");
        assert!(
            !expect_ok(read_cursor(&connection, "c1", "spec.a").await, "cursor")
                .expect("a cursor")
                .index_ready,
            "a partially covered step is not index-ready"
        );
    }

    /// The reindex repairs the index rows of the content set the cursor already names, and leaves
    /// every content row byte-identical — even rows no compilation would produce again.
    #[tokio::test]
    async fn a_reindex_rewrites_the_index_rows_and_no_content_row() {
        let temp = tempfile::TempDir::with_prefix("projection-reindex").expect("a temporary root");
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;

        let mut partial = rows(1, COMMIT_1);
        partial.document_index = None;
        partial.section_index.clear();
        expect_ok(replace_document(&connection, None, &partial).await, "apply");

        // Every content table, every event: a same-value UPDATE is a write, and only a trigger
        // can see one.
        for (name, event, table) in [
            ("content_guard_delete", "BEFORE DELETE ON", "documents"),
            ("content_guard_insert", "BEFORE INSERT ON", "documents"),
            ("content_guard_update", "BEFORE UPDATE ON", "documents"),
            ("sections_guard_delete", "BEFORE DELETE ON", "sections"),
            ("sections_guard_insert", "BEFORE INSERT ON", "sections"),
            ("sections_guard_update", "BEFORE UPDATE ON", "sections"),
            ("vectors_guard_delete", "BEFORE DELETE ON", "vectors"),
            ("vectors_guard_insert", "BEFORE INSERT ON", "vectors"),
            ("vectors_guard_update", "BEFORE UPDATE ON", "vectors"),
        ] {
            execute(
                &connection,
                &format!(
                    "CREATE TRIGGER {name} {event} {table} BEGIN SELECT RAISE(ABORT, 'a reindex wrote {table}'); END;"
                ),
            )
            .await;
        }

        // The reindex carries the stored content set through and repairs the index half only, so
        // readiness is coverage of the sections the stored step wrote.
        let mut reindex = partial.clone();
        reindex.document_index = rows(1, COMMIT_1).document_index;
        reindex.section_index = rows(1, COMMIT_1).section_index;
        assert!(
            expect_ok(
                replace_index(
                    &connection,
                    Some(&CursorFence {
                        version: 1,
                        commit: COMMIT_1.to_string(),
                        compiler: COMPILER.to_string(),
                    }),
                    &reindex,
                )
                .await,
                "reindex",
            ),
            "the fence holds for the cursor's own triple"
        );

        let after = expect_ok(read_document(&connection, "c1", "spec.a").await, "after")
            .expect("the document is projected");
        assert_eq!(after.document, partial.document);
        assert_eq!(after.sections, partial.sections);
        assert_eq!(after.document_index, rows(1, COMMIT_1).document_index);
        let cursor = after.cursor.expect("a cursor");
        assert!(cursor.index_ready, "the repair leaves the cursor ready");
    }

    /// A reindex whose fence was lost commits nothing: the index rows stay as the competing
    /// writer left them.
    #[tokio::test]
    async fn a_reindex_under_a_lost_fence_writes_nothing() {
        let temp =
            tempfile::TempDir::with_prefix("projection-reindex-lost").expect("a temporary root");
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;

        let mut partial = rows(1, COMMIT_1);
        partial.document_index = None;
        partial.section_index.clear();
        expect_ok(replace_document(&connection, None, &partial).await, "apply");
        let before = expect_ok(read_document(&connection, "c1", "spec.a").await, "before")
            .expect("the document is projected");

        let stale = CursorFence {
            version: 1,
            commit: COMMIT_2.to_string(),
            compiler: COMPILER.to_string(),
        };
        assert!(
            !expect_ok(
                replace_index(&connection, Some(&stale), &rows(1, COMMIT_1)).await,
                "lost fence"
            ),
            "the fence refuses a predecessor that is not the cursor"
        );
        assert_eq!(
            Some(before),
            expect_ok(read_document(&connection, "c1", "spec.a").await, "after"),
            "a lost fence writes nothing"
        );
    }

    /// A replacement committed while the projection read is suspended at its seam, between the
    /// document row and the sections.
    ///
    /// This is the guard `read_document`'s own transaction needs: the test pins nothing itself, so
    /// removing the wrapper lets the second half of the read see the replacement and the answer
    /// becomes half-old, half-new.
    #[tokio::test]
    async fn a_connection_read_answers_one_version_when_a_replacement_lands_between_its_statements()
    {
        let temp = tempfile::TempDir::with_prefix("projection-snapshot").expect("a temporary root");
        let path = temp.path().join("authority.sqlite3");
        // Two physical connections on one file: the store's owned reader and a writer outside the
        // process claim, the shape a second process's commit has.
        let reader = connection_on(&path).await;
        let writer = unowned_connection_on(&path).await;

        expect_ok(
            replace_document(&writer, None, &rows(1, COMMIT_1)).await,
            "first apply",
        );

        let (at_seam, mut seam_rx) = tokio::sync::mpsc::unbounded_channel();
        let (resume, resume_rx) = tokio::sync::mpsc::unbounded_channel();
        read_seam::install((at_seam, resume_rx));

        let read = tokio::spawn({
            let reader = reader.clone();
            async move { read_document(&reader, "c1", "spec.a").await }
        });

        // The read is now suspended between its document row and its sections.
        assert_eq!(seam_rx.recv().await, Some("at_read_seam"));
        let predecessor = CursorFence {
            version: 1,
            commit: COMMIT_1.to_string(),
            compiler: COMPILER.to_string(),
        };
        expect_ok(
            replace_document(&writer, Some(&predecessor), &rows(2, COMMIT_2)).await,
            "replacement",
        );
        resume.send("resume").expect("the read is waiting");

        let stored = expect_ok(read.await.expect("the read task"), "the read")
            .expect("the document is projected");
        assert_eq!(
            stored.document.version, 1,
            "the read's snapshot never sees the replacement"
        );
        assert_eq!(
            stored
                .sections
                .iter()
                .map(|section| section.section_id.as_str())
                .collect::<Vec<_>>(),
            vec!["s1-1", "s1-2"],
            "the sections belong to the same snapshot as the document row"
        );
        assert_eq!(
            stored.cursor.expect("a cursor").version,
            1,
            "the cursor belongs to that snapshot too"
        );

        // A read that starts after the commit answers the replacement, both halves together.
        let fresh = expect_ok(read_document(&reader, "c1", "spec.a").await, "fresh read")
            .expect("the document is projected");
        assert_eq!(fresh.document.version, 2);
        assert_eq!(
            fresh
                .sections
                .iter()
                .map(|section| section.section_id.as_str())
                .collect::<Vec<_>>(),
            vec!["s2-1", "s2-2"]
        );
    }
}
