//! The review face's one row write: a document's metadata row.
//!
//! The gate owns a document's head and its claim, and this writes neither. It exists so the
//! disclosure record the review face admits a document by (`knowledge-derived-views.md` §4.1) has a
//! production creator instead of a test-local insert, and it admits exactly the shape
//! `write_entry`'s reserved-prefix rule allows for a published document (`tenant-authority.md`
//! §3.3): the reserved `spec` type under a `spec.` id whose claim is `published`.

use serde_json::{Map, Value};
use sqlx::SqlitePool;

use mindcore_sqlite::write_entry;
use spoke_operations::{SpokeRejectCode, SpokeResult};
use spoke_schemas::KnowledgeEntry;

use super::split::{DOCUMENT_LABEL_INVALID, DOCUMENT_PREFIX, DOCUMENT_TYPE};

/// Write one document's metadata row.
///
/// The id must be a document id and the entry type the reserved document type — the two travel
/// together (§3.2) — and the claim must already be `published`: `write_entry` decides that inside
/// the same transaction, under the same reserved-prefix rule every row creator shares, so a caller
/// cannot race the claim. Only `knowledge_entries` is written; the claim, the head and the receipt
/// are untouched, because the gate stays the only head writer and the claim's owner.
pub async fn write_document_metadata(
    pool: &SqlitePool,
    collection: &str,
    entry: KnowledgeEntry,
) -> SpokeResult<KnowledgeEntry> {
    if entry.entry_type != DOCUMENT_TYPE || !entry.entry_id.starts_with(DOCUMENT_PREFIX) {
        let mut details = Map::new();
        details.insert(
            "reason".to_string(),
            Value::String(DOCUMENT_LABEL_INVALID.to_string()),
        );
        return spoke_operations::spoke_reject(
            SpokeRejectCode::InvalidInput,
            "a document metadata row is the reserved type under a reserved-prefix id".to_string(),
            Some(details),
        );
    }
    let mut transaction = match pool.begin_with("BEGIN IMMEDIATE").await {
        Ok(transaction) => transaction,
        Err(error) => {
            return spoke_operations::spoke_reject(
                SpokeRejectCode::InternalError,
                format!("the metadata row's transaction could not open: {error}"),
                None,
            )
        }
    };
    let written = match write_document_metadata_in(&mut transaction, collection, entry).await {
        SpokeResult::Ok(written) => written,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    match transaction.commit().await {
        Ok(()) => SpokeResult::Ok(written),
        Err(error) => spoke_operations::spoke_reject(
            SpokeRejectCode::InternalError,
            format!("the metadata row could not commit: {error}"),
            None,
        ),
    }
}

/// The same row on a transaction the caller owns.
///
/// Step 8 runs it inside the publication fence's transaction: the head it was classified against and
/// the row it writes must be one serialized step with the publish that moves that head, and a second
/// transaction would wait on the connection the fence holds.
pub(crate) async fn write_document_metadata_in(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    collection: &str,
    entry: KnowledgeEntry,
) -> SpokeResult<KnowledgeEntry> {
    if entry.entry_type != DOCUMENT_TYPE || !entry.entry_id.starts_with(DOCUMENT_PREFIX) {
        let mut details = Map::new();
        details.insert(
            "reason".to_string(),
            Value::String(DOCUMENT_LABEL_INVALID.to_string()),
        );
        return spoke_operations::spoke_reject(
            SpokeRejectCode::InvalidInput,
            "a document metadata row is the reserved type under a reserved-prefix id".to_string(),
            Some(details),
        );
    }
    write_entry(transaction, collection, entry, None).await
}

/// Remove one document's metadata row, with the revisions it owns.
///
/// A document that is deleted stops being a document: its disclosure record goes with it rather than
/// outliving it as a row the ordinary list would still count. Only the reserved `spec` row is
/// touched — a seeded `legacy_occupied` row under the same id is a citation and stays.
pub async fn remove_document_metadata(
    pool: &SqlitePool,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<()> {
    let mut transaction = match pool.begin_with("BEGIN IMMEDIATE").await {
        Ok(transaction) => transaction,
        Err(error) => {
            return spoke_operations::spoke_reject(
                SpokeRejectCode::InternalError,
                format!("the metadata row's transaction could not open: {error}"),
                None,
            )
        }
    };
    if let SpokeResult::Reject(reject) =
        remove_document_metadata_in(&mut transaction, collection, entry_id).await
    {
        return SpokeResult::Reject(reject);
    }
    match transaction.commit().await {
        Ok(()) => SpokeResult::Ok(()),
        Err(error) => spoke_operations::spoke_reject(
            SpokeRejectCode::InternalError,
            format!("the metadata removal could not commit: {error}"),
            None,
        ),
    }
}

/// The same removal on a transaction the caller owns, for step 8's fenced pair.
pub(crate) async fn remove_document_metadata_in(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<()> {
    let deleted = sqlx::query(
        "DELETE FROM knowledge_entries \
         WHERE collection = ? AND entry_id = ? \
           AND COALESCE(json_extract(payload, '$.entry_type'), '') = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .bind(DOCUMENT_TYPE)
    .execute(&mut **transaction)
    .await;
    match deleted {
        Ok(_) => {}
        Err(error) => {
            return spoke_operations::spoke_reject(
                SpokeRejectCode::InternalError,
                format!("the metadata row could not be removed: {error}"),
                None,
            )
        }
    }
    // The row's own revision history goes with it: a row no read can reach keeps no history.
    let revisions = sqlx::query(
        "DELETE FROM knowledge_entry_revisions \
         WHERE collection = ? AND entry_id = ? \
           AND NOT EXISTS (SELECT 1 FROM knowledge_entries e \
                           WHERE e.collection = ? AND e.entry_id = ?)",
    )
    .bind(collection)
    .bind(entry_id)
    .bind(collection)
    .bind(entry_id)
    .execute(&mut **transaction)
    .await;
    match revisions {
        Ok(_) => {}
        Err(error) => {
            return spoke_operations::spoke_reject(
                SpokeRejectCode::InternalError,
                format!("the metadata row's history could not be removed: {error}"),
                None,
            )
        }
    }
    SpokeResult::Ok(())
}
