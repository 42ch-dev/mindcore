//! The narrow reader: every applicable hard constraint of one collection, loaded whole before any
//! search runs (HCR).
//!
//! Two stored shapes carry a hard constraint, and both are loaded here and nowhere ranked:
//! sections of the reserved kinds `rule` and `rule.waivable`, and live Facts whose payload carries
//! the reserved `entry_type`. A section's bytes come from the document store at the pinned
//! projection version and are verified against the row's `span_digest`; a mismatch is a refusal,
//! never a repaired copy, so a frame can carry every rule byte-for-byte (HCR:83). A Fact is loaded
//! with its stored payload and its `source_anchor` exactly as stored, so the anchor round-trips
//! and a packed item can be walked back to the bytes it came from.
//!
//! The reader names one collection — the admitted scope's primary collection — and every statement
//! is bound to it. A rule in a shared collection is not the primary collection's and is not read
//! before the admitted read set exists (S6).

use std::collections::BTreeMap;

use mindcore_spi::knowledge::{DocumentRef, DocumentStore, DocumentVersion};
use mindcore_spi::retrieval::{HARD_RULE_ENTRY_TYPE, HARD_RULE_KINDS};
use serde_json::Value;
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};
use sqlx::{Row, SqlitePool};

/// One reserved-kind section, hydrated at the pinned projection version.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleSection {
    pub collection: String,
    pub entry_id: String,
    pub section_id: String,
    pub kind: String,
    /// The projection version the bytes were read at.
    pub version: u64,
    /// The section's bytes, hashed to the row's `span_digest` on the way out.
    pub bytes: Vec<u8>,
}

/// One live Fact whose payload carries the reserved `entry_type`.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleFact {
    pub collection: String,
    pub entry_id: String,
    /// The stored `source_anchor`, unchanged; `None` when the payload carries none.
    pub source_anchor: Option<Value>,
    /// The whole stored payload, so a frame carries the Fact as stored.
    pub payload: Value,
}

/// Every applicable hard rule of one collection.
#[derive(Clone, Debug, PartialEq)]
pub struct HardRules {
    pub collection: String,
    pub sections: Vec<RuleSection>,
    pub facts: Vec<RuleFact>,
}

/// The reserved-kind sections of one collection, at the version their projection names.
///
/// The join is the projection's own visibility rule: the document row and its cursor must name
/// the same version, commit and compiler, or the rows beside them are not the ones a read would
/// serve. Index readiness is not required — a rule's bytes come from the store, not the lexical
/// index — so a partially indexed document still supplies its rules.
const RULE_SECTIONS: &str = "\
SELECT s.collection, s.entry_id, s.section_id, s.kind, s.byte_start, s.byte_end, s.span_digest, \
       d.version \
FROM sections s \
JOIN documents d ON d.collection = s.collection AND d.entry_id = s.entry_id \
JOIN projection_cursors c ON c.collection = d.collection AND c.entry_id = d.entry_id \
WHERE s.collection = ?1 \
  AND c.projected_version = d.version \
  AND c.projected_commit = d.commit_sha \
  AND c.compiler_version = d.compiler \
ORDER BY s.entry_id, s.byte_start, s.section_id";

/// The live Facts of one collection whose payload carries the reserved `entry_type`.
///
/// The liveness predicate is the read path's: a superseded row is retired, and a revoked row is
/// not loaded even though its row and payload stay (RPS). `revoked_at` arrives with migration
/// `0008`; this track is cut before it, so the isolated test adds the column locally while the
/// query keeps the clause the pair-merged schema serves.
const RULE_FACTS: &str = "\
SELECT collection, entry_id, payload FROM knowledge_entries \
WHERE collection = ?1 AND superseded_by IS NULL AND revoked_at IS NULL \
  AND json_extract(payload, '$.entry_type') = ?2 \
ORDER BY entry_id";

/// Load `collection`'s hard rules whole.
///
/// The store is read outside any transaction and once per `(entry_id, version)`, so a document
/// with several rule sections costs one blob read. Nothing here ranks, tokenises or scores.
pub async fn load_hard_rules(
    pool: &SqlitePool,
    store: &dyn DocumentStore,
    collection: &str,
) -> SpokeResult<HardRules> {
    let rows = match sqlx::query(RULE_SECTIONS)
        .bind(collection)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(error) => return storage("the rule sections could not be read", &error),
    };
    let mut blobs: BTreeMap<(String, u64), Vec<u8>> = BTreeMap::new();
    let mut sections = Vec::new();
    for row in &rows {
        let kind: String = row.get("kind");
        if !HARD_RULE_KINDS.contains(&kind.as_str()) {
            continue;
        }
        let entry_id: String = row.get("entry_id");
        let section_id: String = row.get("section_id");
        let version = match u64::try_from(row.get::<i64, _>("version")) {
            Ok(version) => version,
            Err(_) => return corrupt("version", "it is not a positive version number"),
        };
        let byte_start = match usize::try_from(row.get::<i64, _>("byte_start")) {
            Ok(offset) => offset,
            Err(_) => return corrupt("byte_start", "it is not a byte offset"),
        };
        let byte_end = match usize::try_from(row.get::<i64, _>("byte_end")) {
            Ok(offset) => offset,
            Err(_) => return corrupt("byte_end", "it is not a byte offset"),
        };
        let span_digest: String = row.get("span_digest");

        let key = (entry_id.clone(), version);
        if !blobs.contains_key(&key) {
            let document = DocumentRef {
                collection: collection.to_string(),
                entry_id: entry_id.clone(),
            };
            let bytes = match store
                .blob(&DocumentVersion {
                    document: document.clone(),
                    version,
                })
                .await
            {
                Ok(bytes) => bytes,
                Err(error) => {
                    return spoke_reject(
                        SpokeRejectCode::InternalError,
                        format!(
                            "version {version} of {collection}/{entry_id} could not be read for \
                             its rule sections: {error}"
                        ),
                        None,
                    )
                }
            };
            blobs.insert(key.clone(), bytes);
        }
        let bytes = blobs
            .get(&key)
            .expect("the document's bytes were just read or already held");
        let Some(span) = bytes.get(byte_start..byte_end) else {
            return corrupt(
                "byte_end",
                &format!(
                    "{collection}/{entry_id}/{section_id} names {byte_start}..{byte_end} of a \
                     {}-byte version",
                    bytes.len()
                ),
            );
        };
        if span_digest_bytes(span) != span_digest {
            return corrupt(
                "span_digest",
                &format!(
                    "{collection}/{entry_id}/{section_id} does not hash to the digest its section \
                     row stores"
                ),
            );
        }
        sections.push(RuleSection {
            collection: collection.to_string(),
            entry_id,
            section_id,
            kind,
            version,
            bytes: span.to_vec(),
        });
    }

    let rows = match sqlx::query(RULE_FACTS)
        .bind(collection)
        .bind(HARD_RULE_ENTRY_TYPE)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(error) => return storage("the rule facts could not be read", &error),
    };
    let mut facts = Vec::new();
    for row in &rows {
        let payload: String = row.get("payload");
        let payload: Value = match serde_json::from_str(&payload) {
            Ok(payload) => payload,
            Err(error) => {
                return corrupt("payload", &format!("it is not JSON: {error}"));
            }
        };
        let source_anchor = payload
            .get("source_anchor")
            .filter(|anchor| !anchor.is_null())
            .cloned();
        facts.push(RuleFact {
            collection: row.get("collection"),
            entry_id: row.get("entry_id"),
            source_anchor,
            payload,
        });
    }

    SpokeResult::Ok(HardRules {
        collection: collection.to_string(),
        sections,
        facts,
    })
}

/// BLAKE3-128 of `bytes` as 32 lowercase hex: the value `sections.span_digest` stores, rendered by
/// the compiler's `digest::digest` (crate-private there, so the five lines are repeated here).
fn span_digest_bytes(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut out = [0u8; 16];
    blake3::Hasher::new()
        .update(bytes)
        .finalize_xof()
        .fill(&mut out);
    let mut hex = String::with_capacity(32);
    for byte in out {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn storage<T>(context: &str, error: &sqlx::Error) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!("{context}: {error}"),
        None,
    )
}

fn corrupt<T>(column: &str, detail: &str) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!("stored {column} is not a value this layer writes: {detail}"),
        None,
    )
}
