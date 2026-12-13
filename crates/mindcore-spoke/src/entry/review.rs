//! The review face's one row write: a document's metadata row.
//!
//! The gate owns a document's head and its claim, and this writes neither. It exists so the
//! disclosure record the review face admits a document by (`knowledge-derived-views.md` §4.1) has a
//! production creator instead of a test-local insert, and it admits exactly the shape
//! `write_entry`'s reserved-prefix rule allows for a published document (`tenant-authority.md`
//! §3.3): the reserved `spec` type under a `spec.` id whose claim is `published`.

use serde_json::{Map, Value};

use spoke_operations::{SpokeRejectCode, SpokeResult};
use spoke_schemas::KnowledgeEntry;

use super::split::{DOCUMENT_LABEL_INVALID, DOCUMENT_PREFIX, DOCUMENT_TYPE};

/// The same row on a transaction the caller owns.
///
/// Step 8 runs it inside the publication fence's transaction: the head it was classified against and
/// the row it writes must be one serialized step with the publish that moves that head, and a second
/// transaction would wait on the connection the fence holds. It is the same create-or-fill write
/// I2 uses, so a backfilled row without an anchor takes the declaration here too.
pub(crate) async fn write_document_metadata_in(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    collection: &str,
    entry: KnowledgeEntry,
) -> SpokeResult<()> {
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
    mindcore_sqlite::write_document_metadata_row_in(&mut **transaction, collection, entry).await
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
