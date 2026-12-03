//! The derived views' statement layer: finding evidence, the review decisions it joins, the
//! re-anchor operations behind those decisions, the inbound lineage index and the container cache
//! identity.
//!
//! `finding_evidence`, `lineage_inbound`, `container_cache_keys` and the cited shapes are derived and
//! dropped by name on a rebuild; `finding_review_decisions` and `finding_reanchor_operations` are
//! authoritative and no rebuild touches them. The one drop list is
//! [`crate::projection::DERIVED_SET`], which carries all ten names; this module owns no drop of its
//! own.
//!
//! Evidence and a decision meet on one seven-member key, [`FindingKey`], so a recompute replaces
//! the evidence row and leaves the decision joined to it (`D14`).
//!
//! Every statement takes the tenant's pool: the tables carry no tenant column, because the database
//! file is the tenant.

use mindcore_base::ids::mint;
use serde_json::{json, Value};
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};
use sqlx::sqlite::Sqlite;
use sqlx::{Row, SqlitePool};

/// An anchor's owner, one fixed identity shape per kind (`derived-views-and-review.md` §3.3).
///
/// The shape is encoded as a JSON array rather than a joined spelling because `entry_id` may contain
/// `/` (`crates/mindcore-spi/src/knowledge/mod.rs:65-66`): `["collection","entry_id"]` and
/// `["collection","entry_id","record_id"]` stay comparable without a separator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner<'a> {
    /// The projected document itself: a document-level finding.
    Document {
        collection: &'a str,
        entry_id: &'a str,
    },
    /// A Fact, or a `world_fact` member of the carrier entry's payload.
    Fact {
        collection: &'a str,
        entry_id: &'a str,
    },
    /// A `knowledge_entries` row carrying an adoption anchor.
    AdoptedCopy {
        collection: &'a str,
        entry_id: &'a str,
    },
    /// A Belief or a carrier record, which share `cognition_records`.
    CognitionRecord {
        collection: &'a str,
        entry_id: &'a str,
        record_id: &'a str,
    },
}

impl Owner<'_> {
    /// The `owner_kind` column value.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Document { .. } => "document",
            Self::Fact { .. } => "fact",
            Self::AdoptedCopy { .. } => "adopted_copy",
            Self::CognitionRecord { .. } => "cognition_record",
        }
    }

    /// The collection the finding belongs to: the owner's, which can differ from the document's.
    pub fn collection(&self) -> &str {
        match self {
            Self::Document { collection, .. }
            | Self::Fact { collection, .. }
            | Self::AdoptedCopy { collection, .. }
            | Self::CognitionRecord { collection, .. } => collection,
        }
    }

    /// The `owner_identity` column value: the owner's address as a canonical JSON array.
    pub fn identity(&self) -> Value {
        match self {
            Self::Document {
                collection,
                entry_id,
            }
            | Self::Fact {
                collection,
                entry_id,
            }
            | Self::AdoptedCopy {
                collection,
                entry_id,
            } => json!([collection, entry_id]),
            Self::CognitionRecord {
                collection,
                entry_id,
                record_id,
            } => json!([collection, entry_id, record_id]),
        }
    }
}

/// The join key evidence and a decision meet on (§3.3), seven members and every one `NOT NULL`.
///
/// `section_id` is the empty string for a document-level finding, never NULL: SQL NULL never equals
/// another NULL, so a nullable member would let the key admit duplicates and make the join miss
/// every document-level decision. `owner_identity` is the owner's JSON array, so the two shapes stay
/// comparable. `document_version` is the source document's version — not the target's, and never a
/// commit — so a late target publication keeps the source key and the decision joined to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindingKey {
    /// The owner's collection.
    pub collection: String,
    pub owner_kind: String,
    pub owner_identity: Value,
    pub document_collection: String,
    pub document_entry_id: String,
    pub section_id: String,
    pub finding_kind: String,
    pub document_version: i64,
}

impl FindingKey {
    /// Builds the key an owner's finding is about, `section_id` empty for the whole document.
    pub fn new(
        owner: &Owner<'_>,
        document_collection: &str,
        document_entry_id: &str,
        section_id: &str,
        finding_kind: &str,
        document_version: i64,
    ) -> Self {
        Self {
            collection: owner.collection().to_string(),
            owner_kind: owner.kind().to_string(),
            owner_identity: owner.identity(),
            document_collection: document_collection.to_string(),
            document_entry_id: document_entry_id.to_string(),
            section_id: section_id.to_string(),
            finding_kind: finding_kind.to_string(),
            document_version,
        }
    }

    /// The same key under another finding kind: what a refresh needs when a target's publication
    /// turns one kind into another — `lineage_target_unpublished` into `section_deleted` — while
    /// every other member, the source's version above all, stays exactly as it was.
    pub fn rekind(&self, finding_kind: &str) -> Self {
        Self {
            finding_kind: finding_kind.to_string(),
            ..self.clone()
        }
    }

    /// The whole key as one canonical JSON array — the stored form of a source finding's key.
    pub fn json(&self) -> String {
        json!([
            self.collection,
            self.owner_kind,
            self.owner_identity,
            [self.document_collection, self.document_entry_id],
            self.section_id,
            self.finding_kind,
            self.document_version,
        ])
        .to_string()
    }
}

/// One finding's recomputed evidence: its key, the computed detail and the compiler it was computed
/// at. Derived, and replaced per document on every recompute.
#[derive(Clone, Debug, PartialEq)]
pub struct Evidence {
    pub key: FindingKey,
    pub evidence: Value,
    pub compiler_version: String,
    /// What the finding was classified against, so a refresh recomputes it from the projection
    /// instead of compiling the source at the cited version (§5.2).
    pub cited: Cited,
}

/// The cited version's shape a finding was classified against.
///
/// A section-level finding compares the cited section's fingerprint; a document-level one compares
/// the cited version's whole-document digest. Exactly the member its anchor kind names is `Some`;
/// both stay `None` when the cited version carries no such section, which is why the row produced no
/// finding.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cited {
    /// The version the anchor named, which the key's `document_version` is not.
    pub version: Option<u64>,
    pub fingerprint: Option<String>,
    pub digest: Option<String>,
}

/// The status a reviewer left a finding in.
///
/// `Reanchored` is written by the review flow's re-anchor alone: it means the reviewer moved the
/// owner's anchor to the document's current text through the ordinary write boundary, so a plain
/// decision write may not claim it (`served_review.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecisionStatus {
    Dismissed,
    Accepted,
    Acknowledged,
    Reanchored,
}

impl DecisionStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Dismissed => "dismissed",
            Self::Accepted => "accepted",
            Self::Acknowledged => "acknowledged",
            Self::Reanchored => "reanchored",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "dismissed" => Some(Self::Dismissed),
            "accepted" => Some(Self::Accepted),
            "acknowledged" => Some(Self::Acknowledged),
            "reanchored" => Some(Self::Reanchored),
            _ => None,
        }
    }
}

/// One human review decision. Authoritative: no rebuild drops it, reopens it or loses it, and a
/// decision whose owner is gone stays here and reads as orphaned.
#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    pub key: FindingKey,
    pub status: DecisionStatus,
    pub reviewer: String,
    pub decided_at: String,
    pub note: Option<String>,
}

/// One evidence row with the decision joined to it, if a reviewer left one.
#[derive(Clone, Debug, PartialEq)]
pub struct ReviewItem {
    pub evidence: Evidence,
    pub decision: Option<Decision>,
}

/// One inbound lineage binding: the target section a declared successor lands in, and the source
/// document whose findings a target projection must refresh.
///
/// The row names no finding key: a record names no anchor owner and no version, and one binding
/// produces several findings of different kinds, so the key is what the refresh recomputes rather
/// than an input it stores (§3.4, §5.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inbound {
    pub target_collection: String,
    pub target_entry_id: String,
    pub target_section_id: String,
    pub binding_id: String,
    pub source_collection: String,
    pub source_entry_id: String,
}

/// One source-first `Supersedes` row: the section a binding overturns and the successor section
/// that overturns it.
///
/// Keyed by the source because the read predicate asks a section whether it is suppressed, never a
/// target for its sources. A same-document binding names its own document as the target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Supersedes {
    pub source_collection: String,
    pub source_entry_id: String,
    pub source_section_id: String,
    pub binding_id: String,
    pub target_collection: String,
    pub target_entry_id: String,
    pub target_section_id: String,
}

/// One container cache identity: the path, the visible child set and their versions, the
/// path-derived metadata, the authorization fingerprint and the compiler version.
///
/// The composition belongs to the protocol adapter (`entry/container.rs`); this layer stores and
/// reads it. The fingerprint is a column of `container_cache_keys` and of no wire shape.
#[derive(Clone, Debug, PartialEq)]
pub struct CacheIdentity {
    pub identity: String,
    pub path: String,
    pub visible_children: Value,
    pub metadata: Value,
    pub authorization_fingerprint: String,
    pub compiler_version: String,
}

/// Unwrap a [`SpokeResult`], returning its refusal from the enclosing function.
macro_rules! ok {
    ($result:expr) => {
        match $result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    };
}

/// One stored cited shape: the fingerprint or digest a classification used, at one version and
/// for one section (`section_id` empty for a whole-document anchor's digest).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CitedShape {
    pub cited_version: u64,
    pub section_id: String,
    pub fingerprint: Option<String>,
    pub digest: Option<String>,
}

/// Upserts the shape every anchor was classified against (`derived-views-and-review.md` §5.2).
///
/// The shape table is the recompute's independent input: replacing a document's findings deletes
/// the rows a no-drift pass produced, and a shape that lived only on such a row would die with
/// it, leaving the anchor it had just classified unclassifiable. Writing here — keyed by the
/// document, the cited section and the cited version, upserting on conflict — keeps the input a
/// function of what was classified, never of what survived. Only the derived-set drop removes
/// shapes.
pub async fn write_cited_shapes(
    pool: &SqlitePool,
    document_collection: &str,
    document_entry_id: &str,
    shapes: &[CitedShape],
) -> SpokeResult<()> {
    let mut tx = ok!(begin(pool, "the cited shape write transaction").await);
    for shape in shapes {
        let written = sqlx::query(
            "INSERT INTO anchor_cited_shapes \
             (collection, entry_id, section_id, cited_version, fingerprint, digest) \
             VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT (collection, entry_id, section_id, cited_version) \
             DO UPDATE SET fingerprint = excluded.fingerprint, digest = excluded.digest",
        )
        .bind(document_collection)
        .bind(document_entry_id)
        .bind(&shape.section_id)
        .bind(ok!(stored_integer(shape.cited_version, "cited_version")))
        .bind(&shape.fingerprint)
        .bind(&shape.digest)
        .execute(&mut *tx)
        .await;
        if let Err(error) = written {
            return storage("a cited shape could not be written", &error);
        }
    }
    ok!(commit(tx, "the cited shape write transaction").await);
    SpokeResult::Ok(())
}

/// Every stored cited shape of one document, ascending by version then section.
pub async fn read_cited_shapes(
    pool: &SqlitePool,
    document_collection: &str,
    document_entry_id: &str,
) -> SpokeResult<Vec<CitedShape>> {
    let rows = sqlx::query(
        "SELECT cited_version, section_id, fingerprint, digest \
         FROM anchor_cited_shapes \
         WHERE collection = ? AND entry_id = ? \
         ORDER BY cited_version, section_id",
    )
    .bind(document_collection)
    .bind(document_entry_id)
    .fetch_all(pool)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => return storage("the cited shapes could not be read", &error),
    };
    let mut shapes = Vec::with_capacity(rows.len());
    for row in &rows {
        let version: i64 = row.get("cited_version");
        shapes.push(CitedShape {
            cited_version: ok!(non_negative(version, "cited_version")),
            section_id: row.get("section_id"),
            fingerprint: row.get("fingerprint"),
            digest: row.get("digest"),
        });
    }
    SpokeResult::Ok(shapes)
}

/// Replaces every evidence row of one document in one transaction.
///
/// Delete-then-insert is the recompute: a finding this pass no longer produces leaves no row, and a
/// row it produces again keeps its key, so a joined decision stays joined. A row naming another
/// document is refused rather than written, because it would survive the next replace.
pub async fn replace_evidence(
    pool: &SqlitePool,
    document_collection: &str,
    document_entry_id: &str,
    rows: &[Evidence],
) -> SpokeResult<()> {
    for row in rows {
        if row.key.document_collection != document_collection
            || row.key.document_entry_id != document_entry_id
        {
            return spoke_reject(
                SpokeRejectCode::InvalidInput,
                "evidence for another document would survive its own replace",
                None,
            );
        }
    }
    let mut tx = ok!(begin(pool, "the evidence replace transaction").await);
    let cleared = sqlx::query(
        "DELETE FROM finding_evidence WHERE document_collection = ? AND document_entry_id = ?",
    )
    .bind(document_collection)
    .bind(document_entry_id)
    .execute(&mut *tx)
    .await;
    if let Err(error) = cleared {
        return storage("the document's evidence could not be cleared", &error);
    }
    for row in rows {
        let identity = row.key.owner_identity.to_string();
        let inserted = sqlx::query(
            "INSERT INTO finding_evidence (\
                 collection, owner_kind, owner_identity, document_collection, document_entry_id, \
                 section_id, finding_kind, document_version, evidence, compiler_version, \
                 cited_version, cited_fingerprint, cited_digest\
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&row.key.collection)
        .bind(&row.key.owner_kind)
        .bind(&identity)
        .bind(&row.key.document_collection)
        .bind(&row.key.document_entry_id)
        .bind(&row.key.section_id)
        .bind(&row.key.finding_kind)
        .bind(row.key.document_version)
        .bind(row.evidence.to_string())
        .bind(&row.compiler_version)
        .bind(row.cited.version.map(|version| version as i64))
        .bind(&row.cited.fingerprint)
        .bind(&row.cited.digest)
        .execute(&mut *tx)
        .await;
        if let Err(error) = inserted {
            return storage("the finding evidence could not be written", &error);
        }
    }
    ok!(commit(tx, "the evidence replace transaction").await);
    SpokeResult::Ok(())
}

/// Every evidence row of one document, each with the decision joined on its key.
///
/// The join is on all seven members, so a decision left on a key the recompute no longer produces
/// appears in no item here — it is retained and reads as orphaned through [`read_decisions`].
pub async fn read_review_items(
    pool: &SqlitePool,
    document_collection: &str,
    document_entry_id: &str,
) -> SpokeResult<Vec<ReviewItem>> {
    let rows = sqlx::query(
        "SELECT e.collection, e.owner_kind, e.owner_identity, e.document_collection, \
                e.document_entry_id, e.section_id, e.finding_kind, e.document_version, \
                e.evidence, e.compiler_version, e.cited_version, e.cited_fingerprint, \
                e.cited_digest, \
                d.status, d.reviewer, d.decided_at, d.note \
         FROM finding_evidence e \
         LEFT JOIN finding_review_decisions d \
           ON d.collection = e.collection AND d.owner_kind = e.owner_kind \
          AND d.owner_identity = e.owner_identity \
          AND d.document_collection = e.document_collection \
          AND d.document_entry_id = e.document_entry_id \
          AND d.section_id = e.section_id AND d.finding_kind = e.finding_kind \
          AND d.document_version = e.document_version \
         WHERE e.document_collection = ? AND e.document_entry_id = ? \
         ORDER BY e.section_id, e.finding_kind, e.owner_kind, e.owner_identity, \
                  e.document_version",
    )
    .bind(document_collection)
    .bind(document_entry_id)
    .fetch_all(pool)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => return storage("the review items could not be read", &error),
    };
    let mut items = Vec::with_capacity(rows.len());
    for row in &rows {
        let key = ok!(key_from_row(row));
        let evidence = match serde_json::from_str::<Value>(&ok!(column(row, "evidence"))) {
            Ok(value) => value,
            Err(error) => {
                return corrupt("evidence", &format!("it is not JSON: {error}"));
            }
        };
        let decision = match row.get::<Option<String>, _>("status") {
            Some(status) => {
                let status = match DecisionStatus::parse(&status) {
                    Some(status) => status,
                    None => return corrupt("status", &status),
                };
                Some(Decision {
                    key: key.clone(),
                    status,
                    reviewer: ok!(column(row, "reviewer")),
                    decided_at: ok!(column(row, "decided_at")),
                    note: row.get("note"),
                })
            }
            None => None,
        };
        items.push(ReviewItem {
            evidence: Evidence {
                key,
                evidence,
                compiler_version: ok!(column(row, "compiler_version")),
                cited: Cited {
                    version: row
                        .get::<Option<i64>, _>("cited_version")
                        .map(|version| version as u64),
                    fingerprint: row.get("cited_fingerprint"),
                    digest: row.get("cited_digest"),
                },
            },
            decision,
        });
    }
    SpokeResult::Ok(items)
}

/// Writes one review decision, replacing an earlier decision on the same key.
pub async fn write_decision(pool: &SqlitePool, decision: &Decision) -> SpokeResult<()> {
    let mut tx = ok!(begin(pool, "the review decision transaction").await);
    let written = upsert_decision(&mut tx, decision).await;
    if let Err(error) = written {
        return storage("the review decision could not be written", &error);
    }
    commit(tx, "the review decision transaction").await
}

/// One decision's upsert on the caller's connection: the one statement both the plain decision
/// write and a re-anchor's finishing transaction run.
async fn upsert_decision(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    decision: &Decision,
) -> Result<(), sqlx::Error> {
    let identity = decision.key.owner_identity.to_string();
    sqlx::query(
        "INSERT INTO finding_review_decisions (\
             collection, owner_kind, owner_identity, document_collection, document_entry_id, \
             section_id, finding_kind, document_version, status, reviewer, decided_at, note\
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (collection, owner_kind, owner_identity, document_collection, \
                      document_entry_id, section_id, finding_kind, document_version) \
         DO UPDATE SET status = excluded.status, reviewer = excluded.reviewer, \
                       decided_at = excluded.decided_at, note = excluded.note",
    )
    .bind(&decision.key.collection)
    .bind(&decision.key.owner_kind)
    .bind(&identity)
    .bind(&decision.key.document_collection)
    .bind(&decision.key.document_entry_id)
    .bind(&decision.key.section_id)
    .bind(&decision.key.finding_kind)
    .bind(decision.key.document_version)
    .bind(decision.status.as_str())
    .bind(&decision.reviewer)
    .bind(&decision.decided_at)
    .bind(&decision.note)
    .execute(&mut **tx)
    .await
    .map(|_| ())
}

/// Every decision recorded for one document, orphans included.
pub async fn read_decisions(
    pool: &SqlitePool,
    document_collection: &str,
    document_entry_id: &str,
) -> SpokeResult<Vec<Decision>> {
    let rows = sqlx::query(
        "SELECT collection, owner_kind, owner_identity, document_collection, document_entry_id, \
                section_id, finding_kind, document_version, status, reviewer, decided_at, note \
         FROM finding_review_decisions \
         WHERE document_collection = ? AND document_entry_id = ? \
         ORDER BY section_id, finding_kind, owner_kind, owner_identity, document_version",
    )
    .bind(document_collection)
    .bind(document_entry_id)
    .fetch_all(pool)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => return storage("the review decisions could not be read", &error),
    };
    let mut decisions = Vec::with_capacity(rows.len());
    for row in &rows {
        let status = ok!(column(row, "status"));
        let status = match DecisionStatus::parse(&status) {
            Some(status) => status,
            None => return corrupt("status", &status),
        };
        decisions.push(Decision {
            key: ok!(key_from_row(row)),
            status,
            reviewer: ok!(column(row, "reviewer")),
            decided_at: ok!(column(row, "decided_at")),
            note: row.get("note"),
        });
    }
    SpokeResult::Ok(decisions)
}

/// One re-anchor's persisted write record (`0018_reanchor_fencing.sql`).
///
/// The record is what makes a replay honest: it is created only while the finding is still evidence
/// of its document, so a forged key can never obtain one. `generation` is the operation's own write
/// marker — the boundary write stamps it into the owner's anchor, so an anchor that names the target
/// without it proves nothing — and `claim_token` is the fencing token of the claim currently allowed
/// to release, clear or finish the operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReanchorOperation {
    pub key: FindingKey,
    pub reviewer: String,
    /// The owner row the operation writes, named separately from the key.
    pub owner_collection: String,
    pub owner_entry_id: String,
    pub target_version: u64,
    /// The anchor's section; the empty string anchors the whole document.
    pub target_section: String,
    /// The marker this operation's boundary write stamps on the anchor.
    pub generation: String,
    /// Where the operation is: opened, its write claimed, or written.
    pub state: ReanchorState,
    /// The instant the current write attempt was claimed; `None` while only opened.
    pub attempted_at: Option<String>,
    /// The live claim's fencing token; `None` while only opened or written.
    pub claim_token: Option<String>,
    /// The revision the boundary write settled at; `None` until the operation is written.
    pub revision: Option<u64>,
    pub started_at: String,
    pub finished_at: Option<String>,
}

/// One re-anchor operation's state.
///
/// `Pending` is "opened, no boundary write attempted"; `Writing` is "one caller holds the claim and
/// its put may or may not have landed"; `Written` is "the put landed and its decision is recorded".
/// The middle state is what a retry reads to prove an earlier put of the same operation, and what a
/// concurrent caller reads to stand back instead of racing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReanchorState {
    Pending,
    Writing,
    Written,
}

impl ReanchorState {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "pending" => Some(Self::Pending),
            "writing" => Some(Self::Writing),
            "written" => Some(Self::Written),
            _ => None,
        }
    }
}

/// Opens one re-anchor operation, answering whether this call inserted it.
///
/// A row already present under the key is left untouched: the caller re-reads it and decides whether
/// the call continues it or refuses. `false` is therefore "someone else (or an earlier attempt) owns
/// this key", never "nothing happened".
pub async fn begin_reanchor(pool: &SqlitePool, operation: &ReanchorOperation) -> SpokeResult<bool> {
    let identity = operation.key.owner_identity.to_string();
    let inserted = sqlx::query(
        "INSERT INTO finding_reanchor_operations (\
             collection, owner_kind, owner_identity, document_collection, document_entry_id, \
             section_id, finding_kind, document_version, reviewer, owner_collection, \
             owner_entry_id, target_version, target_section, generation, state, attempted_at, \
             claim_token, revision, started_at, finished_at\
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending', NULL, NULL, NULL, ?, \
                   NULL) \
         ON CONFLICT (collection, owner_kind, owner_identity, document_collection, \
                      document_entry_id, section_id, finding_kind, document_version) \
         DO NOTHING",
    )
    .bind(&operation.key.collection)
    .bind(&operation.key.owner_kind)
    .bind(&identity)
    .bind(&operation.key.document_collection)
    .bind(&operation.key.document_entry_id)
    .bind(&operation.key.section_id)
    .bind(&operation.key.finding_kind)
    .bind(operation.key.document_version)
    .bind(&operation.reviewer)
    .bind(&operation.owner_collection)
    .bind(&operation.owner_entry_id)
    .bind(ok!(stored_integer(
        operation.target_version,
        "target_version"
    )))
    .bind(&operation.target_section)
    .bind(&operation.generation)
    .bind(&operation.started_at)
    .execute(pool)
    .await;
    match inserted {
        Ok(done) => SpokeResult::Ok(done.rows_affected() == 1),
        Err(error) => storage("the re-anchor operation could not be opened", &error),
    }
}

/// The re-anchor operation recorded for one finding key, if one is.
pub async fn read_reanchor(
    pool: &SqlitePool,
    key: &FindingKey,
) -> SpokeResult<Option<ReanchorOperation>> {
    let identity = key.owner_identity.to_string();
    let row = sqlx::query(
        "SELECT collection, owner_kind, owner_identity, document_collection, document_entry_id, \
                section_id, finding_kind, document_version, reviewer, owner_collection, \
                owner_entry_id, target_version, target_section, generation, state, attempted_at, \
                claim_token, revision, started_at, finished_at \
         FROM finding_reanchor_operations \
         WHERE collection = ? AND owner_kind = ? AND owner_identity = ? \
           AND document_collection = ? AND document_entry_id = ? AND section_id = ? \
           AND finding_kind = ? AND document_version = ?",
    )
    .bind(&key.collection)
    .bind(&key.owner_kind)
    .bind(&identity)
    .bind(&key.document_collection)
    .bind(&key.document_entry_id)
    .bind(&key.section_id)
    .bind(&key.finding_kind)
    .bind(key.document_version)
    .fetch_optional(pool)
    .await;
    let row = match row {
        Ok(row) => row,
        Err(error) => return storage("the re-anchor operation could not be read", &error),
    };
    let Some(row) = row else {
        return SpokeResult::Ok(None);
    };
    let operation = ReanchorOperation {
        key: ok!(key_from_row(&row)),
        reviewer: ok!(column(&row, "reviewer")),
        owner_collection: ok!(column(&row, "owner_collection")),
        owner_entry_id: ok!(column(&row, "owner_entry_id")),
        target_version: ok!(non_negative(
            row.get::<i64, _>("target_version"),
            "target_version"
        )),
        target_section: ok!(column(&row, "target_section")),
        generation: ok!(column(&row, "generation")),
        state: match ReanchorState::parse(&ok!(column(&row, "state"))) {
            Some(state) => state,
            None => return corrupt("state", "it is not a re-anchor state this layer writes"),
        },
        attempted_at: row.get("attempted_at"),
        claim_token: row.get("claim_token"),
        revision: row
            .get::<Option<i64>, _>("revision")
            .map(|revision| revision as u64),
        started_at: ok!(column(&row, "started_at")),
        finished_at: row.get("finished_at"),
    };
    SpokeResult::Ok(Some(operation))
}

/// Marks one claimed re-anchor written and records its decision, in one transaction.
///
/// The two halves are the operation's receipt and the review state it produced; a crash between them
/// would leave a written anchor with no decision, so they commit together. The update is fenced on
/// `claim_token`: `false` means this claim no longer owns the operation — it was taken over, or already
/// finished — and nothing was written.
pub async fn finish_reanchor(
    pool: &SqlitePool,
    key: &FindingKey,
    claim_token: &str,
    revision: u64,
    decision: &Decision,
) -> SpokeResult<bool> {
    let mut tx = ok!(begin(pool, "the re-anchor finish transaction").await);
    let identity = key.owner_identity.to_string();
    let stored_revision = ok!(stored_integer(revision, "revision"));
    let finished = sqlx::query(
        "UPDATE finding_reanchor_operations \
         SET state = 'written', revision = ?, finished_at = ?, attempted_at = NULL, \
             claim_token = NULL \
         WHERE collection = ? AND owner_kind = ? AND owner_identity = ? \
           AND document_collection = ? AND document_entry_id = ? AND section_id = ? \
           AND finding_kind = ? AND document_version = ? AND state = 'writing' \
           AND claim_token = ?",
    )
    .bind(stored_revision)
    .bind(&decision.decided_at)
    .bind(&key.collection)
    .bind(&key.owner_kind)
    .bind(&identity)
    .bind(&key.document_collection)
    .bind(&key.document_entry_id)
    .bind(&key.section_id)
    .bind(&key.finding_kind)
    .bind(key.document_version)
    .bind(claim_token)
    .execute(&mut *tx)
    .await;
    match finished {
        Ok(done) if done.rows_affected() == 1 => {}
        Ok(_) => return SpokeResult::Ok(false),
        Err(error) => return storage("the re-anchor operation could not be finished", &error),
    }
    if let Err(error) = upsert_decision(&mut tx, decision).await {
        return storage("the review decision could not be written", &error);
    }
    match commit(tx, "the re-anchor finish transaction").await {
        SpokeResult::Ok(()) => SpokeResult::Ok(true),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// Removes one un-written re-anchor operation whose write was compensated: fenced on the claim token,
/// so only the holder that compensated it can clear it. A written operation is never removed.
pub async fn clear_reanchor(
    pool: &SqlitePool,
    key: &FindingKey,
    claim_token: &str,
) -> SpokeResult<()> {
    let identity = key.owner_identity.to_string();
    let removed = sqlx::query(
        "DELETE FROM finding_reanchor_operations \
         WHERE collection = ? AND owner_kind = ? AND owner_identity = ? \
           AND document_collection = ? AND document_entry_id = ? AND section_id = ? \
           AND finding_kind = ? AND document_version = ? AND state = 'writing' \
           AND claim_token = ?",
    )
    .bind(&key.collection)
    .bind(&key.owner_kind)
    .bind(&identity)
    .bind(&key.document_collection)
    .bind(&key.document_entry_id)
    .bind(&key.section_id)
    .bind(&key.finding_kind)
    .bind(key.document_version)
    .bind(claim_token)
    .execute(pool)
    .await;
    match removed {
        Ok(_) => SpokeResult::Ok(()),
        Err(error) => storage("the re-anchor operation could not be cleared", &error),
    }
}

/// Claims one operation's write for `reviewer`, answering the fencing token this claim owns.
///
/// A fresh `pending` row is claimed outright; a `writing` row only when its claim is older than
/// `cutoff` (a caller that stopped without finishing). `None` means another caller holds a live claim
/// and this one must stand back — the anchor alone never lets a second caller finish a live operation.
pub async fn claim_reanchor(
    pool: &SqlitePool,
    key: &FindingKey,
    reviewer: &str,
    cutoff: &str,
) -> SpokeResult<Option<String>> {
    let identity = key.owner_identity.to_string();
    let claimed_at = now_stamp();
    let token = mint("clm");
    let fresh = sqlx::query(
        "UPDATE finding_reanchor_operations \
         SET state = 'writing', attempted_at = ?, claim_token = ? \
         WHERE collection = ? AND owner_kind = ? AND owner_identity = ? \
           AND document_collection = ? AND document_entry_id = ? AND section_id = ? \
           AND finding_kind = ? AND document_version = ? AND reviewer = ? AND state = 'pending'",
    )
    .bind(&claimed_at)
    .bind(&token)
    .bind(&key.collection)
    .bind(&key.owner_kind)
    .bind(&identity)
    .bind(&key.document_collection)
    .bind(&key.document_entry_id)
    .bind(&key.section_id)
    .bind(&key.finding_kind)
    .bind(key.document_version)
    .bind(reviewer)
    .execute(pool)
    .await;
    match fresh {
        Ok(done) if done.rows_affected() == 1 => return SpokeResult::Ok(Some(token)),
        Ok(_) => {}
        Err(error) => return storage("the re-anchor operation could not be claimed", &error),
    }
    let stale = sqlx::query(
        "UPDATE finding_reanchor_operations \
         SET state = 'writing', attempted_at = ?, claim_token = ? \
         WHERE collection = ? AND owner_kind = ? AND owner_identity = ? \
           AND document_collection = ? AND document_entry_id = ? AND section_id = ? \
           AND finding_kind = ? AND document_version = ? AND reviewer = ? AND state = 'writing' \
           AND attempted_at <= ?",
    )
    .bind(&claimed_at)
    .bind(&token)
    .bind(&key.collection)
    .bind(&key.owner_kind)
    .bind(&identity)
    .bind(&key.document_collection)
    .bind(&key.document_entry_id)
    .bind(&key.section_id)
    .bind(&key.finding_kind)
    .bind(key.document_version)
    .bind(reviewer)
    .bind(cutoff)
    .execute(pool)
    .await;
    match stale {
        Ok(done) if done.rows_affected() == 1 => SpokeResult::Ok(Some(token)),
        Ok(_) => SpokeResult::Ok(None),
        Err(error) => storage("the re-anchor operation could not be claimed", &error),
    }
}

/// Releases one claimed write that refused before landing: the operation stays open for a retry and is
/// never deleted. Fenced on the claim token, so a former holder cannot release its successor's claim.
pub async fn release_reanchor(
    pool: &SqlitePool,
    key: &FindingKey,
    claim_token: &str,
) -> SpokeResult<()> {
    let identity = key.owner_identity.to_string();
    let released = sqlx::query(
        "UPDATE finding_reanchor_operations \
         SET state = 'pending', attempted_at = NULL, claim_token = NULL \
         WHERE collection = ? AND owner_kind = ? AND owner_identity = ? \
           AND document_collection = ? AND document_entry_id = ? AND section_id = ? \
           AND finding_kind = ? AND document_version = ? AND state = 'writing' \
           AND claim_token = ?",
    )
    .bind(&key.collection)
    .bind(&key.owner_kind)
    .bind(&identity)
    .bind(&key.document_collection)
    .bind(&key.document_entry_id)
    .bind(&key.section_id)
    .bind(&key.finding_kind)
    .bind(key.document_version)
    .bind(claim_token)
    .execute(pool)
    .await;
    match released {
        Ok(_) => SpokeResult::Ok(()),
        Err(error) => storage("the re-anchor operation could not be released", &error),
    }
}

/// The instant one stamp is written at: RFC 3339 with nanoseconds, so two stamps compare as text in
/// the order they were taken.
fn now_stamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
}

/// The whole inbound index in one transaction: the index is a function of the retained records, so
/// a pass replaces it rather than merging into it.
pub async fn replace_inbound(pool: &SqlitePool, rows: &[Inbound]) -> SpokeResult<()> {
    let mut tx = ok!(begin(pool, "the inbound index replace transaction").await);
    let cleared = sqlx::query("DELETE FROM lineage_inbound")
        .execute(&mut *tx)
        .await;
    if let Err(error) = cleared {
        return storage("the inbound index could not be cleared", &error);
    }
    for row in rows {
        let inserted = sqlx::query(
            "INSERT INTO lineage_inbound (\
                 target_collection, target_entry_id, target_section_id, binding_id, \
                 source_collection, source_entry_id\
             ) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&row.target_collection)
        .bind(&row.target_entry_id)
        .bind(&row.target_section_id)
        .bind(&row.binding_id)
        .bind(&row.source_collection)
        .bind(&row.source_entry_id)
        .execute(&mut *tx)
        .await;
        if let Err(error) = inserted {
            return storage("the inbound binding could not be written", &error);
        }
    }
    ok!(commit(tx, "the inbound index replace transaction").await);
    SpokeResult::Ok(())
}

/// The whole `Supersedes` index in one transaction: like the inbound index it is a function of the
/// retained records, so a pass replaces it rather than merging into it.
pub async fn replace_supersedes(pool: &SqlitePool, rows: &[Supersedes]) -> SpokeResult<()> {
    let mut tx = ok!(begin(pool, "the supersedes index replace transaction").await);
    let cleared = sqlx::query("DELETE FROM supersedes_index")
        .execute(&mut *tx)
        .await;
    if let Err(error) = cleared {
        return storage("the supersedes index could not be cleared", &error);
    }
    for row in rows {
        let inserted = sqlx::query(
            "INSERT INTO supersedes_index (\
                 source_collection, source_entry_id, source_section_id, binding_id, \
                 target_collection, target_entry_id, target_section_id\
             ) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&row.source_collection)
        .bind(&row.source_entry_id)
        .bind(&row.source_section_id)
        .bind(&row.binding_id)
        .bind(&row.target_collection)
        .bind(&row.target_entry_id)
        .bind(&row.target_section_id)
        .execute(&mut *tx)
        .await;
        if let Err(error) = inserted {
            return storage("the supersedes binding could not be written", &error);
        }
    }
    ok!(commit(tx, "the supersedes index replace transaction").await);
    SpokeResult::Ok(())
}

/// Every inbound binding naming one target document.
pub async fn read_inbound(
    pool: &SqlitePool,
    target_collection: &str,
    target_entry_id: &str,
) -> SpokeResult<Vec<Inbound>> {
    read_inbound_rows(pool, INBOUND_ROWS, target_collection, target_entry_id).await
}

/// Every inbound binding whose source document is this one: the targets a finding read ensures.
pub async fn read_inbound_by_source(
    pool: &SqlitePool,
    source_collection: &str,
    source_entry_id: &str,
) -> SpokeResult<Vec<Inbound>> {
    read_inbound_rows(
        pool,
        INBOUND_ROWS_BY_SOURCE,
        source_collection,
        source_entry_id,
    )
    .await
}

/// One target document's inbound bindings.
const INBOUND_ROWS: &str = "SELECT target_collection, target_entry_id, target_section_id, \
                                   binding_id, source_collection, source_entry_id \
                            FROM lineage_inbound \
                            WHERE target_collection = ? AND target_entry_id = ? \
                            ORDER BY target_section_id, binding_id";

/// One source document's inbound bindings, so a finding read can ensure every bound target.
const INBOUND_ROWS_BY_SOURCE: &str = "SELECT target_collection, target_entry_id, \
                                             target_section_id, binding_id, source_collection, \
                                             source_entry_id \
                                      FROM lineage_inbound \
                                      WHERE source_collection = ? AND source_entry_id = ? \
                                      ORDER BY target_collection, target_entry_id, \
                                               target_section_id, binding_id";

/// Runs one of the two inbound reads and decodes its rows.
async fn read_inbound_rows(
    pool: &SqlitePool,
    sql: &'static str,
    first: &str,
    second: &str,
) -> SpokeResult<Vec<Inbound>> {
    let rows = sqlx::query(sql)
        .bind(first)
        .bind(second)
        .fetch_all(pool)
        .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => return storage("the inbound bindings could not be read", &error),
    };
    SpokeResult::Ok(
        rows.iter()
            .map(|row| Inbound {
                target_collection: row.get(0),
                target_entry_id: row.get(1),
                target_section_id: row.get(2),
                binding_id: row.get(3),
                source_collection: row.get(4),
                source_entry_id: row.get(5),
            })
            .collect(),
    )
}

/// Writes one container cache identity, replacing an earlier row with the same identity.
pub async fn write_cache_identity(pool: &SqlitePool, identity: &CacheIdentity) -> SpokeResult<()> {
    let written = sqlx::query(
        "INSERT INTO container_cache_keys (\
             identity, path, visible_children, metadata, authorization_fingerprint, \
             compiler_version\
         ) VALUES (?, ?, ?, ?, ?, ?) \
         ON CONFLICT (identity) DO UPDATE SET path = excluded.path, \
             visible_children = excluded.visible_children, metadata = excluded.metadata, \
             authorization_fingerprint = excluded.authorization_fingerprint, \
             compiler_version = excluded.compiler_version",
    )
    .bind(&identity.identity)
    .bind(&identity.path)
    .bind(identity.visible_children.to_string())
    .bind(identity.metadata.to_string())
    .bind(&identity.authorization_fingerprint)
    .bind(&identity.compiler_version)
    .execute(pool)
    .await;
    match written {
        Ok(_) => SpokeResult::Ok(()),
        Err(error) => storage("the container cache identity could not be written", &error),
    }
}

/// The container cache identity stored under `identity`, if one is.
///
/// A caller whose binding composes a different identity reads `None` and computes its own view: a
/// cache populated at high privilege cannot serve a read at lower privilege, because the identities
/// differ.
pub async fn read_cache_identity(
    pool: &SqlitePool,
    identity: &str,
) -> SpokeResult<Option<CacheIdentity>> {
    let row = sqlx::query(
        "SELECT identity, path, visible_children, metadata, authorization_fingerprint, \
                compiler_version \
         FROM container_cache_keys WHERE identity = ?",
    )
    .bind(identity)
    .fetch_optional(pool)
    .await;
    let row = match row {
        Ok(row) => row,
        Err(error) => return storage("the container cache identity could not be read", &error),
    };
    let Some(row) = row else {
        return SpokeResult::Ok(None);
    };
    let parsed = |name: &str| -> SpokeResult<Value> {
        let text = ok!(column(&row, name));
        match serde_json::from_str::<Value>(&text) {
            Ok(value) => SpokeResult::Ok(value),
            Err(error) => corrupt(name, &format!("it is not JSON: {error}")),
        }
    };
    SpokeResult::Ok(Some(CacheIdentity {
        identity: ok!(column(&row, "identity")),
        path: ok!(column(&row, "path")),
        visible_children: ok!(parsed("visible_children")),
        metadata: ok!(parsed("metadata")),
        authorization_fingerprint: ok!(column(&row, "authorization_fingerprint")),
        compiler_version: ok!(column(&row, "compiler_version")),
    }))
}

/// The seven key members every row of both tables carries, decoded.
fn key_from_row(row: &sqlx::sqlite::SqliteRow) -> SpokeResult<FindingKey> {
    let identity = ok!(column(row, "owner_identity"));
    let owner_identity = match serde_json::from_str::<Value>(&identity) {
        Ok(value) => value,
        Err(error) => return corrupt("owner_identity", &format!("it is not JSON: {error}")),
    };
    SpokeResult::Ok(FindingKey {
        collection: ok!(column(row, "collection")),
        owner_kind: ok!(column(row, "owner_kind")),
        owner_identity,
        document_collection: ok!(column(row, "document_collection")),
        document_entry_id: ok!(column(row, "document_entry_id")),
        section_id: ok!(column(row, "section_id")),
        finding_kind: ok!(column(row, "finding_kind")),
        document_version: row.get("document_version"),
    })
}

/// One `TEXT` column of a row, refused rather than guessed.
fn column(row: &sqlx::sqlite::SqliteRow, name: &str) -> SpokeResult<String> {
    match row.try_get::<Option<String>, _>(name) {
        Ok(Some(value)) => SpokeResult::Ok(value),
        Ok(None) => corrupt(name, "it is NULL"),
        Err(error) => storage(&format!("the {name} column could not be read"), &error),
    }
}

/// A `u64` the schema stores as a non-negative `INTEGER`: the cast only fails on a row no
/// statement here wrote.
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
        Err(_) => corrupt(column, &value.to_string()),
    }
}

async fn begin(
    pool: &SqlitePool,
    context: &str,
) -> SpokeResult<sqlx::Transaction<'static, Sqlite>> {
    match pool.begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => SpokeResult::Ok(tx),
        Err(error) => storage(context, &error),
    }
}

async fn commit(tx: sqlx::Transaction<'_, Sqlite>, context: &str) -> SpokeResult<()> {
    match tx.commit().await {
        Ok(()) => SpokeResult::Ok(()),
        Err(error) => storage(context, &error),
    }
}

fn storage<T>(context: &str, error: &sqlx::Error) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!("{context}: {error}"),
        None,
    )
}

/// A row the schema's `CHECK`s admit but this layer's decode does not.
fn corrupt<T>(column: &str, detail: &str) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!("stored {column} is not a value this layer writes: {detail}"),
        None,
    )
}
