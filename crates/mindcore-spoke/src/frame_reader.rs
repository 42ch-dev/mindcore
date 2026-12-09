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
//! Fact admission is independent of section suppression and is enforced at this reader boundary.
//!
//! **Suppression is the caller's decision.** A reserved-kind section is returned only when the
//! caller's [`RuleSuppression`] says it is applicable. A section a valid successor retires, or one
//! the caller is not admitted to, is dropped; a section whose suppression is undecidable is not
//! returned as applicable and is named in [`RuleSet::conflicts`], so the assembly caller can set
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
//! **Soft procedures are read beside the rules, under the soft rule.** A section whose `kind` is
//! `procedure` is returned in [`RuleSet::procedures`], in document position then section id, for
//! the frame's procedure part. It is soft content: a span that cannot be proven at the published
//! head — no live head, a missing blob, a disagreeing cursor or digest — is named in
//! [`RuleSet::unanchored`] and skipped, never a refusal, because a procedure must not halt the
//! frame (SPS). Only a failure to read the head at all refuses.
//!
//! The reader names one collection — the admitted scope's primary collection — and every statement
//! is bound to it. A rule in a shared collection is not the primary collection's and is not read
//! before the admitted read set exists (S6).

use std::collections::BTreeMap;

use mindcore_spi::frame::{
    FrameAdmission, ProcedureSection, RuleConflict, RuleFact, RuleSection, RuleSet,
};
use mindcore_spi::knowledge::{DocumentRef, DocumentStore, DocumentVersion, KnowledgeError};
use mindcore_spi::retrieval::{
    RuleSuppression, RuleVersionFence, Suppression, HARD_RULE_ENTRY_TYPE, HARD_RULE_KINDS,
    PROCEDURE_KIND,
};
use serde_json::Value;
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};
use sqlx::Row;

use mindcore_sqlite::ConnectionHandle;

/// Reads the published version and commit from one document history snapshot.
pub struct StoreRuleVersionFence<'a> {
    pub documents: &'a dyn DocumentStore,
}

#[async_trait::async_trait]
impl RuleVersionFence for StoreRuleVersionFence<'_> {
    async fn head(
        &self,
        collection: &str,
        entry_id: &str,
    ) -> SpokeResult<Option<mindcore_spi::RuleHead>> {
        let document = DocumentRef {
            collection: collection.to_owned(),
            entry_id: entry_id.to_owned(),
        };
        match self.documents.changes(&document).await {
            // Absent or tombstoned: a state, not a failure. The caller decides what it costs — a
            // rule set is incomplete without it, a procedure is named and skipped.
            Ok(history) => {
                SpokeResult::Ok(history.into_iter().last().filter(|head| !head.deleted).map(
                    |head| mindcore_spi::RuleHead {
                        version: head.version,
                        commit: head.commit.0,
                    },
                ))
            }
            Err(KnowledgeError::NotFound(_)) => SpokeResult::Ok(None),
            Err(error) => spoke_reject(
                SpokeRejectCode::InternalError,
                format!("the document's published head is unavailable: {error}"),
                None,
            ),
        }
    }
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

/// Candidate Facts are filtered by the caller's admitted read set, including supersession.
const RULE_FACTS: &str = "\
SELECT collection, entry_id, revision, payload FROM knowledge_entries \
WHERE collection = ?1 AND revoked_at IS NULL \
  AND json_extract(payload, '$.entry_type') = ?2 \
ORDER BY entry_id";

/// The soft-procedure sections of one collection, in document position then section id.
///
/// Unlike a rule section, a procedure is soft content: a row whose span cannot be proven at the
/// published head is named and skipped, never a refusal (SPS).
const PROCEDURE_SECTIONS: &str = "\
SELECT s.collection, s.entry_id, s.section_id, s.kind, s.byte_start, s.byte_end, s.span_digest, \
       d.version, d.commit_sha, d.compiler, \
       c.projected_version, c.projected_commit, c.compiler_version \
FROM sections s \
JOIN documents d ON d.collection = s.collection AND d.entry_id = s.entry_id \
LEFT JOIN projection_cursors c ON c.collection = d.collection AND c.entry_id = d.entry_id \
WHERE s.collection = ?1 AND s.kind = 'procedure' \
ORDER BY s.entry_id, s.byte_start, s.section_id";

/// Load `collection`'s hard rules whole.
///
/// The store is read outside any transaction and once per `(entry_id, version)`, so a document
/// with several rule sections costs one blob read. Nothing here ranks, tokenises or scores.
pub async fn load_hard_rules(
    connection: &ConnectionHandle,
    store: &dyn DocumentStore,
    collection: &str,
    admission: &FrameAdmission,
    fence: &dyn RuleVersionFence,
) -> SpokeResult<RuleSet> {
    // One lease for the whole load: the three reads below interleave with the caller's admission
    // decisions, and a collection read on two different leases could see two commits.
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(error) => {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                format!("the rule sections could not be read: {error}"),
                None,
            )
        }
    };
    let rows = match sqlx::query(RULE_SECTIONS)
        .bind(collection)
        .fetch_all(&mut *lease)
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
        match admission.decide(collection, &entry_id, &section_id).await {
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
        // checked against. The compiler stamp stays with the cursor/document agreement above. A
        // document with no live published head cannot carry a rule: the rule set would silently
        // lose it, so the load refuses by name.
        let head = match fence.head(collection, &entry_id).await {
            SpokeResult::Ok(Some(head)) => head,
            SpokeResult::Ok(None) => {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    format!(
                        "rule section {collection}/{entry_id}/{section_id} has no live published \
                         head, so the rule set would be incomplete"
                    ),
                    None,
                );
            }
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
        .fetch_all(&mut *lease)
        .await
    {
        Ok(rows) => rows,
        Err(error) => return storage("the rule facts could not be read", &error),
    };
    let mut facts = Vec::new();
    for row in &rows {
        let entry_id: String = row.get("entry_id");
        if !admission.fact_admitted(collection, &entry_id) {
            continue;
        }
        let payload: String = row.get("payload");
        let revision: i64 = row.get("revision");
        if !admission.fact_matches(
            collection,
            &entry_id,
            revision,
            blake3::hash(payload.as_bytes()).as_bytes(),
        ) {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the admitted rule fact changed",
                None,
            );
        }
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
            entry_id,
            source_anchor,
            payload,
        });
    }
    if facts.len()
        != admission
            .facts
            .keys()
            .filter(|(c, _)| c == collection)
            .count()
    {
        return spoke_reject(
            SpokeRejectCode::InternalError,
            "the admitted rule fact changed",
            None,
        );
    }

    let rows = match sqlx::query(PROCEDURE_SECTIONS)
        .bind(collection)
        .fetch_all(&mut *lease)
        .await
    {
        Ok(rows) => rows,
        Err(error) => return storage("the procedure sections could not be read", &error),
    };
    let mut procedures = Vec::new();
    let mut unanchored = Vec::new();
    for row in &rows {
        let kind: String = row.get("kind");
        debug_assert_eq!(
            kind, PROCEDURE_KIND,
            "the statement selects only procedure sections"
        );
        let entry_id: String = row.get("entry_id");
        let section_id: String = row.get("section_id");
        match admission.decide(collection, &entry_id, &section_id).await {
            SpokeResult::Ok(Suppression::Applicable) => {}
            SpokeResult::Ok(Suppression::Suppressed) => continue,
            SpokeResult::Ok(Suppression::Conflict) => {
                conflicts.push(section(collection, &entry_id, &section_id));
                continue;
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        // A procedure never halts the frame, so a span that cannot be proven is named and skipped
        // instead of refusing the load.
        if cursor_agrees(row).is_err() {
            unanchored.push(section(collection, &entry_id, &section_id));
            continue;
        }
        let version = match u64::try_from(row.get::<i64, _>("version")) {
            Ok(version) => version,
            Err(_) => {
                unanchored.push(section(collection, &entry_id, &section_id));
                continue;
            }
        };
        let head = match fence.head(collection, &entry_id).await {
            SpokeResult::Ok(Some(head)) => head,
            // No live published head: the span cannot be pinned, so the procedure is named and
            // skipped. A procedure never halts, and a global head-read failure still propagates.
            SpokeResult::Ok(None) => {
                unanchored.push(section(collection, &entry_id, &section_id));
                continue;
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let commit: String = row.get("commit_sha");
        if version != head.version || commit != head.commit {
            unanchored.push(section(collection, &entry_id, &section_id));
            continue;
        }
        let byte_start = match usize::try_from(row.get::<i64, _>("byte_start")) {
            Ok(offset) => offset,
            Err(_) => {
                unanchored.push(section(collection, &entry_id, &section_id));
                continue;
            }
        };
        let byte_end = match usize::try_from(row.get::<i64, _>("byte_end")) {
            Ok(offset) => offset,
            Err(_) => {
                unanchored.push(section(collection, &entry_id, &section_id));
                continue;
            }
        };
        let span_digest: String = row.get("span_digest");
        let key = (entry_id.clone(), version);
        if !blobs.contains_key(&key) {
            let document = DocumentRef {
                collection: collection.to_string(),
                entry_id: entry_id.clone(),
            };
            match store.blob(&DocumentVersion { document, version }).await {
                Ok(bytes) => {
                    blobs.insert(key.clone(), bytes);
                }
                Err(_) => {
                    unanchored.push(section(collection, &entry_id, &section_id));
                    continue;
                }
            }
        }
        let bytes = blobs
            .get(&key)
            .expect("the document's bytes were just read or already held");
        let Some(span) = bytes.get(byte_start..byte_end) else {
            unanchored.push(section(collection, &entry_id, &section_id));
            continue;
        };
        if span_digest_bytes(span) != span_digest {
            unanchored.push(section(collection, &entry_id, &section_id));
            continue;
        }
        procedures.push(ProcedureSection {
            collection: collection.to_string(),
            entry_id,
            section_id,
            kind,
            version,
            byte_start,
            byte_end,
            span_digest,
            bytes: span.to_vec(),
        });
    }

    SpokeResult::Ok(RuleSet {
        rules: sections,
        procedures,
        facts,
        conflicts,
        unanchored,
    })
}

/// The section identity a flag names.
fn section(collection: &str, entry_id: &str, section_id: &str) -> RuleConflict {
    RuleConflict {
        collection: collection.to_string(),
        entry_id: entry_id.to_string(),
        section_id: section_id.to_string(),
    }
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
