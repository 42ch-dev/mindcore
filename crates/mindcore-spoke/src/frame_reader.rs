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
//! **Fact admission belongs to the frame pack.** The reader returns every live rule Fact as
//! stored; the pack that receives them applies the caller's Fact admission, so this module never
//! decides whether a returned Fact may enter a frame.
//!
//! **Suppression is the caller's decision.** A reserved-kind section is returned only when the
//! caller's [`RuleSuppression`] says it is applicable. A section a valid successor retires, or one
//! the caller is not admitted to, is dropped; a section whose suppression is undecidable is not
//! returned as applicable and is named in [`HardRules::conflicts`], so the assembly caller can set
//! `conflict_pending` (HCR:35,85; RPS). The trait keeps this module independent of the lineage
//! index: the T-W-backed implementation is supplied by the frame assembly that owns migration
//! `0008`'s tables.
//!
//! **A stale projection is a refusal, for an applicable rule only.** Every applicable
//! reserved-kind section requires a cursor naming the document row it was compiled from; a missing
//! or disagreeing cursor makes the load refuse by name, because the alternative is a
//! usable-looking rule set that silently lost a rule. Agreement between the cursor and the row is
//! not freshness on its own — both can lag the published head together, or name a commit the head
//! no longer carries at the same version — so the caller also supplies the authoritative head, and
//! a rule compiled from another version or commit refuses by name. A suppressed or unadmitted
//! section is decided before any of that state is read, so a hidden document's projection neither
//! leaks nor blocks the load.
//!
//! The reader names one collection — the admitted scope's primary collection — and every statement
//! is bound to it. A rule in a shared collection is not the primary collection's and is not read
//! before the admitted read set exists (S6).

use std::collections::BTreeMap;

use mindcore_spi::knowledge::{DocumentRef, DocumentStore, DocumentVersion};
use mindcore_spi::retrieval::{
    RuleSuppression, RuleVersionFence, Suppression, HARD_RULE_ENTRY_TYPE, HARD_RULE_KINDS,
};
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
///
/// It is returned as stored and unadmitted: the frame pack applies the caller's Fact admission.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleFact {
    pub collection: String,
    pub entry_id: String,
    /// The stored `source_anchor`, unchanged; `None` when the payload carries none.
    pub source_anchor: Option<Value>,
    /// The whole stored payload, so a frame carries the Fact as stored.
    pub payload: Value,
}

/// One reserved-kind section whose suppression could not be decided.
///
/// It is excluded from [`HardRules::sections`]: an undecidable rule is not applicable. The
/// assembly caller reports it (HCR's `conflict_pending`) instead of packing it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleConflict {
    pub collection: String,
    pub entry_id: String,
    pub section_id: String,
}

/// Every applicable hard rule of one collection, plus the rules it could not decide.
#[derive(Clone, Debug, PartialEq)]
pub struct HardRules {
    pub collection: String,
    pub sections: Vec<RuleSection>,
    pub facts: Vec<RuleFact>,
    pub conflicts: Vec<RuleConflict>,
}

/// The reserved-kind sections of one collection, with the document row and its cursor.
///
/// The reserved kinds are selected by the statement, so a document's soft sections never cost a
/// row; the loop's kind check stays as an assertion on that predicate. The cursor is joined as an
/// optional row: a missing or disagreeing cursor is a decision in `load_hard_rules`, not a row the
/// statement silently discards. Index readiness is not required — a rule's bytes come from the
/// store, not the lexical index.
const RULE_SECTIONS: &str = "\
SELECT s.collection, s.entry_id, s.section_id, s.kind, s.byte_start, s.byte_end, s.span_digest, \
       d.version, d.commit_sha, d.compiler, \
       c.projected_version, c.projected_commit, c.compiler_version \
FROM sections s \
JOIN documents d ON d.collection = s.collection AND d.entry_id = s.entry_id \
LEFT JOIN projection_cursors c ON c.collection = d.collection AND c.entry_id = d.entry_id \
WHERE s.collection = ?1 AND s.kind IN ('rule', 'rule.waivable') \
ORDER BY s.entry_id, s.byte_start, s.section_id";

/// The live Facts of one collection whose payload carries the reserved `entry_type`.
///
/// The liveness predicate is the read path's: a superseded row is retired, and a revoked row is
/// not loaded even though its row and payload stay (RPS). `revoked_at` arrives with migration
/// `0008`, which this database carries.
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
    suppression: &dyn RuleSuppression,
    fence: &dyn RuleVersionFence,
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
    let mut conflicts = Vec::new();
    for row in &rows {
        let kind: String = row.get("kind");
        debug_assert!(
            HARD_RULE_KINDS.contains(&kind.as_str()),
            "the statement selects only reserved kinds"
        );
        let entry_id: String = row.get("entry_id");
        let section_id: String = row.get("section_id");
        // The caller's admission and suppression decision is asked first and by section identity
        // only. A suppressed or unadmitted section is skipped before its version, cursor or bytes
        // are read, so a hidden document's projection state is neither exposed nor allowed to
        // refuse an otherwise valid load.
        match suppression.decide(collection, &entry_id, &section_id).await {
            SpokeResult::Ok(Suppression::Applicable) => {}
            SpokeResult::Ok(Suppression::Suppressed) => continue,
            SpokeResult::Ok(Suppression::Conflict) => {
                conflicts.push(RuleConflict {
                    collection: collection.to_string(),
                    entry_id,
                    section_id,
                });
                continue;
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }

        // An applicable rule is only loadable from a projection that still names the document row
        // it was compiled from; anything else is a refusal, never a silently incomplete rule set.
        if let Err(detail) = cursor_agrees(row) {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                format!(
                    "rule section {collection}/{entry_id}/{section_id} cannot be loaded: the \
                     document's projection {detail}, so the rule set would be incomplete"
                ),
                None,
            );
        }
        let version = match u64::try_from(row.get::<i64, _>("version")) {
            Ok(version) => version,
            Err(_) => return corrupt("version", "it is not a positive version number"),
        };
        // Cursor and row can be stale together, so their agreement alone is not freshness: the
        // document's published head — version and commit — is the authority an applicable rule is
        // checked against. The compiler stamp stays with the cursor/document agreement above.
        let head = match fence.head(collection, &entry_id).await {
            SpokeResult::Ok(head) => head,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let commit: String = row.get("commit_sha");
        if version != head.version || commit != head.commit {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                format!(
                    "rule section {collection}/{entry_id}/{section_id} is compiled from version \
                     {version} at commit {commit}, while version {} at commit {} is published, so \
                     the rule set would be stale",
                    head.version, head.commit
                ),
                None,
            );
        }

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
        conflicts,
    })
}

/// Whether the rule document's cursor names the document row beside it.
///
/// `Ok` when the triple agrees; `Err` carries what the cursor says instead, for the refusal text.
/// A partial cursor row is corruption this layer never writes.
fn cursor_agrees(row: &sqlx::sqlite::SqliteRow) -> Result<(), String> {
    let version: i64 = row.get("version");
    let commit: String = row.get("commit_sha");
    let compiler: String = row.get("compiler");
    let (projected_version, projected_commit, projected_compiler) = match (
        row.try_get::<Option<i64>, _>("projected_version"),
        row.try_get::<Option<String>, _>("projected_commit"),
        row.try_get::<Option<String>, _>("compiler_version"),
    ) {
        (Ok(Some(projected_version)), Ok(Some(projected_commit)), Ok(Some(projected_compiler))) => {
            (projected_version, projected_commit, projected_compiler)
        }
        (Ok(None), Ok(None), Ok(None)) => {
            return Err(format!(
                "has no cursor for the row's version {version}, commit {commit}, compiler \
                 {compiler}"
            ));
        }
        _ => return Err("carries no readable cursor for the document row".to_string()),
    };
    if projected_version == version && projected_commit == commit && projected_compiler == compiler
    {
        return Ok(());
    }
    Err(format!(
        "names version {projected_version}, commit {projected_commit}, compiler \
         {projected_compiler} instead of the row's version {version}, commit {commit}, compiler \
         {compiler}"
    ))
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

/// Adapts the narrow reader to the in-process frame dependency seam.
pub struct FrameRuleReader {
    pub pool: SqlitePool,
}

#[async_trait::async_trait]
impl mindcore_spi::frame::RuleReader for FrameRuleReader {
    async fn read_rules(
        &self,
        documents: &dyn DocumentStore,
        collection: &str,
        suppression: &dyn RuleSuppression,
        freshness: &dyn RuleVersionFence,
    ) -> SpokeResult<Vec<mindcore_spi::frame_binding::FrameRule>> {
        let rules = match load_hard_rules(&self.pool, documents, collection, suppression, freshness)
            .await
        {
            SpokeResult::Ok(rules) => rules,
            SpokeResult::Reject(error) => return SpokeResult::Reject(error),
        };
        if !rules.facts.is_empty() || !rules.conflicts.is_empty() {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "frame Fact admission and conflict handling are unavailable",
                None,
            );
        }
        SpokeResult::Ok(
            rules
                .sections
                .into_iter()
                .map(|section| mindcore_spi::frame_binding::FrameRule {
                    collection: section.collection,
                    entry_id: section.entry_id,
                    section_id: Some(section.section_id),
                    kind: section.kind,
                    body: Value::from(section.bytes),
                })
                .collect(),
        )
    }
}
