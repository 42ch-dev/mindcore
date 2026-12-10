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

use mindcore_sqlite::{ConnectionHandle, TransactionGuard};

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

/// Every non-procedure section of one collection, with the document row and the cursor.
///
/// The rule loop reads only reserved kinds, but the answer is compared on the whole admitted group:
/// a section that becomes a hard rule beside the load must not be answered unseen. A procedure's
/// movement is soft and excluded here.
const COLLECTION_SECTIONS: &str = "\
SELECT s.collection, s.entry_id, s.section_id, s.kind, s.byte_start, s.byte_end, s.span_digest, \
       d.version, d.commit_sha, d.compiler, \
       c.projected_version, c.projected_commit, c.compiler_version \
FROM sections s \
JOIN documents d ON d.collection = s.collection AND d.entry_id = s.entry_id \
LEFT JOIN projection_cursors c ON c.collection = d.collection AND c.entry_id = d.entry_id \
WHERE s.collection = ?1 AND s.kind <> 'procedure' \
ORDER BY s.entry_id, s.byte_start, s.section_id";

/// The rule state one load is decided from, read on one lease so the statements name one commit.
#[derive(Debug, PartialEq, Eq)]
struct RuleSnapshot {
    rules: Vec<SectionRow>,
    facts: Vec<FactRow>,
    procedures: Vec<SectionRow>,
    /// Every non-procedure section row, whatever its kind: the group the answer is compared on.
    sections: Vec<SectionRow>,
}

impl RuleSnapshot {
    /// The section and Fact state the caller admitted, as the answer is compared on it.
    ///
    /// Every admission-applicable section row is kept, whatever its kind, so a section that becomes
    /// a hard rule beside the load is never answered unseen. A suppressed or conflicting section
    /// and every procedure are soft or hidden, so their movement is not a reason to refuse.
    async fn answered(&self, collection: &str, admission: &FrameAdmission) -> RuleSnapshot {
        let mut sections = Vec::new();
        for row in &self.sections {
            if let SpokeResult::Ok(Suppression::Applicable) = admission
                .decide(collection, &row.entry_id, &row.section_id)
                .await
            {
                sections.push(row.clone());
            }
        }
        RuleSnapshot {
            rules: Vec::new(),
            facts: self
                .facts
                .iter()
                .filter(|row| admission.fact_admitted(collection, &row.entry_id))
                .cloned()
                .collect(),
            procedures: Vec::new(),
            sections,
        }
    }
}

/// One rule or procedure section row with every column the load decides from.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SectionRow {
    collection: String,
    entry_id: String,
    section_id: String,
    kind: String,
    byte_start: i64,
    byte_end: i64,
    span_digest: String,
    version: i64,
    commit_sha: String,
    compiler: String,
    projected_version: Option<i64>,
    projected_commit: Option<String>,
    compiler_version: Option<String>,
}

impl SectionRow {
    /// Whether the rule document's cursor names the document row beside it.
    ///
    /// `Ok` when the triple agrees; `Err` carries what the cursor says instead, for the refusal
    /// text. A partial cursor row is corruption this layer never writes.
    fn cursor_agrees(&self) -> Result<(), String> {
        let (Some(projected_version), Some(projected_commit), Some(projected_compiler)) = (
            self.projected_version,
            self.projected_commit.as_deref(),
            self.compiler_version.as_deref(),
        ) else {
            if self.projected_version.is_none()
                && self.projected_commit.is_none()
                && self.compiler_version.is_none()
            {
                return Err(format!(
                    "has no cursor for the row's version {}, commit {}, compiler {}",
                    self.version, self.commit_sha, self.compiler
                ));
            }
            return Err("carries no readable cursor for the document row".to_string());
        };
        if projected_version == self.version
            && projected_commit == self.commit_sha
            && projected_compiler == self.compiler
        {
            return Ok(());
        }
        Err(format!(
            "names version {projected_version}, commit {projected_commit}, compiler \
             {projected_compiler} instead of the row's version {}, commit {}, compiler {}",
            self.version, self.commit_sha, self.compiler
        ))
    }
}

/// One candidate hard-rule Fact row, owned so the snapshot comparison covers it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FactRow {
    collection: String,
    entry_id: String,
    revision: i64,
    payload: String,
}

/// Read one consistent snapshot of `collection`'s rule state.
///
/// The three statements run in one explicit transaction, so they name one commit even if another
/// connection ever serves the same database. The lease is released before this returns, so every
/// admission, published-head and blob read the load makes afterwards runs with the tenant's one
/// connection free. `load_hard_rules` reads the snapshot again after those reads to prove the
/// state it answers with is still the store's.
async fn read_snapshot(
    connection: &ConnectionHandle,
    collection: &str,
) -> SpokeResult<RuleSnapshot> {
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
    let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN").await {
        Ok(transaction) => transaction,
        Err(error) => return storage("the rule sections could not be read", &error),
    };
    let rules: Vec<SectionRow> = match sqlx::query(RULE_SECTIONS)
        .bind(collection)
        .fetch_all(&mut **transaction)
        .await
    {
        Ok(rows) => rows.iter().map(section_row).collect(),
        Err(error) => {
            let _ = transaction.rollback().await;
            return storage("the rule sections could not be read", &error);
        }
    };
    let facts: Vec<FactRow> = match sqlx::query(RULE_FACTS)
        .bind(collection)
        .bind(HARD_RULE_ENTRY_TYPE)
        .fetch_all(&mut **transaction)
        .await
    {
        Ok(rows) => rows.iter().map(fact_row).collect(),
        Err(error) => {
            let _ = transaction.rollback().await;
            return storage("the rule facts could not be read", &error);
        }
    };
    let procedures: Vec<SectionRow> = match sqlx::query(PROCEDURE_SECTIONS)
        .bind(collection)
        .fetch_all(&mut **transaction)
        .await
    {
        Ok(rows) => rows.iter().map(section_row).collect(),
        Err(error) => {
            let _ = transaction.rollback().await;
            return storage("the procedure sections could not be read", &error);
        }
    };
    let sections: Vec<SectionRow> = match sqlx::query(COLLECTION_SECTIONS)
        .bind(collection)
        .fetch_all(&mut **transaction)
        .await
    {
        Ok(rows) => rows.iter().map(section_row).collect(),
        Err(error) => {
            let _ = transaction.rollback().await;
            return storage("the rule sections could not be read", &error);
        }
    };
    if let Err(error) = transaction.commit().await {
        return storage("the rule sections could not be read", &error);
    }
    SpokeResult::Ok(RuleSnapshot {
        rules,
        facts,
        procedures,
        sections,
    })
}

/// One section statement row, read whole.
fn section_row(row: &sqlx::sqlite::SqliteRow) -> SectionRow {
    SectionRow {
        collection: row.get("collection"),
        entry_id: row.get("entry_id"),
        section_id: row.get("section_id"),
        kind: row.get("kind"),
        byte_start: row.get("byte_start"),
        byte_end: row.get("byte_end"),
        span_digest: row.get("span_digest"),
        version: row.get("version"),
        commit_sha: row.get("commit_sha"),
        compiler: row.get("compiler"),
        projected_version: row.try_get("projected_version").ok().flatten(),
        projected_commit: row.try_get("projected_commit").ok().flatten(),
        compiler_version: row.try_get("compiler_version").ok().flatten(),
    }
}

/// One fact statement row, read whole.
fn fact_row(row: &sqlx::sqlite::SqliteRow) -> FactRow {
    FactRow {
        collection: row.get("collection"),
        entry_id: row.get("entry_id"),
        revision: row.get("revision"),
        payload: row.get("payload"),
    }
}

/// Load `collection`'s hard rules whole.
///
/// The store is read outside any transaction and once per `(entry_id, version)`, so a document
/// with several rule sections costs one blob read. The row state is read on one short lease and
/// that lease returns before this load's external reads: the tenant owns one connection, so
/// holding it across the admission, head and blob waits would starve every operation served
/// beside this load. Nothing here ranks, tokenises or scores.
pub async fn load_hard_rules(
    connection: &ConnectionHandle,
    store: &dyn DocumentStore,
    collection: &str,
    admission: &FrameAdmission,
    fence: &dyn RuleVersionFence,
) -> SpokeResult<RuleSet> {
    let snapshot = match read_snapshot(connection, collection).await {
        SpokeResult::Ok(snapshot) => snapshot,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let mut blobs: BTreeMap<(String, u64), Vec<u8>> = BTreeMap::new();
    let mut sections = Vec::new();
    let mut conflicts = Vec::new();
    // The head each applicable rule document was checked against: the state the answer is
    // revalidated on once the external reads are done.
    let mut heads: BTreeMap<String, mindcore_spi::RuleHead> = BTreeMap::new();
    for row in &snapshot.rules {
        let kind = row.kind.clone();
        debug_assert!(
            HARD_RULE_KINDS.contains(&kind.as_str()),
            "the statement selects only reserved kinds"
        );
        let entry_id = row.entry_id.clone();
        let section_id = row.section_id.clone();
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
        if let Err(detail) = row.cursor_agrees() {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                format!(
                    "rule section {collection}/{entry_id}/{section_id} cannot be loaded: the \
                     document's projection {detail}, so the rule set would be incomplete"
                ),
                None,
            );
        }
        let version = match u64::try_from(row.version) {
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
        let commit = row.commit_sha.clone();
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
        heads.insert(entry_id.clone(), head);

        let byte_start = match usize::try_from(row.byte_start) {
            Ok(offset) => offset,
            Err(_) => return corrupt("byte_start", "it is not a byte offset"),
        };
        let byte_end = match usize::try_from(row.byte_end) {
            Ok(offset) => offset,
            Err(_) => return corrupt("byte_end", "it is not a byte offset"),
        };
        let span_digest = row.span_digest.clone();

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

    let mut facts = Vec::new();
    for row in &snapshot.facts {
        let entry_id = row.entry_id.clone();
        if !admission.fact_admitted(collection, &entry_id) {
            continue;
        }
        let payload = row.payload.clone();
        let revision = row.revision;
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
            collection: row.collection.clone(),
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

    let mut procedures = Vec::new();
    let mut unanchored = Vec::new();
    for row in &snapshot.procedures {
        let kind = row.kind.clone();
        debug_assert_eq!(
            kind, PROCEDURE_KIND,
            "the statement selects only procedure sections"
        );
        let entry_id = row.entry_id.clone();
        let section_id = row.section_id.clone();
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
        if row.cursor_agrees().is_err() {
            unanchored.push(section(collection, &entry_id, &section_id));
            continue;
        }
        let version = match u64::try_from(row.version) {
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
        let commit = row.commit_sha.clone();
        if version != head.version || commit != head.commit {
            unanchored.push(section(collection, &entry_id, &section_id));
            continue;
        }
        let byte_start = match usize::try_from(row.byte_start) {
            Ok(offset) => offset,
            Err(_) => {
                unanchored.push(section(collection, &entry_id, &section_id));
                continue;
            }
        };
        let byte_end = match usize::try_from(row.byte_end) {
            Ok(offset) => offset,
            Err(_) => {
                unanchored.push(section(collection, &entry_id, &section_id));
                continue;
            }
        };
        let span_digest = row.span_digest.clone();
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

    // The external reads above ran with the tenant's connection free, so another operation could
    // have published, compiled or revoked between them. A store-only publication moves the head
    // without touching a row, so each applicable rule document's head is read again after its
    // bytes: a moved one refuses, because the answer would be stale.
    for (entry_id, verified) in &heads {
        let head = match fence.head(collection, entry_id).await {
            SpokeResult::Ok(Some(head)) => head,
            SpokeResult::Ok(None) => {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    format!(
                        "rule section {collection}/{entry_id} has no live published head any \
                         more, so the rule set would be incomplete"
                    ),
                    None,
                );
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if head.version != verified.version || head.commit != verified.commit {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                format!(
                    "rule document {collection}/{entry_id} published version {} at commit {} \
                     while the rule set was loaded, so the rule set would be stale",
                    head.version, head.commit
                ),
                None,
            );
        }
    }

    // The rows the answer is built from must still be the store's rows: a suppressed or
    // conflicting section and a procedure may move beside the load, an admitted section of any
    // kind — including one that became a hard rule — or an admitted Fact may not.
    let current = match read_snapshot(connection, collection).await {
        SpokeResult::Ok(current) => current,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    if current.answered(collection, admission).await
        != snapshot.answered(collection, admission).await
    {
        return spoke_reject(
            SpokeRejectCode::InternalError,
            format!(
                "the rule state of {collection} changed while it was loaded, so the rule set \
                 would mix two states"
            ),
            None,
        );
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
