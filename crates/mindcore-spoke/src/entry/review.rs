//! The review face's one row write: a document's metadata row.
//!
//! The gate owns a document's head and its claim, and this writes neither. It exists so the
//! disclosure record the review face admits a document by (`knowledge-derived-views.md` §4.1) has a
//! production creator instead of a test-local insert, and it admits exactly the shape
//! `write_entry`'s reserved-prefix rule allows for a published document (`tenant-authority.md`
//! §3.3): the reserved `spec` type under a `spec.` id whose claim is `published`.

use serde_json::{Map, Value};

use mindcore_sqlite::write_entry;
use spoke_operations::{SpokeRejectCode, SpokeResult};
use spoke_schemas::knowledge_entry::SourceAnchor;
use spoke_schemas::KnowledgeEntry;

use super::split::{DOCUMENT_LABEL_INVALID, DOCUMENT_PREFIX, DOCUMENT_TYPE};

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

/// Fills a declared source anchor onto a document metadata row that was created without one.
///
/// The row is create-only, so the anchor is written once at creation and never replaced. A row a
/// background backfill wrote first — or one whose creating write lost the declaration — would
/// otherwise keep no anchor forever, so a caller that still holds the declaration fills it here,
/// at the row's own revision and with every other field it holds. `false` answers a row that
/// already carries an anchor: the first admitted declaration is the one the document keeps.
pub(crate) async fn fill_document_metadata_in(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    collection: &str,
    entry_id: &str,
    source_anchor: SourceAnchor,
) -> SpokeResult<bool> {
    let mut entry = match mindcore_sqlite::read_entry(transaction, collection, entry_id).await {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    if entry.source_anchor.is_some() {
        return SpokeResult::Ok(false);
    }
    // The row's own revision is the compare-and-swap base: a row that moved under the read is a
    // stale answer, never an overwrite of the fields that moved with it.
    let base_revision = entry.revision;
    entry.source_anchor = Some(source_anchor);
    match write_entry(transaction, collection, entry, base_revision).await {
        SpokeResult::Ok(_) => SpokeResult::Ok(true),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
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
