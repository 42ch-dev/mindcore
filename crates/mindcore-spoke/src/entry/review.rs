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
    let written = match write_entry(&mut transaction, collection, entry, None).await {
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
