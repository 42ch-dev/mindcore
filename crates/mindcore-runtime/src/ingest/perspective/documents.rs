//! The documents leg of `mindcore-perspective-v2`: the fixed extractor and reviewer prompts and
//! their closed output schemas, the bounded payloads, the receipt, fact and date checks over the
//! pinned bytes, and the settlement of each accepted claim through the existing capture, review
//! and knowledge gates.
//!
//! The leg rejects every claim of a document without a receipt; a fact or a date quotation is
//! located in the pinned bytes, never trusted from the model, and a cited item must be one this
//! Mind already settled. The module itself is private; its public items are re-exported from the
//! parent `perspective` module at their original paths.

use std::num::NonZeroU64;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use mindcore_sqlite::ingest::{IngestChunk, RunKey};
use spoke_operations::{jcs_sha256_hex, SpokeReject, SpokeResult};
use spoke_schemas::data::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
use spoke_schemas::memory_candidates_review_request::Decision;
use spoke_schemas::KnowledgeEntry;

use crate::ingest::methodology::{match_reviewer, reviewer_schema, ReviewAction};
use crate::mind::{Capture, Mind};

use super::{
    decode_role, finish, internal_reject, lifted, numeric_edge, occurrence_offsets, pinned,
    refused, AccessDecision, AccessQuote, AccessRecord, Perspective, METHODOLOGY_VERSION,
};

mod admission;
#[cfg(test)]
mod admission_tests;

/// The most claims one documents-leg reply may carry for one chunk.
pub const MAX_CLAIMS_PER_CHUNK: usize = 32;

/// The most fact quotations one claim may carry.
pub const MAX_FACTS_PER_CLAIM: usize = 8;

/// The most admitted items one claim may cite.
pub const MAX_PRIOR_CITATIONS: usize = 8;

/// The most recently settled items a documents-leg payload renders, in the caller's order.
pub const MAX_CITED_ITEMS: usize = 64;

/// The most bytes of one cited item's fact text a payload renders.
pub const MAX_FACT_TEXT_BYTES: usize = 240;

/// The fixed skeleton of the documents leg's extractor call; the run's bound host receives it
/// verbatim. The library locates every quotation itself, so the reply never names an offset.
pub const DOCUMENTS_PROMPT: &str = "Extract the durable facts one source chunk states for this \
     perspective. Read document, which names the document and the receipt it holds, cited_items, \
     which are items this perspective already settled and may rest on, and chunk_text, the material \
     to read. Return one claims array with at most 32 claims. Each claim carries exactly family, \
     kind, text, as_of, facts and prior. family is memory when the perspective learned, observed or \
     received the claim, and knowledge when it is a fact the perspective holds; kind names the \
     claim's sort in two or three words and is not empty; text restates the claim in one \
     self-contained, non-empty sentence. facts holds one to 8 quotations, each copied byte for byte \
     from chunk_text, each occurring exactly once there, and only what the claim states. as_of is \
     the non-empty date the perspective learned or made it, copied byte for byte from \
     document.date_quote or from inside one of the facts you quote; a date that occurs only \
     elsewhere in chunk_text, or only as part of a longer number, is refused. prior lists at most 8 \
     ids, each one of cited_items and no other; it is an empty array when the claim cites none. \
     Never invent an id, a date or a quotation, and never return a member beyond family, kind, \
     text, as_of, facts and prior.";

/// The fixed skeleton of the documents leg's reviewer call. The reviewer decides the extractor's
/// claims and never supplies a fact, a date or a citation of its own.
pub const CLAIM_REVIEW_PROMPT: &str = "Review the claims one extracted source chunk yielded for \
     this perspective. Read document, chunk_text, cited_items and claims. document.date_quote is \
     the receipt's proven date quotation, or null when the receipt carries none; cited_items are \
     the settled items the extractor's prior ids name. Return one decisions array with exactly one \
     decision for every claim index, zero through the last index, each index once. Every decision \
     carries index, action and reason, and no member beyond index, action, reason, kind and \
     content. accept keeps the claim as extracted. reject refuses it: reason says why the chunk's \
     bytes or the receipt's date do not support it. revise replaces the claim's text, and \
     optionally its kind, when the chunk supports a truer statement: carry a content object whose \
     only member is the required non-empty text replacement, and a non-empty kind member of the \
     decision only when the kind changes. A revise carries no top-level text. accept and reject \
     carry neither kind nor content. The facts, the date and the prior citations belong to the \
     extractor: never supply, widen, move or replace one.";

/// What family a settled claim belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemFamily {
    Memory,
    Knowledge,
}

/// One reference into a pinned document version: the exact bytes a claim's fact, or a document's
/// date, occupies. The runtime derives it from the pinned bytes; a caller or a model never supplies
/// an offset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceRef {
    pub document_id: String,
    pub version: u64,
    pub byte_start: u64,
    pub byte_end: u64,
    /// Lowercase BLAKE3 of the pinned document version's exact bytes.
    pub digest: String,
}

/// One pinned source version the documents leg reads from.
#[derive(Clone, Copy, Debug)]
pub struct PinnedDocument<'a> {
    pub document_id: &'a str,
    pub version: u64,
    /// The manifest's lowercase BLAKE3 of `bytes`.
    pub digest: &'a str,
    pub bytes: &'a str,
}

/// One document of the documents leg: its pinned version, the chunk being read and the journaled
/// access decision that admits it.
#[derive(Clone, Copy, Debug)]
pub struct DocumentLeg<'a> {
    pub document: PinnedDocument<'a>,
    pub chunk: &'a IngestChunk,
    pub access: &'a AccessRecord,
}

/// One item this Mind already settled, as the documents leg may cite it.
///
/// Built only by [`AdmittedItem::admit`] from a settled item and the pinned documents that resolve
/// its facts: the library cuts the passages from those bytes, so a host can never supply a passage
/// or an offset. Which items are settled is the authorized driver's question; a validator over an
/// in-memory slice is not an authority boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdmittedItem {
    item_id: String,
    family: ItemFamily,
    text: String,
    as_of: String,
    facts: Vec<EvidenceRef>,
    fact_texts: Vec<String>,
}

impl AdmittedItem {
    /// Build the admitted input for one settled item.
    ///
    /// Every fact must resolve inside a pin of the same document id and version whose digest still
    /// matches, on a character boundary; its passage is cut from those bytes. An empty id, an
    /// empty fact set, or a fact that does not resolve refuses before any payload is rendered.
    pub(crate) fn admit(
        item_id: &str,
        family: ItemFamily,
        text: &str,
        as_of: &str,
        facts: &[EvidenceRef],
        pins: &[PinnedDocument<'_>],
    ) -> SpokeResult<Self> {
        if item_id.trim().is_empty() {
            return SpokeResult::Reject(refused("an admitted item carries no id"));
        }
        if facts.is_empty() || facts.len() > MAX_FACTS_PER_CLAIM {
            return SpokeResult::Reject(refused(format!(
                "an admitted item carries {} facts, one to {MAX_FACTS_PER_CLAIM} is the bound",
                facts.len()
            )));
        }
        let mut fact_texts = Vec::with_capacity(facts.len());
        for fact in facts {
            let Some(pin) = pins
                .iter()
                .find(|pin| pin.document_id == fact.document_id && pin.version == fact.version)
            else {
                return SpokeResult::Reject(refused(
                    "an admitted fact does not resolve to a pinned document version",
                ));
            };
            if let SpokeResult::Reject(reject) = finish(pinned(pin.bytes, pin.digest)) {
                return SpokeResult::Reject(reject);
            }
            if pin.digest != fact.digest {
                return SpokeResult::Reject(refused(
                    "an admitted fact does not name its pinned document digest",
                ));
            }
            let (Ok(start), Ok(end)) = (
                usize::try_from(fact.byte_start),
                usize::try_from(fact.byte_end),
            ) else {
                return SpokeResult::Reject(refused(
                    "an admitted fact span does not fit this machine",
                ));
            };
            let Some(body) = pin.bytes.get(start..end) else {
                return SpokeResult::Reject(refused(
                    "an admitted fact span does not fall on the document's UTF-8 boundaries",
                ));
            };
            if body.is_empty() {
                return SpokeResult::Reject(refused("an admitted fact span is empty"));
            }
            fact_texts.push(body.to_owned());
        }
        SpokeResult::Ok(Self {
            item_id: item_id.to_owned(),
            family,
            text: text.to_owned(),
            as_of: as_of.to_owned(),
            facts: facts.to_vec(),
            fact_texts,
        })
    }

    pub fn item_id(&self) -> &str {
        &self.item_id
    }

    pub fn family(&self) -> ItemFamily {
        self.family
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn as_of(&self) -> &str {
        &self.as_of
    }

    pub fn facts(&self) -> &[EvidenceRef] {
        &self.facts
    }

    pub fn fact_texts(&self) -> &[String] {
        &self.fact_texts
    }
}

/// One extractor claim whose facts, date and citations resolved against the pinned bytes.
///
/// Built only by [`validate_claim_output`]: its fields are private so no caller can fabricate a
/// claim that skipped the receipt, fact or date checks and hand it to the reviewer or settlement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedFactClaim {
    index: u32,
    family: ItemFamily,
    kind: String,
    text: String,
    as_of: String,
    as_of_span: AccessQuote,
    facts: Vec<EvidenceRef>,
    prior: Vec<String>,
}

impl ValidatedFactClaim {
    /// The claim's position in the reply: the index a reviewer decision names.
    pub fn index(&self) -> u32 {
        self.index
    }

    pub fn family(&self) -> ItemFamily {
        self.family
    }

    pub fn kind(&self) -> &str {
        &self.kind
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The date quotation the extractor copied, byte for byte.
    pub fn as_of(&self) -> &str {
        &self.as_of
    }

    /// Where the runtime located that date: inside a fact span or the document's date span.
    pub fn as_of_span(&self) -> &AccessQuote {
        &self.as_of_span
    }

    pub fn facts(&self) -> &[EvidenceRef] {
        &self.facts
    }

    pub fn prior(&self) -> &[String] {
        &self.prior
    }
}

/// One reviewed claim: the extractor's claim, unchanged, plus the decision's outcome.
///
/// Built only by [`validate_claim_review`], so every settled claim passed the same reviewer rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewedFactClaim {
    claim: ValidatedFactClaim,
    action: ReviewAction,
    kind: String,
    text: String,
    reason: String,
}

impl ReviewedFactClaim {
    pub fn claim(&self) -> &ValidatedFactClaim {
        &self.claim
    }

    pub fn action(&self) -> ReviewAction {
        self.action
    }

    /// The replacement kind for a revise; the extractor's kind otherwise.
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// The replacement text for a revise; the extractor's text otherwise.
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn reason(&self) -> &str {
        &self.reason
    }
}

/// One claim settlement committed: the record it wrote, and the evidence it carries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettledItem {
    /// The stored record or entry id a later judgment cites.
    pub item_id: String,
    pub family: ItemFamily,
    pub kind: String,
    pub text: String,
    pub as_of: String,
    pub facts: Vec<EvidenceRef>,
    pub prior: Vec<String>,
    /// Every record the settlement wrote; one for a promote.
    pub record_ids: Vec<String>,
}

/// Output schema handed to the documents leg's extractor; the library validates the reply itself.
pub fn claim_schema() -> &'static Value {
    static SCHEMA: LazyLock<Value> = LazyLock::new(|| {
        json!({
            "type": "object",
            "properties": {
                "claims": {
                    "type": "array",
                    "maxItems": MAX_CLAIMS_PER_CHUNK,
                    "items": {
                        "type": "object",
                        "properties": {
                            "family": { "type": "string", "enum": ["memory", "knowledge"] },
                            "kind": { "type": "string", "minLength": 1 },
                            "text": { "type": "string", "minLength": 1 },
                            "as_of": { "type": "string", "minLength": 1 },
                            "facts": {
                                "type": "array",
                                "minItems": 1,
                                "maxItems": MAX_FACTS_PER_CLAIM,
                                "items": { "type": "string", "minLength": 1 },
                            },
                            "prior": {
                                "type": "array",
                                "maxItems": MAX_PRIOR_CITATIONS,
                                "items": { "type": "string", "minLength": 1 },
                            },
                        },
                        "required": ["family", "kind", "text", "as_of", "facts", "prior"],
                        "additionalProperties": false,
                    },
                },
            },
            "required": ["claims"],
            "additionalProperties": false,
        })
    });
    &SCHEMA
}

/// Output schema handed to the documents leg's reviewer: the reviewer's one decision vocabulary,
/// with no member that could supply or move a fact.
pub fn claim_review_schema() -> &'static Value {
    reviewer_schema()
}

/// The one payload the documents leg's extractor reads: the methodology, the leg, the perspective,
/// the batch's optional note, the document with its receipt, the chunk's exact text and the items
/// this perspective already settled.
pub fn documents_payload(
    perspective: &Perspective,
    source_note: Option<&str>,
    path: Option<&str>,
    leg: &DocumentLeg<'_>,
    cited: &[AdmittedItem],
) -> String {
    json!({
        "methodology": METHODOLOGY_VERSION,
        "leg": "documents",
        "perspective": perspective,
        "source_note": source_note,
        "document": document_value(path, leg),
        "chunk_text": chunk_text(leg),
        "cited_items": cited_items(cited),
    })
    .to_string()
}

/// The settled items a documents-leg payload renders, in the caller's recency order and bounded.
fn cited_items(cited: &[AdmittedItem]) -> Vec<Value> {
    cited
        .iter()
        .take(MAX_CITED_ITEMS)
        .map(|item| {
            json!({
                "id": item.item_id(),
                "family": item.family(),
                "text": item.text(),
                "as_of": item.as_of(),
                "facts": item
                    .fact_texts()
                    .iter()
                    .map(|text| clip(text, MAX_FACT_TEXT_BYTES))
                    .collect::<Vec<_>>(),
            })
        })
        .collect()
}

/// The one payload the documents leg's reviewer reads: the same document, chunk and cited items,
/// and the validated claims with their fact quotations.
pub fn documents_review_payload(
    perspective: &Perspective,
    source_note: Option<&str>,
    path: Option<&str>,
    leg: &DocumentLeg<'_>,
    cited: &[AdmittedItem],
    claims: &[ValidatedFactClaim],
) -> String {
    json!({
        "methodology": METHODOLOGY_VERSION,
        "leg": "documents",
        "perspective": perspective,
        "source_note": source_note,
        "document": document_value(path, leg),
        "chunk_text": chunk_text(leg),
        "cited_items": cited_items(cited),
        "claims": claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim.index(),
                    "family": claim.family(),
                    "kind": claim.kind(),
                    "text": claim.text(),
                    "as_of": claim.as_of(),
                    "facts": claim
                        .facts()
                        .iter()
                        .map(|fact| fact_text(leg, fact))
                        .collect::<Vec<_>>(),
                    "prior": claim.prior(),
                })
            })
            .collect::<Vec<_>>(),
    })
    .to_string()
}

/// Validate one documents-leg reply against the pinned document, its chunk and its receipt.
///
/// A document without a receipt refuses every claim. A claim needs one to eight facts, each an
/// exact quotation occurring exactly once in the chunk; `as_of` must be written inside one of those
/// fact spans or inside the document's date span, never only as the tail of a longer number; and
/// every `prior` id must be an item this Mind already settled. Every located span is returned in
/// document bytes, so neither the caller nor the model supplies an offset.
pub fn validate_claim_output(
    value: &Value,
    leg: &DocumentLeg<'_>,
    admitted: &[AdmittedItem],
) -> SpokeResult<Vec<ValidatedFactClaim>> {
    finish(validated_claims(value, leg, admitted))
}

/// Validate one documents-leg reviewer reply against the exact claims the extractor produced.
///
/// The reply must decide every claim index exactly once. Each reviewed claim carries the
/// extractor's facts, date and citations unchanged; a revise may replace only the kind and the
/// text.
pub fn validate_claim_review(
    value: &Value,
    claims: &[ValidatedFactClaim],
) -> SpokeResult<Vec<ReviewedFactClaim>> {
    finish(reviewed_claims(value, claims))
}

/// Settle every accepted or revised claim through the existing typed gates: a memory claim through
/// capture and review, a knowledge claim through `knowledge_put`. A rejected claim writes nothing.
///
/// The identity of a claim is derived from the run, the chunk and the claim's index, so a retried
/// step replays the same capture, review and entry instead of writing a second copy. The provenance
/// each record carries names the pinned document and version, every fact's byte span and digest,
/// the date the claim settled under and the items it cited. Only the authorized driver, in this
/// crate, can turn a validated claim into these writes; no host-facing entry point is exported.
pub(crate) async fn settle_claims(
    mind: &Mind,
    key: RunKey<'_>,
    subject: &str,
    leg: &DocumentLeg<'_>,
    claims: &[ReviewedFactClaim],
) -> SpokeResult<Vec<SettledItem>> {
    if key.space_id != mind.row().id.as_str() {
        return SpokeResult::Reject(refused("the run belongs to another space than this Mind"));
    }
    let mut settled = Vec::new();
    for claim in claims {
        if claim.action == ReviewAction::Reject {
            continue;
        }
        let identity = match claim_identity(key, leg.chunk, claim.claim.index) {
            Ok(identity) => identity,
            Err(reject) => return SpokeResult::Reject(reject),
        };
        let record_ids = match claim.claim.family {
            ItemFamily::Memory => match settle_memory(mind, subject, &identity, claim).await {
                Ok(ids) => ids,
                Err(reject) => return SpokeResult::Reject(reject),
            },
            ItemFamily::Knowledge => match settle_knowledge(mind, &identity, claim).await {
                Ok(ids) => ids,
                Err(reject) => return SpokeResult::Reject(reject),
            },
        };
        let Some(item_id) = record_ids.first().cloned() else {
            return SpokeResult::Reject(internal_reject("a settled claim committed no record"));
        };
        settled.push(SettledItem {
            item_id,
            family: claim.claim.family,
            kind: claim.kind.clone(),
            text: claim.text.clone(),
            as_of: claim.claim.as_of.clone(),
            facts: claim.claim.facts.clone(),
            prior: claim.claim.prior.clone(),
            record_ids,
        });
    }
    SpokeResult::Ok(settled)
}

/// The reply the documents leg's extractor answers.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentsOutput {
    claims: Vec<ClaimOutput>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimOutput {
    family: ItemFamily,
    kind: String,
    text: String,
    as_of: String,
    facts: Vec<String>,
    prior: Vec<String>,
}

/// The stable identity one claim settles under, derived from the run, the chunk and its index.
struct ClaimIdentity {
    item: String,
    capture: String,
    review: String,
    knowledge: String,
}

fn validated_claims(
    value: &Value,
    leg: &DocumentLeg<'_>,
    admitted: &[AdmittedItem],
) -> Result<Vec<ValidatedFactClaim>, SpokeReject> {
    let (start, end) = prove_document(leg)?;
    if leg.access.access == AccessDecision::None {
        return Err(refused(
            "the document carries no receipt for this perspective",
        ));
    }
    let DocumentsOutput { claims } = decode_role(value, "documents")?;
    if claims.len() > MAX_CLAIMS_PER_CHUNK {
        return Err(refused(format!(
            "the documents reply carries {} claims for one chunk, more than the {MAX_CLAIMS_PER_CHUNK} the methodology admits",
            claims.len()
        )));
    }
    let chunk_text = leg.document.bytes.get(start..end).unwrap_or_default();
    let mut validated = Vec::with_capacity(claims.len());
    for (position, claim) in claims.into_iter().enumerate() {
        let index = position as u32;
        if claim.kind.trim().is_empty() {
            return Err(refused(format!("claim {index} carries no kind")));
        }
        if claim.text.trim().is_empty() {
            return Err(refused(format!("claim {index} carries no text")));
        }
        if claim.facts.is_empty() || claim.facts.len() > MAX_FACTS_PER_CLAIM {
            return Err(refused(format!(
                "claim {index} carries {} facts, one to {MAX_FACTS_PER_CLAIM} is the bound",
                claim.facts.len()
            )));
        }
        if claim.prior.len() > MAX_PRIOR_CITATIONS {
            return Err(refused(format!(
                "claim {index} cites {} items, more than the {MAX_PRIOR_CITATIONS} the methodology admits",
                claim.prior.len()
            )));
        }
        let mut facts = Vec::with_capacity(claim.facts.len());
        for quote in &claim.facts {
            facts.push(fact_ref(quote, leg, chunk_text, index)?);
        }
        let as_of_span = date_span(
            &facts,
            leg.access.date.as_ref(),
            &claim.as_of,
            leg.document.bytes,
        )
        .map_err(|reject| refused(format!("claim {index}: {}", reject.message)))?;
        for id in &claim.prior {
            if !admitted.iter().any(|item| item.item_id() == id) {
                return Err(refused(format!(
                    "claim {index} cites {id}, which this Mind has not settled"
                )));
            }
        }
        validated.push(ValidatedFactClaim {
            index,
            family: claim.family,
            kind: claim.kind,
            text: claim.text,
            as_of: claim.as_of,
            as_of_span,
            facts,
            prior: claim.prior,
        });
    }
    Ok(validated)
}

fn reviewed_claims(
    value: &Value,
    claims: &[ValidatedFactClaim],
) -> Result<Vec<ReviewedFactClaim>, SpokeReject> {
    let outcomes = match_reviewer(
        value,
        claims.len(),
        true,
        |index| claims[index].kind(),
        |index| claims[index].text(),
    )?;
    Ok(claims
        .iter()
        .cloned()
        .zip(outcomes)
        .map(|(claim, outcome)| ReviewedFactClaim {
            claim,
            action: outcome.action,
            kind: outcome.kind,
            text: outcome.text,
            reason: outcome.reason,
        })
        .collect())
}

/// Prove the pinned bytes, the document identity and the chunk digest all name one another.
fn prove_document(leg: &DocumentLeg<'_>) -> Result<(usize, usize), SpokeReject> {
    pinned(leg.document.bytes, leg.document.digest)?;
    if leg.chunk.document_id != leg.document.document_id {
        return Err(refused(format!(
            "the chunk belongs to document {} instead of {}",
            leg.chunk.document_id, leg.document.document_id
        )));
    }
    if leg.chunk.version != leg.document.version {
        return Err(refused(format!(
            "the chunk is bound to version {} instead of {}",
            leg.chunk.version, leg.document.version
        )));
    }
    let (Ok(start), Ok(end)) = (
        usize::try_from(leg.chunk.start),
        usize::try_from(leg.chunk.end),
    ) else {
        return Err(refused("the chunk span does not fit this machine"));
    };
    let Some(body) = leg.document.bytes.get(start..end) else {
        return Err(refused(
            "the pinned document does not carry the chunk's byte span",
        ));
    };
    if blake3::hash(body.as_bytes()).to_hex().as_str() != leg.chunk.digest {
        return Err(refused(
            "the chunk digest does not match the bytes being validated",
        ));
    }
    Ok((start, end))
}

/// Resolve one claim's fact quotation inside the supplied chunk, exactly once.
fn fact_ref(
    quote: &str,
    leg: &DocumentLeg<'_>,
    chunk_text: &str,
    index: u32,
) -> Result<EvidenceRef, SpokeReject> {
    if quote.is_empty() {
        return Err(refused(format!("claim {index} carries an empty fact")));
    }
    let mut found = occurrence_offsets(chunk_text, quote);
    let Some(relative) = found.next() else {
        return Err(refused(format!(
            "claim {index}'s fact does not occur in the chunk"
        )));
    };
    if found.next().is_some() {
        return Err(refused(format!(
            "claim {index}'s fact occurs more than once in the chunk"
        )));
    }
    let start = leg.chunk.start + relative as u64;
    Ok(EvidenceRef {
        document_id: leg.document.document_id.to_owned(),
        version: leg.document.version,
        byte_start: start,
        byte_end: start + quote.len() as u64,
        digest: leg.document.digest.to_owned(),
    })
}

/// Locate `as_of` inside one of the claim's fact spans or the document's date span.
///
/// An occurrence that is only part of a longer number never counts, at either edge: `1 月` cannot
/// settle a date the document wrote as `11 月`, and `10 月 2` cannot settle `10 月 22 日`.
fn date_span(
    facts: &[EvidenceRef],
    document_date: Option<&AccessQuote>,
    as_of: &str,
    document: &str,
) -> Result<AccessQuote, SpokeReject> {
    if as_of.trim().is_empty() {
        return Err(refused("the claim carries no as_of date"));
    }
    let mut seen = false;
    let mut non_edge_seen = false;
    for start in occurrence_offsets(document, as_of) {
        seen = true;
        if numeric_edge(document, start, as_of) {
            continue;
        }
        non_edge_seen = true;
        let end = start + as_of.len();
        let inside_fact = facts
            .iter()
            .any(|fact| start as u64 >= fact.byte_start && end as u64 <= fact.byte_end);
        let inside_date = document_date
            .is_some_and(|date| start as u64 >= date.byte_start && end as u64 <= date.byte_end);
        if inside_fact || inside_date {
            return Ok(AccessQuote {
                text: as_of.to_owned(),
                byte_start: start as u64,
                byte_end: end as u64,
            });
        }
    }
    if !seen {
        return Err(refused("the as_of date does not occur in the document"));
    }
    if !non_edge_seen {
        return Err(refused("the as_of date is part of a longer number"));
    }
    Err(refused(
        "the as_of date is not written inside a fact span or the document's date span",
    ))
}

/// The document member both documents-leg payloads render.
fn document_value(path: Option<&str>, leg: &DocumentLeg<'_>) -> Value {
    json!({
        "id": leg.document.document_id,
        "version": leg.document.version,
        "path": path,
        "access": leg.access.access,
        "anchors": leg
            .access
            .anchors
            .iter()
            .map(|anchor| anchor.text.as_str())
            .collect::<Vec<_>>(),
        "date_quote": leg.access.date.as_ref().map(|date| date.text.as_str()),
    })
}

/// The chunk's exact text, the only material the extractor and the reviewer read.
fn chunk_text<'a>(leg: &DocumentLeg<'a>) -> &'a str {
    let (Ok(start), Ok(end)) = (
        usize::try_from(leg.chunk.start),
        usize::try_from(leg.chunk.end),
    ) else {
        return "";
    };
    leg.document.bytes.get(start..end).unwrap_or_default()
}

/// Re-cut one fact's passage from the pinned bytes, never from what the model saw.
fn fact_text<'a>(leg: &DocumentLeg<'a>, fact: &EvidenceRef) -> &'a str {
    if fact.document_id != leg.document.document_id || fact.version != leg.document.version {
        return "";
    }
    let (Ok(start), Ok(end)) = (
        usize::try_from(fact.byte_start),
        usize::try_from(fact.byte_end),
    ) else {
        return "";
    };
    leg.document.bytes.get(start..end).unwrap_or_default()
}

/// Clip one rendered passage to its byte bound on a character boundary.
pub(super) fn clip(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The stable settlement identity of one reviewed claim of a chunk.
///
/// It is the identity [`settle_claims`] derives for a knowledge entry and for the proposal row; a
/// memory claim's committed record id is issued by the capture and review boundary and is not this
/// value. A proposal row still names exactly the claim a replay re-derives.
pub(crate) fn claim_proposal_id(
    key: RunKey<'_>,
    chunk: &IngestChunk,
    index: u32,
) -> Result<String, SpokeReject> {
    claim_identity(key, chunk, index).map(|identity| identity.item)
}

fn claim_identity(
    key: RunKey<'_>,
    chunk: &IngestChunk,
    index: u32,
) -> Result<ClaimIdentity, SpokeReject> {
    let digest = lifted(jcs_sha256_hex(&json!({
        "space_id": key.space_id,
        "requester": key.requester,
        "run_id": key.run_id,
        "document_id": chunk.document_id,
        "version": chunk.version,
        "chunk_id": chunk.chunk_id,
        "index": index,
        "leg": "documents",
    })))?;
    let item = format!("ing_{}", &digest[..32]);
    Ok(ClaimIdentity {
        capture: format!("{item}-capture"),
        review: format!("{item}-review"),
        knowledge: format!("{item}-knowledge"),
        item,
    })
}

/// The provenance one settled claim writes: the first fact names the record's one anchor and the
/// whole reference set rides beside it, so a later run resolves every fact and every citation.
fn claim_provenance(claim: &ReviewedFactClaim) -> Result<Value, SpokeReject> {
    let Some(first) = claim.claim.facts.first() else {
        return Err(internal_reject("a settled claim carries no fact"));
    };
    Ok(json!({
        "source_id": &first.document_id,
        "quote_span": {
            "byte_start": first.byte_start,
            "byte_end": first.byte_end,
            "as_of": &claim.claim.as_of,
            "facts": &claim.claim.facts,
            "prior": &claim.claim.prior,
        },
    }))
}

async fn settle_memory(
    mind: &Mind,
    subject: &str,
    identity: &ClaimIdentity,
    claim: &ReviewedFactClaim,
) -> Result<Vec<String>, SpokeReject> {
    let provenance = claim_provenance(claim)?;
    let extensions = json!({ "mindcore": provenance });
    let content = json!({ "text": &claim.text });
    let capture = Capture {
        subject,
        context: None,
        content: &content,
        occurred_at: None,
        kind_hint: Some(claim.kind.as_str()),
        idempotency_key: &identity.capture,
        extensions: Some(&extensions),
    };
    let captured = lifted(mind.capture_with_receipt(&capture).await)?;
    let body = serde_json::to_value(&captured.response)
        .map_err(|_| internal_reject("the capture receipt is not representable"))?;
    let Some(candidate) = body
        .pointer("/result/candidate_ids/0")
        .and_then(Value::as_str)
    else {
        return Err(internal_reject("the capture committed no candidate"));
    };
    let decision = Decision::Promote {
        content_override: None,
        kind: None,
    };
    let reviewed = lifted(mind.review(candidate, &decision, &identity.review).await)?;
    let body = serde_json::to_value(&reviewed)
        .map_err(|_| internal_reject("the review receipt is not representable"))?;
    Ok(body
        .pointer("/result/record_ids")
        .and_then(Value::as_array)
        .map(|ids| {
            ids.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default())
}

async fn settle_knowledge(
    mind: &Mind,
    identity: &ClaimIdentity,
    claim: &ReviewedFactClaim,
) -> Result<Vec<String>, SpokeReject> {
    let first = claim
        .claim
        .facts
        .first()
        .ok_or_else(|| internal_reject("a validated claim carries no fact"))?;
    let provenance = claim_provenance(claim)?;
    let canonical = KnowledgeEntryCanonicalName::try_from(claim.kind.clone())
        .map_err(|_| refused("the knowledge kind is not a canonical name"))?;
    let entry = KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody {
            summary: Some(claim.text.clone()),
            ..KnowledgeEntryBody::default()
        },
        canonical_name: canonical,
        created_at: None,
        disclosure: None,
        entry_id: identity.item.clone(),
        entry_type: "fact".to_owned(),
        extensions: std::collections::HashMap::new(),
        modules: std::collections::HashMap::new(),
        owner: None,
        revision: Some(1),
        schema_version: NonZeroU64::new(1).expect("the wire schema version is one"),
        source_anchor: Some(
            serde_json::from_value(json!({
                "schema_version": 1,
                "source_id": &first.document_id,
                "span": { "start": first.byte_start, "end": first.byte_end },
                "extensions": { "mindcore": provenance },
            }))
            .map_err(|_| internal_reject("the knowledge source anchor is not representable"))?,
        ),
        status: "confirmed".to_owned(),
        updated_at: None,
    };
    let written = lifted(mind.knowledge_put(entry, None, &identity.knowledge).await)?;
    Ok(vec![written.entry.entry_id])
}
