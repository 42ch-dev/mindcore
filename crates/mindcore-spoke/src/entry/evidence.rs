//! Finding evidence for one document: the drift classification of every owner anchored to it
//! (`derived-views-and-review.md` §3).
//!
//! Evidence is a function of three inputs and of nothing else: the document's history at the active
//! compiler version, the retained lineage records the caller hands in, and the anchors the
//! authoritative rows currently carry. An anchor is never copied into the projection — every
//! computation reads it from the owner's own row, so adding, removing or re-anchoring one changes
//! the evidence set while the document history stays fixed (§3.2). An owner whose row is retired
//! yields no evidence at all.
//!
//! **Anchor shape.** The protocol's `SourceAnchor` is closed (`additionalProperties: false`), so a
//! document version or a section id can only ride its extension bag — the place
//! `2026-11-27-spoke-knowledge-protocol-gaps.md` names for exactly that data. An anchor is therefore
//! the object `{"collection", "entry_id", "version", "section"?}` under
//! `extensions.mindcore.document_anchor`, carried at `payload.source_anchor.extensions.mindcore.
//! document_anchor` on a `knowledge_entries` row and, since a cognition record has no
//! `source_anchor`, at `payload.extensions.mindcore.document_anchor` on its own row. An absent
//! `section` anchors the whole document.
//!
//! **Lineage is an input.** The retained records arrive as a parameter: a source commit's
//! `Lineage-Op` trailer does not exist in this store yet, and the inbound index that discovers the
//! records from a target (`derived-views-and-review.md` §5) is Task 6's. What this module owns is
//! the computation the refresh and the target projection both call.
//!
//! The answer is exactly what [`mindcore_sqlite::derived_views::replace_evidence`] takes; writing it
//! is the caller's transaction. No database transaction is open while the store is read, and no
//! clock is consulted: evidence is a function of bytes and rows, never of "now".

use std::collections::BTreeMap;

use mindcore_knowledge::compiler;
use mindcore_knowledge::store::GitDocumentStore;
use mindcore_spi::knowledge::LineageRecord;
use mindcore_spi::knowledge::{DocumentRef, DocumentStore, DocumentVersion, KnowledgeError};
use mindcore_sqlite::derived_views::{Evidence, FindingKey, Owner};
use serde_json::{json, Value};
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};
use sqlx::{Row, SqlitePool};

macro_rules! ok {
    ($result:expr) => {
        match $result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    };
}

/// `section_modified`: the anchored section's body differs from the version the owner cited.
pub const SECTION_MODIFIED: &str = "section_modified";

/// `document_modified`: a whole-document anchor's digest differs from the one the owner read.
///
/// The drift table classifies sections; a whole-document anchor has none, and a finding still has to
/// name what changed. This is that name, stored with the empty section id the key requires.
pub const DOCUMENT_MODIFIED: &str = "document_modified";

/// `section_deleted`: the anchored section is gone from the head.
pub const SECTION_DELETED: &str = "section_deleted";

/// `lineage_target_unpublished`: a declared successor the head cannot show.
pub const LINEAGE_TARGET_UNPUBLISHED: &str = "lineage_target_unpublished";

/// Every finding one document's anchors produce at the active compiler version.
///
/// Rows name `document` as the document the finding is about, at the head version it is classified
/// against: a new version is a new key and therefore a new review item, while the version an anchor
/// cites travels in the computed detail. `lineage` carries the retained records that name this
/// document; a successor resolves only from them, so an undeclared restructure stays a bare
/// deletion.
pub async fn evidence_for(
    pool: &SqlitePool,
    store: &GitDocumentStore,
    document: &DocumentRef,
    lineage: &[LineageRecord],
) -> SpokeResult<Vec<Evidence>> {
    let Some(head) = ok!(head_of(store, document).await) else {
        return SpokeResult::Ok(Vec::new());
    };
    if head.deleted {
        return SpokeResult::Ok(Vec::new());
    }
    let anchors = ok!(anchors(pool, document).await);
    let mut compiled = BTreeMap::new();
    let Some(at_head) = ok!(compiled_at(store, document, head.version, &mut compiled).await) else {
        return SpokeResult::Ok(Vec::new());
    };
    for anchor in &anchors {
        if !compiled.contains_key(&anchor.version) {
            ok!(compiled_at(store, document, anchor.version, &mut compiled).await);
        }
    }
    let mut rows = Vec::new();
    for anchor in &anchors {
        let Some(cited) = compiled.get(&anchor.version).and_then(Option::as_ref) else {
            continue;
        };
        for finding in classify(anchor, &at_head, cited, lineage, document) {
            let owner = anchor.owner();
            rows.push(Evidence {
                key: FindingKey::new(
                    &owner,
                    &document.collection,
                    &document.entry_id,
                    &finding.section_id,
                    finding.kind,
                    head.version as i64,
                ),
                evidence: finding.detail,
                compiler_version: compiler::VERSION.to_string(),
            });
        }
    }
    SpokeResult::Ok(rows)
}

/// One owner's anchor, as the owner's own row carries it.
struct Anchor {
    kind: AnchorKind,
    collection: String,
    entry_id: String,
    record_id: Option<String>,
    /// The anchored section id; `None` anchors the whole document.
    section: Option<String>,
    /// The document version the owner cited.
    version: u64,
}

enum AnchorKind {
    Fact,
    AdoptedCopy,
    CognitionRecord,
}

impl Anchor {
    fn owner(&self) -> Owner<'_> {
        match self.kind {
            AnchorKind::Fact => Owner::Fact {
                collection: &self.collection,
                entry_id: &self.entry_id,
            },
            AnchorKind::AdoptedCopy => Owner::AdoptedCopy {
                collection: &self.collection,
                entry_id: &self.entry_id,
            },
            AnchorKind::CognitionRecord => Owner::CognitionRecord {
                collection: &self.collection,
                entry_id: &self.entry_id,
                record_id: self.record_id.as_deref().unwrap_or_default(),
            },
        }
    }
}

/// One finding, before it becomes a key.
struct Finding {
    kind: &'static str,
    section_id: String,
    detail: Value,
}

impl Finding {
    fn new(kind: &'static str, section_id: &str, detail: Value) -> Self {
        Self {
            kind,
            section_id: section_id.to_string(),
            detail,
        }
    }
}

/// One version's compiled shape: the whole-document digest and each section's drift fingerprint.
#[derive(Clone)]
struct Compiled {
    digest: String,
    fingerprints: BTreeMap<String, String>,
}

async fn head_of(
    store: &GitDocumentStore,
    document: &DocumentRef,
) -> SpokeResult<Option<mindcore_spi::knowledge::DocumentHead>> {
    match store.head(document).await {
        Ok(head) => SpokeResult::Ok(head),
        Err(error) => store_refusal("the document head could not be read", &error),
    }
}

/// Compiles one version at the active compiler version, once per [`evidence_for`] call.
///
/// The map is local, not shared state, and a version the chain does not have caches as `None`: an
/// anchor citing a version that never existed classifies nothing rather than failing the whole
/// document's evidence.
async fn compiled_at(
    store: &GitDocumentStore,
    document: &DocumentRef,
    version: u64,
    cache: &mut BTreeMap<u64, Option<Compiled>>,
) -> SpokeResult<Option<Compiled>> {
    if let Some(shape) = cache.get(&version) {
        return SpokeResult::Ok(shape.clone());
    }
    let bytes = match store
        .blob(&DocumentVersion {
            document: document.clone(),
            version,
        })
        .await
    {
        Ok(bytes) => bytes,
        Err(KnowledgeError::NotFound(_)) => {
            cache.insert(version, None);
            return SpokeResult::Ok(None);
        }
        Err(error) => {
            return store_refusal(
                &format!("version {version} of the document could not be read"),
                &error,
            )
        }
    };
    let compilation = compiler::compile(&bytes);
    let shape = Compiled {
        digest: compilation.digest,
        fingerprints: compilation
            .sections
            .into_iter()
            .map(|section| (section.id, section.fingerprint))
            .collect(),
    };
    cache.insert(version, Some(shape.clone()));
    SpokeResult::Ok(Some(shape))
}

/// The classification of one anchor.
fn classify(
    anchor: &Anchor,
    at_head: &Compiled,
    cited: &Compiled,
    lineage: &[LineageRecord],
    document: &DocumentRef,
) -> Vec<Finding> {
    let Some(section) = anchor.section.as_deref() else {
        return if at_head.digest == cited.digest {
            Vec::new()
        } else {
            vec![Finding::new(
                DOCUMENT_MODIFIED,
                "",
                json!({"anchor_version": anchor.version}),
            )]
        };
    };
    // Only the version the owner actually read can show drift: a version that never carried the
    // section is not a target this computation classifies.
    let Some(seen) = cited.fingerprints.get(section) else {
        return Vec::new();
    };
    match at_head.fingerprints.get(section) {
        Some(current) if current == seen => Vec::new(),
        Some(_) => vec![Finding::new(
            SECTION_MODIFIED,
            section,
            json!({"anchor_version": anchor.version}),
        )],
        None => deleted(anchor, section, seen, at_head, lineage, document),
    }
}

/// A section the anchored version carried and the head does not: one deletion, plus one
/// `lineage_target_unpublished` per declared target the head cannot show.
///
/// A successor the head *does* show makes the deletion `auto_repairable` only when its fingerprint
/// equals the body the owner cited — the same rule the gate proves for a declared rename, so a
/// re-anchor can never silently point a Fact at text it never described.
fn deleted(
    anchor: &Anchor,
    section: &str,
    seen: &str,
    at_head: &Compiled,
    lineage: &[LineageRecord],
    document: &DocumentRef,
) -> Vec<Finding> {
    let mut successors = Vec::new();
    let mut unpublished = Vec::new();
    let mut repairable = false;
    for binding in lineage
        .iter()
        .flat_map(|record| record.bindings.iter())
        .filter(|binding| &binding.document == document && binding.from_section == section)
    {
        match at_head.fingerprints.get(&binding.to_section) {
            Some(fingerprint) => {
                repairable |= fingerprint == seen;
                successors.push(binding.to_section.clone());
            }
            None => unpublished.push(binding.to_section.clone()),
        }
    }
    let mut findings = vec![Finding::new(
        SECTION_DELETED,
        section,
        json!({
            "anchor_version": anchor.version,
            "successors": successors,
            "auto_repairable": repairable,
        }),
    )];
    for target in unpublished {
        findings.push(Finding::new(
            LINEAGE_TARGET_UNPUBLISHED,
            section,
            json!({"anchor_version": anchor.version, "target": target}),
        ));
    }
    findings
}

/// Every anchor naming `document`, read from the owner rows that carry it.
///
/// The liveness predicate is the tombstone rule of both tables at once: a `knowledge_entries` row is
/// retired by its `superseded_by` marker, and a cognition record retires with its carrier, which is
/// that same marker. A retired owner therefore yields no anchor even though its row and payload
/// stay.
async fn anchors(pool: &SqlitePool, document: &DocumentRef) -> SpokeResult<Vec<Anchor>> {
    let mut found = Vec::new();

    let entries = sqlx::query(
        "SELECT collection, entry_id, payload FROM knowledge_entries \
         WHERE superseded_by IS NULL \
           AND json_extract(payload, '$.source_anchor.extensions.mindcore.document_anchor.collection') = ?1 \
           AND json_extract(payload, '$.source_anchor.extensions.mindcore.document_anchor.entry_id') = ?2",
    )
    .bind(&document.collection)
    .bind(&document.entry_id)
    .fetch_all(pool)
    .await;
    let entries = match entries {
        Ok(rows) => rows,
        Err(error) => {
            return storage(
                "the entries anchored to the document could not be read",
                &error,
            )
        }
    };
    for row in &entries {
        let payload = ok!(payload(row));
        let Some((section, version)) = decode_anchor(
            &payload["source_anchor"]["extensions"]["mindcore"]["document_anchor"],
            document,
        ) else {
            return corrupt("source_anchor", "it carries no anchor this layer writes");
        };
        found.push(Anchor {
            kind: if payload.get("adoption_anchor").is_some() {
                AnchorKind::AdoptedCopy
            } else {
                AnchorKind::Fact
            },
            collection: ok!(text(row, "collection")),
            entry_id: ok!(text(row, "entry_id")),
            record_id: None,
            section,
            version,
        });
    }

    let records = sqlx::query(
        "SELECT r.collection, r.entry_id, r.record_id, r.payload FROM cognition_records r \
         JOIN knowledge_entries k ON k.collection = r.collection AND k.entry_id = r.entry_id \
         WHERE k.superseded_by IS NULL \
           AND json_extract(r.payload, '$.extensions.mindcore.document_anchor.collection') = ?1 \
           AND json_extract(r.payload, '$.extensions.mindcore.document_anchor.entry_id') = ?2",
    )
    .bind(&document.collection)
    .bind(&document.entry_id)
    .fetch_all(pool)
    .await;
    let records = match records {
        Ok(rows) => rows,
        Err(error) => {
            return storage(
                "the records anchored to the document could not be read",
                &error,
            )
        }
    };
    for row in &records {
        let payload = ok!(payload(row));
        let Some((section, version)) = decode_anchor(
            &payload["extensions"]["mindcore"]["document_anchor"],
            document,
        ) else {
            return corrupt(
                "cognition extensions",
                "it carries no anchor this layer writes",
            );
        };
        found.push(Anchor {
            kind: AnchorKind::CognitionRecord,
            collection: ok!(text(row, "collection")),
            entry_id: ok!(text(row, "entry_id")),
            record_id: Some(ok!(text(row, "record_id"))),
            section,
            version,
        });
    }

    SpokeResult::Ok(found)
}

/// The `(section, version)` an anchor object names for `document`, or `None` when it names another
/// document or a shape this layer does not write.
fn decode_anchor(value: &Value, document: &DocumentRef) -> Option<(Option<String>, u64)> {
    let object = value.as_object()?;
    if object.get("collection")?.as_str()? != document.collection
        || object.get("entry_id")?.as_str()? != document.entry_id
    {
        return None;
    }
    let version = object
        .get("version")?
        .as_u64()
        .filter(|version| *version >= 1)?;
    let section = match object.get("section") {
        None => None,
        Some(Value::String(id)) if !id.is_empty() => Some(id.clone()),
        Some(_) => return None,
    };
    Some((section, version))
}

fn payload(row: &sqlx::sqlite::SqliteRow) -> SpokeResult<Value> {
    match serde_json::from_str::<Value>(&ok!(text(row, "payload"))) {
        Ok(value) => SpokeResult::Ok(value),
        Err(error) => corrupt("payload", &format!("it is not JSON: {error}")),
    }
}

fn text(row: &sqlx::sqlite::SqliteRow, name: &str) -> SpokeResult<String> {
    match row.try_get::<Option<String>, _>(name) {
        Ok(Some(value)) => SpokeResult::Ok(value),
        Ok(None) => corrupt(name, "it is NULL"),
        Err(error) => storage(&format!("the {name} column could not be read"), &error),
    }
}

fn store_refusal<T>(context: &str, error: &KnowledgeError) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!("{context}: {error}"),
        None,
    )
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
