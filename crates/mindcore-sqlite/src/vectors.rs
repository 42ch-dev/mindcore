//! Retained Memory vectors under one embedding identity: identity normalization, the vector
//! codec, and the scoped lookup/upsert plus bulk retirement over `memory_embedding_vectors`.

use std::mem::size_of;

use mindcore_spi::EmbeddingIdentity;
use serde_json::json;
use spoke_operations::{jcs_sha256_hex, spoke_reject, SpokeRejectCode, SpokeResult};
use sqlx::{Executor, Sqlite};

use crate::knowledge::internal;

/// Unwraps a `SpokeResult` inside a function that itself returns `SpokeResult`.
macro_rules! ok {
    ($expression:expr) => {
        match $expression {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    };
}

/// The largest dimension whose integer `serde_jcs` will canonicalize: the IEEE-754 safe integer
/// maximum, above which it rejects integer inputs as out of range.
const MAX_CANONICAL_DIM: u64 = (1 << 53) - 1;

/// The storage identity of one serving embedder: RFC 8785 JCS SHA-256 over the four identity
/// fields, as 64 lowercase hex.
///
/// The strings are the host's exact bytes — no trimming, case folding or Unicode normalization —
/// so only a byte-identical identity shares a partition.
pub fn identity_hash(
    provider_id: &str,
    model_id: &str,
    model_version: &str,
    dim: usize,
) -> SpokeResult<String> {
    if dim == 0 {
        return spoke_reject(
            SpokeRejectCode::InvalidInput,
            "embedding identity has no dimension",
            None,
        );
    }
    if dim as u64 > MAX_CANONICAL_DIM {
        return spoke_reject(
            SpokeRejectCode::InvalidInput,
            format!("dimension {dim} exceeds the canonical safe integer range"),
            None,
        );
    }
    if dim.checked_mul(size_of::<f32>()).is_none() {
        return spoke_reject(
            SpokeRejectCode::InvalidInput,
            format!("dimension {dim} has no representable vector blob length"),
            None,
        );
    }
    jcs_sha256_hex(&json!({
        "dim": dim,
        "model_id": model_id,
        "model_version": model_version,
        "provider_id": provider_id,
    }))
}

/// Encodes finite `f32` components as little-endian IEEE 754 binary32, with no header and no
/// quantization.
pub fn encode_vector(vector: &[f32]) -> SpokeResult<Vec<u8>> {
    if let SpokeResult::Reject(reject) = checked_components(vector) {
        return SpokeResult::Reject(reject);
    }
    let mut blob = Vec::with_capacity(vector.len() * 4);
    for component in vector {
        blob.extend_from_slice(&component.to_le_bytes());
    }
    SpokeResult::Ok(blob)
}

/// Decodes one stored vector, requiring `dim` components and well-formed values.
pub fn decode_vector(blob: &[u8], dim: usize) -> SpokeResult<Vec<f32>> {
    let expected = dim.checked_mul(4);
    if expected != Some(blob.len()) {
        return spoke_reject(
            SpokeRejectCode::InvalidInput,
            format!(
                "vector blob holds {} bytes, not the {dim} little-endian f32 components expected",
                blob.len()
            ),
            None,
        );
    }
    let (components, _) = blob.as_chunks::<4>();
    let vector: Vec<f32> = components
        .iter()
        .map(|component| f32::from_le_bytes(*component))
        .collect();
    if let SpokeResult::Reject(reject) = checked_components(&vector) {
        return SpokeResult::Reject(reject);
    }
    SpokeResult::Ok(vector)
}

/// A vector must be nonempty, finite and not all zero.
pub(crate) fn checked_components(vector: &[f32]) -> SpokeResult<()> {
    if vector.is_empty() {
        return spoke_reject(SpokeRejectCode::InvalidInput, "vector is empty", None);
    }
    if vector.iter().any(|component| !component.is_finite()) {
        return spoke_reject(
            SpokeRejectCode::InvalidInput,
            "vector holds a non-finite component",
            None,
        );
    }
    if vector.iter().all(|component| *component == 0.0) {
        return spoke_reject(SpokeRejectCode::InvalidInput, "vector is all zero", None);
    }
    SpokeResult::Ok(())
}

/// One record's vector under one identity, replacing whatever revision that row held: the
/// revision is a freshness field, not part of the key.
pub async fn upsert_record_vector<'e, E>(
    executor: E,
    record_id: &str,
    identity_hash: &str,
    record_revision: u64,
    vector: &[f32],
) -> SpokeResult<()>
where
    E: Executor<'e, Database = Sqlite>,
{
    let revision = match i64::try_from(record_revision) {
        Ok(revision) if revision > 0 => revision,
        _ => {
            return spoke_reject(
                SpokeRejectCode::InvalidInput,
                format!("record revision {record_revision} is not a positive integer"),
                None,
            )
        }
    };
    let blob = match encode_vector(vector) {
        SpokeResult::Ok(blob) => blob,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let written = sqlx::query(
        "INSERT INTO memory_embedding_vectors \
         (record_id, identity_hash, record_revision, dim, vector) VALUES (?1, ?2, ?3, ?4, ?5) \
         ON CONFLICT (record_id, identity_hash) DO UPDATE SET \
         record_revision = excluded.record_revision, dim = excluded.dim, vector = excluded.vector",
    )
    .bind(record_id)
    .bind(identity_hash)
    .bind(revision)
    .bind(i64::try_from(vector.len()).expect("a slice length fits an i64"))
    .bind(blob)
    .execute(executor)
    .await;
    match written {
        Ok(_) => SpokeResult::Ok(()),
        Err(error) => internal(format!("record vector could not be written: {error}")),
    }
}

/// The stored vectors for a page's `(record_id, revision)` pairs under one identity, in the same
/// order.
///
/// One bounded statement reads the whole page through the identity index; a row is a hit only when
/// it still carries the pair's revision and the serving dimension — any mismatch is a miss, not a
/// usable approximation.
pub async fn read_record_vectors<'e, E>(
    executor: E,
    identity_hash: &str,
    page: &[(&str, u64)],
    dim: usize,
) -> SpokeResult<Vec<Option<Vec<f32>>>>
where
    E: Executor<'e, Database = Sqlite>,
{
    let Some(stored_dim) = i64::try_from(dim).ok().filter(|dim| *dim > 0) else {
        return spoke_reject(
            SpokeRejectCode::InvalidInput,
            format!("dimension {dim} is not a positive integer"),
            None,
        );
    };
    let mut revisions = Vec::with_capacity(page.len());
    for (_, revision) in page {
        match i64::try_from(*revision) {
            Ok(revision) if revision > 0 => revisions.push(revision),
            _ => {
                return spoke_reject(
                    SpokeRejectCode::InvalidInput,
                    format!("record revision {revision} is not a positive integer"),
                    None,
                )
            }
        }
    }
    if page.is_empty() {
        return SpokeResult::Ok(Vec::new());
    }
    let ids: Vec<&str> = page.iter().map(|(record_id, _)| *record_id).collect();
    let ids = match serde_json::to_string(&ids) {
        Ok(ids) => ids,
        Err(error) => return internal(format!("page ids could not be encoded: {error}")),
    };
    let stored: Result<Vec<(String, i64, Vec<u8>)>, sqlx::Error> = sqlx::query_as(
        "SELECT record_id, record_revision, vector FROM memory_embedding_vectors \
         WHERE identity_hash = ?1 AND dim = ?2 \
         AND record_id IN (SELECT value FROM json_each(?3))",
    )
    .bind(identity_hash)
    .bind(stored_dim)
    .bind(ids)
    .fetch_all(executor)
    .await;
    let stored = match stored {
        Ok(rows) => rows,
        Err(error) => return internal(format!("record vectors could not be read: {error}")),
    };
    let mut found: std::collections::HashMap<String, (i64, Vec<u8>)> = stored
        .into_iter()
        .map(|(record_id, revision, blob)| (record_id, (revision, blob)))
        .collect();
    let mut vectors = Vec::with_capacity(page.len());
    for ((record_id, _), revision) in page.iter().zip(revisions) {
        let vector = match found.remove(*record_id) {
            None => None,
            Some((stored_revision, _)) if stored_revision != revision => None,
            Some((_, blob)) => match decode_vector(&blob, dim) {
                SpokeResult::Ok(vector) => Some(vector),
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            },
        };
        vectors.push(vector);
    }
    SpokeResult::Ok(vectors)
}

/// One document section's vector under one identity, replacing any stored value for it.
///
/// The stored fingerprint is the projected section's `fingerprint` at embedding time; retrieval
/// only uses a row while it matches the section's current fingerprint. The vector must be finite,
/// non-zero and have exactly `identity.dim` components; a mismatch between the slice length and
/// the identity is refused rather than stored.
pub async fn upsert_document_vector<'e, E>(
    executor: E,
    collection: &str,
    entry_id: &str,
    section_id: &str,
    section_fingerprint: &str,
    identity: &EmbeddingIdentity,
    vector: &[f32],
) -> SpokeResult<()>
where
    E: Executor<'e, Database = Sqlite>,
{
    let hash = ok!(identity_hash_of(identity));
    if vector.len() != identity.dim {
        return spoke_reject(
            SpokeRejectCode::InvalidInput,
            format!(
                "vector has {} components under a {}-dimension identity",
                vector.len(),
                identity.dim
            ),
            None,
        );
    }
    let blob = match encode_vector(vector) {
        SpokeResult::Ok(blob) => blob,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let written = sqlx::query(
        "INSERT INTO vectors \
         (collection, entry_id, section_id, section_fingerprint, identity_hash, provider, model, \
          model_version, dimensions, embedding) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
         ON CONFLICT (collection, entry_id, section_id, identity_hash) DO UPDATE SET \
         section_fingerprint = excluded.section_fingerprint, provider = excluded.provider, \
         model = excluded.model, model_version = excluded.model_version, \
         dimensions = excluded.dimensions, embedding = excluded.embedding",
    )
    .bind(collection)
    .bind(entry_id)
    .bind(section_id)
    .bind(section_fingerprint)
    .bind(hash)
    .bind(&identity.provider_id)
    .bind(&identity.model_id)
    .bind(&identity.model_version)
    .bind(i64::try_from(identity.dim).expect("a slice length fits an i64"))
    .bind(blob)
    .execute(executor)
    .await;
    match written {
        Ok(_) => SpokeResult::Ok(()),
        Err(error) => internal(format!("document vector could not be written: {error}")),
    }
}

/// Every stored section vector of one document under one identity, ordered by section id.
///
/// Each entry carries the section fingerprint the vector was embedded for. A row whose dimension
/// disagrees with the identity is skipped; only the exact identity partition is read.
pub async fn read_document_vectors<'e, E>(
    executor: E,
    collection: &str,
    entry_id: &str,
    identity: &EmbeddingIdentity,
) -> SpokeResult<Vec<(String, String, Vec<f32>)>>
where
    E: Executor<'e, Database = Sqlite>,
{
    let hash = ok!(identity_hash_of(identity));
    let stored: Result<Vec<(String, String, Vec<u8>)>, sqlx::Error> = sqlx::query_as(
        "SELECT section_id, section_fingerprint, embedding FROM vectors \
         WHERE collection = ?1 AND entry_id = ?2 AND identity_hash = ?3 AND dimensions = ?4 \
         ORDER BY section_id",
    )
    .bind(collection)
    .bind(entry_id)
    .bind(hash)
    .bind(i64::try_from(identity.dim).expect("a slice length fits an i64"))
    .fetch_all(executor)
    .await;
    let stored = match stored {
        Ok(rows) => rows,
        Err(error) => return internal(format!("document vectors could not be read: {error}")),
    };
    let mut vectors = Vec::with_capacity(stored.len());
    for (section_id, section_fingerprint, blob) in stored {
        match decode_vector(&blob, identity.dim) {
            SpokeResult::Ok(vector) => vectors.push((section_id, section_fingerprint, vector)),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    }
    SpokeResult::Ok(vectors)
}

/// Deletes one section's vector for one fingerprint under one identity, leaving other identities
/// and other fingerprints untouched.
pub async fn delete_document_vector<'e, E>(
    executor: E,
    collection: &str,
    entry_id: &str,
    section_id: &str,
    section_fingerprint: &str,
    identity: &EmbeddingIdentity,
) -> SpokeResult<u64>
where
    E: Executor<'e, Database = Sqlite>,
{
    let hash = ok!(identity_hash_of(identity));
    let deleted = sqlx::query(
        "DELETE FROM vectors \
         WHERE collection = ?1 AND entry_id = ?2 AND section_id = ?3 \
           AND section_fingerprint = ?4 AND identity_hash = ?5",
    )
    .bind(collection)
    .bind(entry_id)
    .bind(section_id)
    .bind(section_fingerprint)
    .bind(hash)
    .execute(executor)
    .await;
    match deleted {
        Ok(deleted) => SpokeResult::Ok(deleted.rows_affected()),
        Err(error) => internal(format!("document vector could not be deleted: {error}")),
    }
}

/// Deletes every stored document vector under one identity hash.
pub async fn delete_document_identity_vectors<'e, E>(
    executor: E,
    identity_hash: &str,
) -> SpokeResult<u64>
where
    E: Executor<'e, Database = Sqlite>,
{
    let deleted = sqlx::query("DELETE FROM vectors WHERE identity_hash = ?1")
        .bind(identity_hash)
        .execute(executor)
        .await;
    match deleted {
        Ok(deleted) => SpokeResult::Ok(deleted.rows_affected()),
        Err(error) => internal(format!(
            "document identity vectors could not be deleted: {error}"
        )),
    }
}

/// One knowledge entry's vector under one identity and current revision.
///
/// The revision is freshness, not part of the key: a write replaces the row for that
/// entry/identity and records the revision it embeds.
pub async fn upsert_knowledge_vector<'e, E>(
    executor: E,
    collection: &str,
    entry_id: &str,
    revision: u64,
    identity: &EmbeddingIdentity,
    vector: &[f32],
) -> SpokeResult<()>
where
    E: Executor<'e, Database = Sqlite>,
{
    let stored_revision = ok!(positive_integer(revision, "entry revision"));
    let hash = ok!(identity_hash_of(identity));
    if vector.len() != identity.dim {
        return spoke_reject(
            SpokeRejectCode::InvalidInput,
            format!(
                "vector has {} components under a {}-dimension identity",
                vector.len(),
                identity.dim
            ),
            None,
        );
    }
    let blob = match encode_vector(vector) {
        SpokeResult::Ok(blob) => blob,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let written = sqlx::query(
        "INSERT INTO knowledge_vectors \
         (collection, entry_id, identity_hash, revision, provider_id, model_id, model_version, \
          dim, embedding) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
         ON CONFLICT (collection, entry_id, identity_hash) DO UPDATE SET \
         revision = excluded.revision, provider_id = excluded.provider_id, \
         model_id = excluded.model_id, model_version = excluded.model_version, \
         dim = excluded.dim, embedding = excluded.embedding",
    )
    .bind(collection)
    .bind(entry_id)
    .bind(hash)
    .bind(stored_revision)
    .bind(&identity.provider_id)
    .bind(&identity.model_id)
    .bind(&identity.model_version)
    .bind(i64::try_from(identity.dim).expect("a slice length fits an i64"))
    .bind(blob)
    .execute(executor)
    .await;
    match written {
        Ok(_) => SpokeResult::Ok(()),
        Err(error) => internal(format!("knowledge vector could not be written: {error}")),
    }
}

/// One knowledge entry's vector under one identity at the exact revision, or `None` when absent,
/// stale, or stored under another identity or dimension.
pub async fn read_knowledge_vector<'e, E>(
    executor: E,
    collection: &str,
    entry_id: &str,
    revision: u64,
    identity: &EmbeddingIdentity,
) -> SpokeResult<Option<Vec<f32>>>
where
    E: Executor<'e, Database = Sqlite>,
{
    let wanted_revision = ok!(positive_integer(revision, "entry revision"));
    let wanted_dim = ok!(positive_integer(identity.dim as u64, "dimension"));
    let hash = ok!(identity_hash_of(identity));
    let row: Result<Option<(i64, i64, Vec<u8>)>, sqlx::Error> = sqlx::query_as(
        "SELECT revision, dim, embedding FROM knowledge_vectors \
         WHERE collection = ?1 AND entry_id = ?2 AND identity_hash = ?3 \
           AND revision = ?4 AND dim = ?5",
    )
    .bind(collection)
    .bind(entry_id)
    .bind(hash)
    .bind(wanted_revision)
    .bind(wanted_dim)
    .fetch_optional(executor)
    .await;
    let row = match row {
        Ok(row) => row,
        Err(error) => return internal(format!("knowledge vector could not be read: {error}")),
    };
    let Some((_, _, blob)) = row else {
        return SpokeResult::Ok(None);
    };
    match decode_vector(&blob, identity.dim) {
        SpokeResult::Ok(vector) => SpokeResult::Ok(Some(vector)),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// A page of knowledge entry vectors under one identity hash, in page order.
///
/// A row is a hit only when its revision and dimension match the page entry; any mismatch is a
/// miss rather than an approximation.
pub async fn read_knowledge_vectors<'e, E>(
    executor: E,
    collection: &str,
    identity_hash: &str,
    page: &[(&str, u64)],
    dim: usize,
) -> SpokeResult<Vec<Option<Vec<f32>>>>
where
    E: Executor<'e, Database = Sqlite>,
{
    let stored_dim = match i64::try_from(dim) {
        Ok(stored) if stored > 0 => stored,
        _ => {
            return spoke_reject(
                SpokeRejectCode::InvalidInput,
                format!("dimension {dim} is not a positive integer"),
                None,
            )
        }
    };
    let mut revisions = Vec::with_capacity(page.len());
    for (_, revision) in page {
        revisions.push(ok!(positive_integer(*revision, "entry revision")));
    }
    if page.is_empty() {
        return SpokeResult::Ok(Vec::new());
    }
    let ids: Vec<&str> = page.iter().map(|(entry_id, _)| *entry_id).collect();
    let ids = match serde_json::to_string(&ids) {
        Ok(ids) => ids,
        Err(error) => return internal(format!("page ids could not be encoded: {error}")),
    };
    let stored: Result<Vec<(String, i64, Vec<u8>)>, sqlx::Error> = sqlx::query_as(
        "SELECT entry_id, revision, embedding FROM knowledge_vectors \
         WHERE collection = ?1 AND identity_hash = ?2 AND dim = ?3 \
         AND entry_id IN (SELECT value FROM json_each(?4))",
    )
    .bind(collection)
    .bind(identity_hash)
    .bind(stored_dim)
    .bind(ids)
    .fetch_all(executor)
    .await;
    let stored = match stored {
        Ok(rows) => rows,
        Err(error) => return internal(format!("knowledge vectors could not be read: {error}")),
    };
    let mut found: std::collections::HashMap<String, (i64, Vec<u8>)> = stored
        .into_iter()
        .map(|(entry_id, revision, blob)| (entry_id, (revision, blob)))
        .collect();
    let mut vectors = Vec::with_capacity(page.len());
    for ((entry_id, _), revision) in page.iter().zip(revisions) {
        let vector = match found.remove(*entry_id) {
            None => None,
            Some((stored_revision, _)) if stored_revision != revision => None,
            Some((_, blob)) => match decode_vector(&blob, dim) {
                SpokeResult::Ok(vector) => Some(vector),
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            },
        };
        vectors.push(vector);
    }
    SpokeResult::Ok(vectors)
}

/// Deletes one knowledge entry's vector under one identity, leaving other identities untouched.
pub async fn delete_knowledge_vector<'e, E>(
    executor: E,
    collection: &str,
    entry_id: &str,
    identity: &EmbeddingIdentity,
) -> SpokeResult<u64>
where
    E: Executor<'e, Database = Sqlite>,
{
    let hash = ok!(identity_hash_of(identity));
    let deleted = sqlx::query(
        "DELETE FROM knowledge_vectors \
         WHERE collection = ?1 AND entry_id = ?2 AND identity_hash = ?3",
    )
    .bind(collection)
    .bind(entry_id)
    .bind(hash)
    .execute(executor)
    .await;
    match deleted {
        Ok(deleted) => SpokeResult::Ok(deleted.rows_affected()),
        Err(error) => internal(format!("knowledge vector could not be deleted: {error}")),
    }
}

/// Deletes every knowledge vector of one entry across all embedding identities.
pub async fn delete_knowledge_entry_vectors<'e, E>(
    executor: E,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<u64>
where
    E: Executor<'e, Database = Sqlite>,
{
    let deleted =
        sqlx::query("DELETE FROM knowledge_vectors WHERE collection = ?1 AND entry_id = ?2")
            .bind(collection)
            .bind(entry_id)
            .execute(executor)
            .await;
    match deleted {
        Ok(deleted) => SpokeResult::Ok(deleted.rows_affected()),
        Err(error) => internal(format!(
            "knowledge entry vectors could not be deleted: {error}"
        )),
    }
}

/// Deletes every stored knowledge vector under one identity hash.
pub async fn delete_knowledge_identity_vectors<'e, E>(
    executor: E,
    identity_hash: &str,
) -> SpokeResult<u64>
where
    E: Executor<'e, Database = Sqlite>,
{
    let deleted = sqlx::query("DELETE FROM knowledge_vectors WHERE identity_hash = ?1")
        .bind(identity_hash)
        .execute(executor)
        .await;
    match deleted {
        Ok(deleted) => SpokeResult::Ok(deleted.rows_affected()),
        Err(error) => internal(format!(
            "knowledge identity vectors could not be deleted: {error}"
        )),
    }
}

/// The canonical identity hash of a structured identity.
fn identity_hash_of(identity: &EmbeddingIdentity) -> SpokeResult<String> {
    identity_hash(
        &identity.provider_id,
        &identity.model_id,
        &identity.model_version,
        identity.dim,
    )
}

fn positive_integer(value: u64, label: &str) -> SpokeResult<i64> {
    match i64::try_from(value) {
        Ok(stored) if stored > 0 => SpokeResult::Ok(stored),
        _ => spoke_reject(
            SpokeRejectCode::InvalidInput,
            format!("{label} {value} is not a positive integer"),
            None,
        ),
    }
}

/// Deletes one retired identity's whole partition through the identity index.
///
/// The storage layer neither drains nor blocks a fill already in flight for that identity: a fill
/// that commits afterwards re-creates rows, so a caller that needs the partition to stay gone
/// quiesces those fills first. Pass the trusted retired hash, never a request value; other
/// identities and their rows are untouched.
pub async fn delete_identity_vectors<'e, E>(executor: E, identity_hash: &str) -> SpokeResult<u64>
where
    E: Executor<'e, Database = Sqlite>,
{
    let deleted = sqlx::query("DELETE FROM memory_embedding_vectors WHERE identity_hash = ?1")
        .bind(identity_hash)
        .execute(executor)
        .await;
    match deleted {
        Ok(deleted) => SpokeResult::Ok(deleted.rows_affected()),
        Err(error) => internal(format!("identity vectors could not be deleted: {error}")),
    }
}

/// Deletes every stored vector of one record: a tombstone keeps no vector, so the record's rows
/// are pruned inside the tombstone's own transaction.
///
/// One statement over the `(record_id, identity_hash)` primary key; other records' rows and the
/// other identities of this record are untouched.
pub async fn delete_record_vectors<'e, E>(executor: E, record_id: &str) -> SpokeResult<u64>
where
    E: Executor<'e, Database = Sqlite>,
{
    let deleted = sqlx::query("DELETE FROM memory_embedding_vectors WHERE record_id = ?1")
        .bind(record_id)
        .execute(executor)
        .await;
    match deleted {
        Ok(deleted) => SpokeResult::Ok(deleted.rows_affected()),
        Err(error) => internal(format!("record vectors could not be deleted: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Holds the store's one connection for the fixture statements that run on it.
    async fn hold(store: &crate::MindStore) -> crate::ConnectionLease {
        store
            .connection()
            .acquire()
            .await
            .expect("the store's connection")
    }

    fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
        match result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("{context}: rejected with {reject:?}"),
        }
    }

    fn expect_reject<T: std::fmt::Debug>(result: SpokeResult<T>) -> SpokeRejectCode {
        expect_reject_detail(result).code
    }

    fn expect_reject_detail<T: std::fmt::Debug>(
        result: SpokeResult<T>,
    ) -> spoke_operations::SpokeReject {
        match result {
            SpokeResult::Ok(value) => panic!("expected a rejection, got {value:?}"),
            SpokeResult::Reject(reject) => reject,
        }
    }

    fn hash(provider_id: &str, model_id: &str, model_version: &str, dim: usize) -> String {
        expect_ok(
            identity_hash(provider_id, model_id, model_version, dim),
            "identity hash",
        )
    }

    #[test]
    fn identity_hash_is_stable_and_separates_every_field() {
        let base = hash("provider", "model", "version", 384);
        assert_eq!(base.len(), 64);
        assert_eq!(
            base,
            "c7080bec0470e074e297630e4f9124cf56d6510dad8d726152ba1b8ebcdf4fc4"
        );
        assert!(base
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
        assert_eq!(base, hash("provider", "model", "version", 384));

        for other in [
            hash("provider2", "model", "version", 384),
            hash("provider", "model2", "version", 384),
            hash("provider", "model", "version2", 384),
            hash("provider", "model", "version", 1024),
            hash(" provider", "model", "version", 384),
        ] {
            assert_ne!(base, other);
        }
        assert_eq!(
            expect_reject(identity_hash("provider", "model", "version", 0)),
            SpokeRejectCode::InvalidInput
        );
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn identity_hash_bounds_dimension_by_the_canonical_safe_range() {
        let largest = MAX_CANONICAL_DIM as usize;
        let bounded = hash("provider", "model", "version", largest);
        assert_eq!(bounded.len(), 64);

        let beyond = largest + 1;
        let reject = expect_reject_detail(identity_hash("provider", "model", "version", beyond));
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
        assert_eq!(
            reject.message,
            format!("dimension {beyond} exceeds the canonical safe integer range")
        );
    }

    /// On 32-bit targets the safe-integer ceiling is unreachable: `usize` tops out below it, so the
    /// blob-length guard is the bound that actually fires.
    #[cfg(target_pointer_width = "32")]
    #[test]
    fn identity_hash_bounds_dimension_by_the_vector_blob_length() {
        let largest = usize::MAX / size_of::<f32>();
        let bounded = hash("provider", "model", "version", largest);
        assert_eq!(bounded.len(), 64);

        let beyond = largest + 1;
        let reject = expect_reject_detail(identity_hash("provider", "model", "version", beyond));
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
        assert_eq!(
            reject.message,
            format!("dimension {beyond} has no representable vector blob length")
        );
    }

    #[test]
    fn vector_codec_round_trips_component_bits() {
        let vector = [0.5f32, -1.0, f32::MIN_POSITIVE, 3.25];
        let blob = expect_ok(encode_vector(&vector), "encode");
        assert_eq!(blob.len(), vector.len() * 4);
        assert_eq!(blob[0..4], 0.5f32.to_le_bytes());

        let decoded = expect_ok(decode_vector(&blob, vector.len()), "decode");
        assert_eq!(decoded, vector);
        for (left, right) in decoded.iter().zip(&vector) {
            assert_eq!(left.to_bits(), right.to_bits());
        }
    }

    #[test]
    fn vector_codec_rejects_malformed_vectors() {
        for vector in [
            vec![],
            vec![0.0, 0.0],
            vec![1.0, f32::NAN],
            vec![f32::INFINITY],
        ] {
            assert_eq!(
                expect_reject(encode_vector(&vector)),
                SpokeRejectCode::InvalidInput,
                "encode {vector:?}"
            );
        }
        let blob = expect_ok(encode_vector(&[1.0, 2.0]), "encode");
        assert_eq!(
            expect_reject(decode_vector(&blob, 3)),
            SpokeRejectCode::InvalidInput
        );
        assert_eq!(
            expect_reject(decode_vector(&blob[..7], 2)),
            SpokeRejectCode::InvalidInput
        );
        assert_eq!(
            expect_reject(decode_vector(&[0u8; 8], 2)),
            SpokeRejectCode::InvalidInput
        );
    }

    /// One page read through the batch lookup, as the binding uses it.
    async fn page_vectors(
        store: &crate::MindStore,
        identity: &str,
        page: &[(&str, u64)],
        dim: usize,
    ) -> Vec<Option<Vec<f32>>> {
        let mut lease = hold(store).await;
        expect_ok(
            read_record_vectors(&mut *lease, identity, page, dim).await,
            "read page",
        )
    }

    /// The table holds one row per record and identity, replaces the revision, and the identity
    /// index clears exactly one retired partition.
    #[tokio::test]
    async fn store_replaces_revisions_and_retires_one_identity() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = crate::MindStore::open(&dir.path().join("mindcore.db"))
            .await
            .expect("open store");
        let active = hash("provider", "model", "version", 2);
        let retired = hash("provider", "model", "old-version", 2);

        expect_ok(
            upsert_record_vector(&mut *hold(&store).await, "rec_1", &active, 1, &[1.0, 2.0]).await,
            "first write",
        );
        assert_eq!(
            page_vectors(&store, &active, &[("rec_1", 1)], 2).await,
            vec![Some(vec![1.0, 2.0])]
        );
        assert_eq!(
            page_vectors(&store, &active, &[("rec_1", 2)], 2).await,
            vec![None]
        );

        expect_ok(
            upsert_record_vector(&mut *hold(&store).await, "rec_1", &active, 2, &[3.0, 4.0]).await,
            "replace revision",
        );
        assert_eq!(
            page_vectors(&store, &active, &[("rec_1", 2)], 2).await,
            vec![Some(vec![3.0, 4.0])]
        );
        assert_eq!(
            page_vectors(&store, &active, &[("rec_1", 1)], 2).await,
            vec![None]
        );

        expect_ok(
            upsert_record_vector(&mut *hold(&store).await, "rec_1", &retired, 2, &[3.0, 4.0]).await,
            "write retired identity",
        );
        assert_eq!(
            expect_ok(
                delete_identity_vectors(&mut *hold(&store).await, &retired).await,
                "retire"
            ),
            1
        );
        assert_eq!(
            page_vectors(&store, &retired, &[("rec_1", 2)], 2).await,
            vec![None]
        );
        assert_eq!(
            page_vectors(&store, &active, &[("rec_1", 2)], 2).await,
            vec![Some(vec![3.0, 4.0])]
        );

        store.close().await;
    }

    /// One page read keeps the exact per-record hit semantics in page order: a current row hits,
    /// a stale revision, another identity, another dimension and an absent row are misses.
    #[tokio::test]
    async fn page_lookup_keeps_exact_hit_semantics() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = crate::MindStore::open(&dir.path().join("mindcore.db"))
            .await
            .expect("open store");
        let active = hash("provider", "model", "version", 2);
        let other = hash("provider", "model", "other", 2);
        for (record_id, revision) in [("rec_hit", 3), ("rec_stale", 1), ("rec_second", 2)] {
            expect_ok(
                upsert_record_vector(
                    &mut *hold(&store).await,
                    record_id,
                    &active,
                    revision,
                    &[1.0, 0.0],
                )
                .await,
                "write",
            );
        }
        expect_ok(
            upsert_record_vector(
                &mut *hold(&store).await,
                "rec_other",
                &other,
                3,
                &[1.0, 0.0],
            )
            .await,
            "write another identity",
        );

        assert_eq!(
            page_vectors(
                &store,
                &active,
                &[
                    ("rec_hit", 3),
                    ("rec_stale", 2),
                    ("rec_other", 3),
                    ("rec_missing", 1),
                    ("rec_second", 2),
                ],
                2,
            )
            .await,
            vec![Some(vec![1.0, 0.0]), None, None, None, Some(vec![1.0, 0.0])],
            "one entry per page row, exact hits only"
        );
        assert_eq!(
            page_vectors(&store, &active, &[("rec_hit", 3)], 3).await,
            vec![None]
        );

        store.close().await;
    }

    /// Direct SQL cannot store a non-integral revision or dimension, a non-integer type, or a
    /// blob whose length disagrees with the dimension.
    #[tokio::test]
    async fn schema_rejects_non_integral_and_mismatched_rows() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = crate::MindStore::open(&dir.path().join("mindcore.db"))
            .await
            .expect("open store");
        let rejected = [
            "INSERT INTO memory_embedding_vectors VALUES ('rec_2', 'id', 0.5, 2, x'0000000000000000')",
            "INSERT INTO memory_embedding_vectors VALUES ('rec_2', 'id', 1, 1.5, x'000000000000')",
            "INSERT INTO memory_embedding_vectors VALUES ('rec_2', 'id', 1, 2, x'00000000000000')",
            "INSERT INTO memory_embedding_vectors VALUES ('rec_2', 'id', 0, 2, x'0000000000000000')",
        ];
        for sql in rejected {
            assert!(
                sqlx::query(sql)
                    .execute(&mut *hold(&store).await)
                    .await
                    .is_err(),
                "the schema must reject: {sql}"
            );
        }
        store.close().await;
    }
}
