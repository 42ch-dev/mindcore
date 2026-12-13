//! The authorized read of this Mind's settled facts.
//!
//! The settlement journal is the only proof that an item settled: a record that merely carries
//! quote-span metadata is not citable until a committed proposal of this Mind's own perspective
//! run names it. Each named item's evidence set is read from its durable record — the memory
//! record's anchor or the knowledge entry's source anchor — and must equal the evidence the
//! proposal journaled at settlement, so a later write can never substitute prior evidence. Every
//! passage is cut from the authorized pinned version of the document it names, so no caller
//! supplies a passage or offset.

use serde_json::{json, Value};

use mindcore_sqlite::ingest::{settled_fact, settled_facts, SettledFact, SettledFactCursor};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::MemoryRecordsGetRequest;

use crate::ingest::perspective::{internal_reject, refused};
use crate::mind::Mind;

use super::{
    AdmittedItem, EvidenceRef, ItemFamily, PinnedDocument, MAX_CITED_ITEMS, MAX_FACTS_PER_CLAIM,
};

/// One document version one or more facts resolve into, read through the authorized pinned read.
struct DocumentPin {
    document_id: String,
    version: u64,
    digest: String,
    bytes: String,
}

/// The evidence set one settled item's durable record carries.
struct SettledEvidence {
    family: ItemFamily,
    text: String,
    as_of: String,
    facts: Vec<EvidenceRef>,
}

impl AdmittedItem {
    /// The most recently settled citable items of this Mind, memory and knowledge together.
    ///
    /// Candidates are the store's committed-fact pages, newest settlement first across the whole
    /// Mind — every run, every writer in this space — so the same store always answers the same
    /// list. At most [`MAX_CITED_ITEMS`] items are admitted in total across both families; an item
    /// whose record is gone, whose evidence does not match the journaled text, or whose pin no
    /// longer matches a document version named by its evidence never enters the list and does not
    /// consume the bound.
    pub(crate) async fn citable(mind: &Mind) -> SpokeResult<Vec<AdmittedItem>> {
        match collect(mind, None).await {
            Ok(items) => SpokeResult::Ok(items),
            Err(reject) => SpokeResult::Reject(reject),
        }
    }

    /// One requested settled item of this Mind, by the identity settlement wrote.
    ///
    /// The id must be one a committed proposal of this Mind's own perspective run names; any other
    /// id — a model claim, an unsettled record, another Mind's item — answers `None` instead of a
    /// passage cut from metadata that only looks like a settlement.
    pub(crate) async fn settled(mind: &Mind, item_id: &str) -> SpokeResult<Option<AdmittedItem>> {
        if item_id.trim().is_empty() {
            return SpokeResult::Reject(refused("a requested settled fact carries no id"));
        }
        match collect(mind, Some(item_id)).await {
            Ok(mut items) => SpokeResult::Ok(items.pop()),
            Err(reject) => SpokeResult::Reject(reject),
        }
    }
}

/// Walk this Mind's committed facts newest settlement first and admit the ones that resolve.
///
/// Candidates are paged by the store, so the whole journal is never materialised: one bounded page
/// is held at a time, and the walk stops as soon as the bound is filled. A record look-up per
/// candidate replaces any rescan of a record's history, and one pinned document read serves every
/// fact of that document version among the items that enter the list: a candidate that is skipped
/// keeps none of the bytes it read, so no run of unusable candidates accumulates documents. A live
/// denial of the candidates, a record or a pin is the caller's refusal, not an empty list; a
/// missing, unsettled or tampered artifact is simply not admitted.
async fn collect(mind: &Mind, requested: Option<&str>) -> Result<Vec<AdmittedItem>, SpokeReject> {
    let (_, authority, _, scope) = match mind.ingest_authority().await {
        SpokeResult::Ok(context) => context,
        SpokeResult::Reject(reject) => return Err(reject),
    };
    let space_id = scope.scope_id.as_str();
    let mut pins: Vec<DocumentPin> = Vec::new();
    let mut items: Vec<AdmittedItem> = Vec::new();
    if let Some(item_id) = requested {
        let candidate = match settled_fact(&authority.connection, space_id, item_id).await {
            SpokeResult::Ok(candidate) => candidate,
            SpokeResult::Reject(reject) => return Err(reject),
        };
        if let Some(candidate) = candidate {
            let held = pins.len();
            match admit_one(mind, &candidate, &mut pins).await? {
                Some(item) => items.push(item),
                None => pins.truncate(held),
            }
        }
        return Ok(items);
    }
    let mut cursor: Option<SettledFactCursor> = None;
    loop {
        let (page, next) =
            match settled_facts(&authority.connection, space_id, cursor.as_ref()).await {
                SpokeResult::Ok(page) => page,
                SpokeResult::Reject(reject) => return Err(reject),
            };
        for candidate in page {
            if items
                .iter()
                .any(|item| item.item_id() == candidate.record_id)
            {
                continue;
            }
            let held = pins.len();
            match admit_one(mind, &candidate, &mut pins).await? {
                Some(item) => {
                    items.push(item);
                    if items.len() == MAX_CITED_ITEMS {
                        return Ok(items);
                    }
                }
                // A skipped candidate keeps none of the document bytes it read.
                None => pins.truncate(held),
            }
        }
        match next {
            Some(next) => cursor = Some(next),
            None => return Ok(items),
        }
    }
}

/// Admit one journaled item, reading its evidence record and every pin it names.
async fn admit_one(
    mind: &Mind,
    candidate: &SettledFact,
    pins: &mut Vec<DocumentPin>,
) -> Result<Option<AdmittedItem>, SpokeReject> {
    let Some(evidence) = evidence_of(mind, &candidate.record_id).await? else {
        return Ok(None);
    };
    // The durable record must carry the text settlement wrote under this identity: a record that
    // merely shares the id is not the settled item.
    if evidence.text != candidate.text {
        return Ok(None);
    }
    // The durable record must also carry exactly the evidence settlement journaled for it. A
    // record whose anchor names another fact, another date or another document version after
    // settlement is a substituted artifact, not the settled item.
    let Some((as_of, facts)) = journaled(&candidate.anchor) else {
        return Ok(None);
    };
    if as_of != evidence.as_of || facts != evidence.facts {
        return Ok(None);
    }
    for fact in &evidence.facts {
        if pins
            .iter()
            .any(|pin| pin.document_id == fact.document_id && pin.version == fact.version)
        {
            continue;
        }
        match mind.read_document(&fact.document_id, fact.version).await {
            SpokeResult::Ok(source) => pins.push(DocumentPin {
                document_id: fact.document_id.clone(),
                version: fact.version,
                digest: blake3::hash(source.bytes.as_bytes()).to_hex().to_string(),
                bytes: source.bytes,
            }),
            SpokeResult::Reject(reject) if absent(&reject) => return Ok(None),
            SpokeResult::Reject(reject) => return Err(reject),
        }
    }
    let pinned: Vec<PinnedDocument<'_>> = pins
        .iter()
        .map(|pin| PinnedDocument {
            document_id: pin.document_id.as_str(),
            version: pin.version,
            digest: pin.digest.as_str(),
            bytes: pin.bytes.as_str(),
        })
        .collect();
    match AdmittedItem::admit(
        &candidate.record_id,
        evidence.family,
        &evidence.text,
        &evidence.as_of,
        &evidence.facts,
        &pinned,
    ) {
        SpokeResult::Ok(item) => Ok(Some(item)),
        // A fact outside its pin or a digest the pin no longer matches: the item never enters.
        SpokeResult::Reject(_) => Ok(None),
    }
}

/// The evidence set one settled item's durable record carries, or `None` when no such item reads.
async fn evidence_of(mind: &Mind, item_id: &str) -> Result<Option<SettledEvidence>, SpokeReject> {
    match mind.knowledge_get(item_id, None).await {
        SpokeResult::Ok(entry) => {
            let Some(anchor) = entry.source_anchor else {
                return Ok(None);
            };
            let anchor = serde_json::to_value(&anchor)
                .map_err(|_| internal_reject("the settled entry's anchor is not representable"))?;
            Ok(settled(
                anchor.get("extensions"),
                ItemFamily::Knowledge,
                entry.body.summary.unwrap_or_default(),
            ))
        }
        SpokeResult::Reject(reject) if absent(&reject) => memory_evidence(mind, item_id).await,
        SpokeResult::Reject(reject) => Err(reject),
    }
}

/// The evidence a settled memory record carries: its one anchor's `mindcore` extension.
async fn memory_evidence(
    mind: &Mind,
    item_id: &str,
) -> Result<Option<SettledEvidence>, SpokeReject> {
    let request: MemoryRecordsGetRequest = serde_json::from_value(json!({
        "space_id": mind.row().id.as_str(),
        "record_id": item_id,
    }))
    .map_err(|_| internal_reject("the settled record read request is not representable"))?;
    match mind.get_record(&request).await {
        SpokeResult::Ok(response) => {
            let body = serde_json::to_value(&response)
                .map_err(|_| internal_reject("the settled record is not representable"))?;
            let record = &body["record"];
            if record.get("tombstone").is_some() {
                return Ok(None);
            }
            let text = record["content"]["text"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            Ok(settled(
                record["provenance"]["anchors"][0].get("extensions"),
                ItemFamily::Memory,
                text,
            ))
        }
        SpokeResult::Reject(reject) if absent(&reject) => Ok(None),
        SpokeResult::Reject(reject) => Err(reject),
    }
}

/// The evidence set a proposal journaled at settlement, or `None` when the row carries no complete
/// provenance: a proposal without its facts and date proves nothing a record's anchor could not.
fn journaled(anchor: &Value) -> Option<(String, Vec<EvidenceRef>)> {
    let as_of = anchor.get("as_of")?.as_str()?.to_owned();
    let facts: Vec<EvidenceRef> = serde_json::from_value(anchor.get("facts")?.clone()).ok()?;
    if facts.is_empty() || facts.len() > MAX_FACTS_PER_CLAIM {
        return None;
    }
    Some((as_of, facts))
}

/// Whether a read answers that the named artifact does not exist, as opposed to a denial.
fn absent(reject: &SpokeReject) -> bool {
    matches!(
        reject.code,
        SpokeRejectCode::NotFound | SpokeRejectCode::KnowledgeEntryNotFound
    )
}

/// Read one `mindcore` settlement extension into its evidence set, or `None` when the record does
/// not carry the reviewed shape: a date, one to the bounded number of fact references and a text.
fn settled(
    extensions: Option<&Value>,
    family: ItemFamily,
    text: String,
) -> Option<SettledEvidence> {
    let settlement = extensions?.get("mindcore")?.get("quote_span")?;
    let as_of = settlement.get("as_of")?.as_str()?;
    let facts: Vec<EvidenceRef> = serde_json::from_value(settlement.get("facts")?.clone()).ok()?;
    if text.trim().is_empty() || facts.is_empty() || facts.len() > MAX_FACTS_PER_CLAIM {
        return None;
    }
    Some(SettledEvidence {
        family,
        text,
        as_of: as_of.to_owned(),
        facts,
    })
}
