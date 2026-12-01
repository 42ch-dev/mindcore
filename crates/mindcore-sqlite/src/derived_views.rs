//! The derived views' statement layer: finding evidence, the review decisions it joins, the inbound
//! lineage index and the container cache identity.
//!
//! Three of the four tables are derived and dropped by name on a rebuild (`finding_evidence`,
//! `lineage_inbound`, `container_cache_keys`); `finding_review_decisions` is authoritative and no
//! rebuild touches it. Evidence and a decision meet on one seven-member key, [`FindingKey`], so a
//! recompute replaces the evidence row and leaves the decision joined to it (`D14`).
//!
//! Every statement takes the tenant's pool: the tables carry no tenant column, because the database
//! file is the tenant.

use serde_json::{json, Value};
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};
use sqlx::sqlite::Sqlite;
use sqlx::{AssertSqlSafe, Row, SqlitePool};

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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecisionStatus {
    Dismissed,
    Accepted,
    Acknowledged,
}

impl DecisionStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Dismissed => "dismissed",
            Self::Accepted => "accepted",
            Self::Acknowledged => "acknowledged",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "dismissed" => Some(Self::Dismissed),
            "accepted" => Some(Self::Accepted),
            "acknowledged" => Some(Self::Acknowledged),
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

/// The derived tables this plan owns, dropped by name on a rebuild (`projection-engine.md` §5.3).
///
/// `finding_review_decisions` is authoritative and deliberately absent: a human decision is not a
/// function of any bytes, so no rebuild drops it, reopens it or loses it. Adding a derived table
/// means adding its name here in the same change.
pub const DERIVED_VIEW_TABLES: [&str; 3] = [
    "finding_evidence",
    "lineage_inbound",
    "container_cache_keys",
];

/// Drops every row of [`DERIVED_VIEW_TABLES`] this database holds.
///
/// The names are intersected with `sqlite_master`, so the list may name a table an older authority
/// does not hold yet and the drop stays safe (D17). The intersection is the whole guard: a name in
/// the constant is dropped whether or not this layer wrote it, which is why the constant's contents
/// are the contract.
///
/// The tables are emptied, not removed: the migrator records `0006` as applied, so a dropped table
/// would never come back and the authority would lose its derived set for good. One transaction, so
/// an interrupted rebuild leaves every derived row as it was rather than half a set.
pub async fn drop_derived_views(pool: &SqlitePool) -> SpokeResult<usize> {
    let held = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' \
         AND name IN (SELECT value FROM json_each(?))",
    )
    .bind(json!(DERIVED_VIEW_TABLES).to_string())
    .fetch_all(pool)
    .await;
    let held: Vec<String> = match held {
        Ok(held) => held,
        Err(error) => return storage("the derived tables could not be enumerated", &error),
    };
    if held.is_empty() {
        return SpokeResult::Ok(0);
    }
    let mut tx = ok!(begin(pool, "the derived set drop transaction").await);
    for name in &held {
        let cleared = sqlx::query(AssertSqlSafe(format!("DELETE FROM \"{name}\"")))
            .execute(&mut *tx)
            .await;
        if let Err(error) = cleared {
            return storage(
                &format!("the derived table {name} could not be dropped"),
                &error,
            );
        }
    }
    ok!(commit(tx, "the derived set drop transaction").await);
    SpokeResult::Ok(held.len())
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
    let identity = decision.key.owner_identity.to_string();
    let written = sqlx::query(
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
    .execute(pool)
    .await;
    match written {
        Ok(_) => SpokeResult::Ok(()),
        Err(error) => storage("the review decision could not be written", &error),
    }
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
