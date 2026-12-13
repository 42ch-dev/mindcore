//! The `mindcore-perspective-v2` access and documents legs: their fixed prompts and closed output
//! schemas, the bounded head and tail window one document is read through, the receipt, date and
//! fact anchors resolved in the pinned bytes, the journal checkpoint a resume revalidates, and the
//! settlement of each accepted claim through the existing capture, review and knowledge gates.
//!
//! A document of at most 8,192 bytes arrives whole; a longer one arrives as a head and a tail of at
//! most 4,096 bytes each, cut on lines where that keeps the text and on UTF-8 scalar boundaries
//! where a long paragraph would otherwise be dropped.
//!
//! A decision other than `none` is journaled once per document and run only after at least one
//! quoted receipt occurs exactly once in the pinned document; `none` carries no quote. The module
//! compares no dates and matches no perspective name or alias in text: it checks where a quote is
//! written, and whether the quoted material belongs to the perspective stays the reviewer's
//! question. No provider is called here, so a refused decision leaves the document undecided and
//! the document leg never starts for it. The documents leg rejects every claim of a document
//! without a receipt; a fact or a date quotation is located in the pinned bytes, never trusted from
//! the model, and a cited item must be one this Mind already settled.

use std::num::NonZeroU64;
use std::sync::LazyLock;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use mindcore_sqlite::ingest::{access_checkpoints, checkpoint_access, RunKey};
use mindcore_sqlite::ConnectionHandle;
use spoke_operations::{jcs_sha256_hex, SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::data::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
use spoke_schemas::memory_candidates_review_request::Decision;
use spoke_schemas::KnowledgeEntry;

use super::methodology::{match_reviewer, reviewer_schema, ReviewAction};
use super::IngestChunk;
use crate::mind::{Capture, Mind};

/// The methodology this access leg belongs to.
pub const METHODOLOGY_VERSION: &str = "mindcore-perspective-v2";

/// The most bytes one end of a split access window carries. A document no longer than twice this
/// budget is sent whole in `head`, and `tail` is empty.
pub const ACCESS_WINDOW_BYTES: usize = 4_096;

/// The most receipt quotes one access decision may carry.
pub const MAX_RECEIPT_ANCHORS: usize = 8;

/// The fixed skeleton of the access leg; the run's bound host receives it verbatim.
pub const ACCESS_PROMPT: &str = "Decide whether the perspective may draw facts from one source \
     document. Read document_head and document_tail, which are the document's first and last \
     bytes. Return access as exactly one of: experienced, when the perspective took part in or \
     observed what the document records; learned, when the perspective read the document or was \
     told its content; receipt, when the perspective holds a document issued to or addressed to \
     it; own_record, when the document is the perspective's own record; none, when the document \
     belongs to another's perspective, only mentions the perspective, or is public text without a \
     receipt. A decision other than none carries at least one quotation in anchors: copy each one \
     byte for byte from the document, and make sure it appears exactly once in the whole document. \
     date_quote is the exact quotation of the date the document was written or issued, or null. \
     none carries no anchors and a null date_quote. Never infer access from a name, tag or alias \
     alone, only from what the document itself records. Return no member beyond access, anchors \
     and date_quote.";

/// One perspective as the run fixes it: the definition the profile saved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Perspective {
    pub name: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
}

impl From<&crate::minds::ProfileInput> for Perspective {
    /// Build the payload's perspective from the one saved definition, so the four fields exist in
    /// one place instead of a parallel list here.
    fn from(profile: &crate::minds::ProfileInput) -> Self {
        Self {
            name: profile.name.clone(),
            tags: profile.tags.clone(),
            description: profile.description.clone(),
            aliases: profile.aliases.clone(),
        }
    }
}

/// What the access leg decided about one document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessDecision {
    Experienced,
    Learned,
    Receipt,
    OwnRecord,
    None,
}

/// One quotation located in the pinned document at its exact byte span.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessQuote {
    pub text: String,
    /// The span's first byte, counted from the document's first byte.
    pub byte_start: u64,
    /// One past the span's last byte.
    pub byte_end: u64,
}

/// One validated access decision: the anchors the receipt rests on and the date span an item's
/// `as_of` may be written in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessRecord {
    pub access: AccessDecision,
    /// The receipt quotes, in reply order. Empty exactly for [`AccessDecision::None`].
    pub anchors: Vec<AccessQuote>,
    /// The document's date span, when the reply copied one.
    pub date: Option<AccessQuote>,
}

/// The document's bounded access window: the whole document in `head` when it is at most twice
/// [`ACCESS_WINDOW_BYTES`], otherwise a head and a tail of at most [`ACCESS_WINDOW_BYTES`] each,
/// cut on line boundaries where that keeps the text and on UTF-8 scalar boundaries otherwise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessWindow {
    pub head: String,
    pub tail: String,
}

/// Whether `version` names the methodology this module serves.
pub fn is_supported(version: &str) -> bool {
    version == METHODOLOGY_VERSION
}

/// Output schema handed to the access host; the library validates the reply itself.
pub fn access_schema() -> &'static Value {
    static SCHEMA: LazyLock<Value> = LazyLock::new(|| {
        json!({
            "type": "object",
            "properties": {
                "access": {
                    "type": "string",
                    "enum": ["experienced", "learned", "receipt", "own_record", "none"],
                },
                "anchors": {
                    "type": "array",
                    "maxItems": MAX_RECEIPT_ANCHORS,
                    "items": { "type": "string", "minLength": 1 },
                },
                "date_quote": { "type": ["string", "null"], "minLength": 1 },
            },
            "required": ["access", "anchors", "date_quote"],
            "additionalProperties": false,
        })
    });
    &SCHEMA
}

/// The whole document when it is at most twice [`ACCESS_WINDOW_BYTES`], otherwise its head and
/// tail.
///
/// The head prefers a complete line when that keeps at least half its budget, so a document
/// written as one long paragraph after a short title falls back to the scalar boundary instead of
/// reaching the caller as a bare title. The tail starts at a line start only when one lies within
/// the first half of its budget; a trailing newline after a long paragraph therefore never leaves
/// an empty tail. The two ends never overlap.
pub fn access_window(document: &str) -> AccessWindow {
    if document.len() <= 2 * ACCESS_WINDOW_BYTES {
        return AccessWindow {
            head: document.to_owned(),
            tail: String::new(),
        };
    }
    let head_end = head_end(document);
    AccessWindow {
        head: document[..head_end].to_owned(),
        tail: document[tail_start(document)..].to_owned(),
    }
}

/// The one payload an access call reads: the methodology, the leg, the perspective, the batch's
/// optional note and the document's bounded window, and nothing else.
pub fn access_payload(
    perspective: &Perspective,
    source_note: Option<&str>,
    window: &AccessWindow,
) -> String {
    json!({
        "methodology": METHODOLOGY_VERSION,
        "leg": "access",
        "perspective": perspective,
        "source_note": source_note,
        "document_head": window.head,
        "document_tail": window.tail,
    })
    .to_string()
}

/// Validate one access reply against the pinned document bytes.
///
/// A decision other than `none` needs at least one quote, each of which must occur exactly once in
/// the whole document; a date quote must occur exactly once and must not begin inside a longer
/// number (`1 月` never matches `11 月`). `none` carries no quote. Every located span is returned in
/// document bytes, so the caller never derives an offset from what the model saw.
pub fn validate_access_output(value: &Value, document: &str) -> SpokeResult<AccessRecord> {
    finish(validated(value, document))
}

/// Validate one access reply and journal it on the document's first chunk, once per run.
///
/// The runtime computes the digest over exactly the value it journals; no caller supplies one. An
/// invalid reply refuses before anything is written, so the document stays undecided and the next
/// step asks again. A replay of the same decision answers `Ok` without writing; another valid
/// decision for an already decided document is `IDEMPOTENCY_CONFLICT` from the journal.
pub async fn record_access(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
    document_id: &str,
    digest: &str,
    document: &str,
    reply: &Value,
) -> SpokeResult<AccessRecord> {
    finish(recorded(connection, key, document_id, digest, document, reply).await)
}

/// The journaled decision of one document, revalidated against its pinned bytes.
///
/// `None` means the run has not decided this document and the caller must ask for it; `Some` means
/// a resume reads and revalidates the stored answer instead of paying for the call again. A
/// checkpoint bound to another version, carrying another digest, or no longer resolving in the
/// pinned bytes is a refusal, never empty work.
pub async fn journaled_access(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
    document_id: &str,
    version: u64,
    digest: &str,
    document: &str,
) -> SpokeResult<Option<AccessRecord>> {
    finish(journaled(connection, key, document_id, version, digest, document).await)
}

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
     to read. Return one claims array. family is memory when the perspective learned, observed or \
     received the claim, and knowledge when it is a fact the perspective holds; kind names the \
     claim's sort in two or three words; text restates the claim in one self-contained sentence; \
     as_of is the date the perspective learned or made it, copied byte for byte from document.date_quote \
     or from chunk_text. facts holds at least one quotation, copied byte for byte \
     from chunk_text and occurring exactly once there, and only what the claim states. prior lists \
     the ids of the cited_items the claim rests on, and no other id; it is an empty array when the \
     claim cites none. Never invent an id, a date or a quotation, and never return a member beyond \
     family, kind, text, as_of, facts and prior.";

/// The fixed skeleton of the documents leg's reviewer call. The reviewer decides the extractor's
/// claims and never supplies a fact, a date or a citation of its own.
pub const CLAIM_REVIEW_PROMPT: &str = "Review the claims one extracted source chunk yielded for \
     this perspective. Read document, chunk_text and claims. document.date_quote is the receipt's \
     proven date quotation, or null when the receipt carries none. Return exactly one decision for \
     every claim index, zero through the last index, each index once. accept keeps the claim as \
     extracted. reject refuses it: reason says why the chunk's bytes or the receipt's date do not \
     support it. revise replaces the claim's kind, its text, or both when the chunk supports a \
     truer statement: text is the replacement and must be non-empty. accept and reject carry no \
     replacement. Every decision carries a reason. The facts, the date and the prior citations \
     belong to the extractor: never supply, widen, move or replace one.";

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

#[allow(dead_code)]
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
        "cited_items": cited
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
            .collect::<Vec<_>>(),
    })
    .to_string()
}

/// The one payload the documents leg's reviewer reads: the same document and chunk, and the
/// validated claims with their fact quotations.
pub fn documents_review_payload(
    perspective: &Perspective,
    source_note: Option<&str>,
    path: Option<&str>,
    leg: &DocumentLeg<'_>,
    claims: &[ValidatedFactClaim],
) -> String {
    json!({
        "methodology": METHODOLOGY_VERSION,
        "leg": "documents",
        "perspective": perspective,
        "source_note": source_note,
        "document": document_value(path, leg),
        "chunk_text": chunk_text(leg),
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
#[allow(dead_code)]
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
#[allow(dead_code)]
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
    let found = occurrences(chunk_text, quote);
    let Some(&relative) = found.first() else {
        return Err(refused(format!(
            "claim {index}'s fact does not occur in the chunk"
        )));
    };
    if found.len() > 1 {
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
    for start in occurrences(document, as_of) {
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
fn clip(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[allow(dead_code)]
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
#[allow(dead_code)]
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

#[allow(dead_code)]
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

#[allow(dead_code)]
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

fn decode_role<T: DeserializeOwned>(value: &Value, role: &str) -> Result<T, SpokeReject> {
    T::deserialize(value).map_err(|error| {
        refused(format!(
            "the {role} reply does not match the closed schema: {error}"
        ))
    })
}

/// The access reply as the closed schema declares it: all three members, `date_quote` nullable.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AccessOutput {
    access: AccessDecision,
    anchors: Vec<String>,
    date_quote: DateQuote,
}

/// A required `date_quote` member that may still be JSON null. A missing member is refused, so the
/// reply always carries the closed schema's three members.
#[derive(Debug)]
struct DateQuote(Option<String>);

impl<'de> Deserialize<'de> for DateQuote {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct DateQuoteVisitor;

        impl<'de> serde::de::Visitor<'de> for DateQuoteVisitor {
            type Value = DateQuote;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a date quotation or null")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(DateQuote(Some(value.to_owned())))
            }

            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(DateQuote(Some(value)))
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(DateQuote(None))
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(DateQuote(None))
            }

            fn visit_some<D2: serde::Deserializer<'de>>(
                self,
                deserializer: D2,
            ) -> Result<Self::Value, D2::Error> {
                DateQuote::deserialize(deserializer)
            }
        }

        // A self-describing reply calls `visit_unit` for null; the missing-field deserializer calls
        // `deserialize_any`, which refuses, so presence is enforced by the decoder itself.
        deserializer.deserialize_any(DateQuoteVisitor)
    }
}

fn validated(value: &Value, document: &str) -> Result<AccessRecord, SpokeReject> {
    let output: AccessOutput = decode(value)?;
    if output.anchors.len() > MAX_RECEIPT_ANCHORS {
        return Err(refused(format!(
            "an access decision carries at most {MAX_RECEIPT_ANCHORS} receipt quotes"
        )));
    }
    if output.access == AccessDecision::None {
        if !output.anchors.is_empty() {
            return Err(refused("a none access decision carries no receipt quote"));
        }
        if output.date_quote.0.is_some() {
            return Err(refused("a none access decision carries no date quote"));
        }
        return Ok(AccessRecord {
            access: AccessDecision::None,
            anchors: Vec::new(),
            date: None,
        });
    }
    if output.anchors.is_empty() {
        return Err(refused(
            "an access decision other than none needs at least one receipt quote",
        ));
    }
    let mut anchors = Vec::with_capacity(output.anchors.len());
    for quote in &output.anchors {
        anchors.push(locate(document, quote, "receipt quote")?);
    }
    let date = match output.date_quote.0.as_deref() {
        Some(quote) => Some(locate_date(document, quote)?),
        None => None,
    };
    Ok(AccessRecord {
        access: output.access,
        anchors,
        date,
    })
}

async fn recorded(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
    document_id: &str,
    digest: &str,
    document: &str,
    reply: &Value,
) -> Result<AccessRecord, SpokeReject> {
    pinned(document, digest)?;
    let record = validated(reply, document)?;
    let value = access_reply(&record);
    let output = serde_json::to_string(&value)
        .map_err(|_| internal_reject("the access decision is not representable"))?;
    let output_digest = lifted(jcs_sha256_hex(&value))?;
    lifted(checkpoint_access(connection, key, document_id, &output, &output_digest).await)?;
    Ok(record)
}

async fn journaled(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
    document_id: &str,
    version: u64,
    digest: &str,
    document: &str,
) -> Result<Option<AccessRecord>, SpokeReject> {
    pinned(document, digest)?;
    let checkpoints = lifted(access_checkpoints(connection, key).await)?;
    let Some(checkpoint) = checkpoints
        .into_iter()
        .find(|checkpoint| checkpoint.document_id == document_id)
    else {
        return Ok(None);
    };
    if checkpoint.version != version {
        return Err(internal_reject(format!(
            "the journaled access decision for {document_id} is bound to version {}",
            checkpoint.version
        )));
    }
    let value: Value = serde_json::from_str(&checkpoint.output)
        .map_err(|_| internal_reject("the journaled access decision is not JSON"))?;
    if lifted(jcs_sha256_hex(&value))? != checkpoint.digest {
        return Err(internal_reject(
            "the journaled access decision does not match its digest",
        ));
    }
    validated(&value, document)
        .map_err(|_| {
            internal_reject("the journaled access decision no longer resolves in the pinned bytes")
        })
        .map(Some)
}

/// The exact value the journal holds: the validator's normalized reply, never the raw model text.
fn access_reply(record: &AccessRecord) -> Value {
    json!({
        "access": record.access,
        "anchors": record
            .anchors
            .iter()
            .map(|anchor| anchor.text.as_str())
            .collect::<Vec<_>>(),
        "date_quote": record.date.as_ref().map(|date| date.text.as_str()),
    })
}

/// The pinned bytes are writable only if they are the document version the manifest names.
fn pinned(document: &str, digest: &str) -> Result<(), SpokeReject> {
    if blake3::hash(document.as_bytes()).to_hex().as_str() != digest {
        return Err(refused(
            "the bytes handed in are not the pinned document version",
        ));
    }
    Ok(())
}

/// Every byte offset `needle` occurs at, including overlapping occurrences.
///
/// `str::match_indices` yields disjoint matches only, so `白白` inside `白白白` would look like one
/// occurrence. The byte windows count it twice; a valid UTF-8 needle can only match on a
/// character boundary because its first byte is never a continuation byte.
fn occurrences(haystack: &str, needle: &str) -> Vec<usize> {
    if needle.is_empty() {
        return Vec::new();
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .enumerate()
        .filter_map(|(offset, window)| (window == needle.as_bytes()).then_some(offset))
        .collect()
}

/// Whether an occurrence at `start` is only part of a longer number, at either edge.
fn numeric_edge(document: &str, start: usize, quote: &str) -> bool {
    let end = start + quote.len();
    let starts_with_digit = quote
        .as_bytes()
        .first()
        .is_some_and(|byte| byte.is_ascii_digit());
    let ends_with_digit = quote
        .as_bytes()
        .last()
        .is_some_and(|byte| byte.is_ascii_digit());
    let preceded_by_digit = document[..start]
        .chars()
        .next_back()
        .is_some_and(|previous| previous.is_ascii_digit());
    let followed_by_digit = document[end..]
        .chars()
        .next()
        .is_some_and(|next| next.is_ascii_digit());
    (starts_with_digit && preceded_by_digit) || (ends_with_digit && followed_by_digit)
}

fn locate(document: &str, quote: &str, what: &str) -> Result<AccessQuote, SpokeReject> {
    if quote.is_empty() {
        return Err(refused(format!("the access {what} is empty")));
    }
    let found = occurrences(document, quote);
    let Some(&start) = found.first() else {
        return Err(refused(format!(
            "the access {what} does not occur in the document"
        )));
    };
    if found.len() > 1 {
        return Err(refused(format!(
            "the access {what} occurs more than once in the document"
        )));
    }
    Ok(AccessQuote {
        text: quote.to_owned(),
        byte_start: start as u64,
        byte_end: (start + quote.len()) as u64,
    })
}

/// Resolve the date quotation, refusing one that is only part of a longer number.
fn locate_date(document: &str, quote: &str) -> Result<AccessQuote, SpokeReject> {
    let found = locate(document, quote, "date quote")?;
    if numeric_edge(document, found.byte_start as usize, quote) {
        return Err(refused("the access date quote is part of a longer number"));
    }
    Ok(found)
}

fn decode<T: DeserializeOwned>(value: &Value) -> Result<T, SpokeReject> {
    T::deserialize(value).map_err(|error| {
        refused(format!(
            "the access reply does not match the closed schema: {error}"
        ))
    })
}

/// Where the head ends: the last complete line that keeps at least half the budget, otherwise the
/// scalar boundary, so a short title followed by one long paragraph still carries the paragraph.
fn head_end(document: &str) -> usize {
    let bound = floor_char_boundary(document, ACCESS_WINDOW_BYTES);
    match document[..bound].rfind('\n') {
        Some(newline) if newline + 1 >= bound / 2 => newline + 1,
        _ => bound,
    }
}

/// Where the tail starts: the first line start within the first half of its budget, otherwise the
/// scalar boundary. Either way the tail is non-empty, so a trailing newline cannot erase it.
fn tail_start(document: &str) -> usize {
    let lower = document.len() - ACCESS_WINDOW_BYTES;
    let search = lower + ACCESS_WINDOW_BYTES / 2;
    match document.as_bytes()[lower..search]
        .iter()
        .position(|byte| *byte == b'\n')
    {
        Some(offset) => lower + offset + 1,
        None => ceil_char_boundary(document, lower),
    }
}

fn floor_char_boundary(document: &str, mut at: usize) -> usize {
    at = at.min(document.len());
    while at > 0 && !document.is_char_boundary(at) {
        at -= 1;
    }
    at
}

fn ceil_char_boundary(document: &str, mut at: usize) -> usize {
    at = at.min(document.len());
    while at < document.len() && !document.is_char_boundary(at) {
        at += 1;
    }
    at
}

fn lifted<T>(outcome: SpokeResult<T>) -> Result<T, SpokeReject> {
    match outcome {
        SpokeResult::Ok(value) => Ok(value),
        SpokeResult::Reject(reject) => Err(reject),
    }
}

fn refused(message: impl Into<String>) -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::InvalidInput,
        message: message.into(),
        details: None,
    }
}

fn internal_reject(message: impl Into<String>) -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: message.into(),
        details: None,
    }
}

fn finish<T>(outcome: Result<T, SpokeReject>) -> SpokeResult<T> {
    match outcome {
        Ok(value) => SpokeResult::Ok(value),
        Err(reject) => SpokeResult::Reject(reject),
    }
}

/// Documents-leg tests that need the internal admitted-evidence and settlement seams: a validator
/// over an in-memory slice is not an authority boundary, so those entry points stay crate-private
/// and their tests live here rather than in the public integration suite.
#[cfg(test)]
mod documents_tests {
    use super::*;
    use crate::minds::{self, CreateMind};
    use mindcore_base::boundary::CallerId;
    use mindcore_sqlite::MindStore;
    use tempfile::TempDir;

    const DOCUMENT: &str =
        "# 观测记录 · 10 月 20 日\n\n观测：华山松结实良好。\n备忘：补给船 11 月 28 日到站。\n";
    const OWNER: &str = "caller_documents";
    const SUBJECT: &str = "subj_documents";

    fn passage(document: &str, text: &str) -> AccessQuote {
        let start = document.find(text).expect("the passage is in the document");
        AccessQuote {
            text: text.to_owned(),
            byte_start: start as u64,
            byte_end: (start + text.len()) as u64,
        }
    }

    fn whole_chunk(document: &str) -> IngestChunk {
        IngestChunk {
            chunk_id: "chunk.documents".to_owned(),
            document_id: "spec.alpha".to_owned(),
            version: 1,
            ordinal: 0,
            start: 0,
            end: document.len() as u64,
            digest: blake3::hash(document.as_bytes()).to_hex().to_string(),
            state: "declared".to_owned(),
            extractor_digest: None,
            reviewer_digest: None,
            reason: None,
        }
    }

    fn access(document: &str) -> AccessRecord {
        AccessRecord {
            access: AccessDecision::Experienced,
            anchors: vec![passage(document, "观测：华山松结实良好。")],
            date: Some(passage(document, "观测记录 · 10 月 20 日")),
        }
    }

    fn fact(document: &str, text: &str) -> EvidenceRef {
        let quote = passage(document, text);
        EvidenceRef {
            document_id: "spec.alpha".to_owned(),
            version: 1,
            byte_start: quote.byte_start,
            byte_end: quote.byte_end,
            digest: blake3::hash(document.as_bytes()).to_hex().to_string(),
        }
    }

    fn document_leg<'a>(
        document: &'a str,
        digest: &'a str,
        chunk: &'a IngestChunk,
        access: &'a AccessRecord,
    ) -> DocumentLeg<'a> {
        DocumentLeg {
            document: pin(document, digest),
            chunk,
            access,
        }
    }

    fn pin<'a>(document: &'a str, digest: &'a str) -> PinnedDocument<'a> {
        PinnedDocument {
            document_id: "spec.alpha",
            version: 1,
            digest,
            bytes: document,
        }
    }

    async fn mind() -> (TempDir, MindStore, Mind) {
        let dir = TempDir::new().expect("a temporary root");
        let store = MindStore::open(&dir.path().join("minds.db"))
            .await
            .expect("the store opens");
        let created = match minds::create(
            &store,
            &CreateMind {
                mind_id: None,
                display_name: Some("Documents".to_owned()),
                owner: CallerId::new(OWNER),
            },
        )
        .await
        {
            SpokeResult::Ok(created) => created,
            SpokeResult::Reject(reject) => panic!("the Mind is created: {reject:?}"),
        };
        let adapter = mindcore_spoke::MemoryAdapter::new(false);
        let caller: spoke_schemas::Principal = serde_json::from_value(json!({
            "principal_id": OWNER,
            "extensions": {},
        }))
        .expect("the test principal");
        let mut lease = store.connection().acquire().await.expect("conn");
        let mut tx = lease.transaction().await.expect("begin the subject write");
        let staged = adapter
            .ensure_subject(
                &mut tx,
                &caller,
                json!({ "space_id": created.id.as_str(), "subject_id": SUBJECT }),
            )
            .await;
        assert!(staged.is_ok(), "the subject registers: {staged:?}");
        tx.commit().await.expect("commit the subject");
        drop(lease);
        let mind = match Mind::open(&store, &CallerId::new(OWNER), &created.id).await {
            SpokeResult::Ok(mind) => mind,
            SpokeResult::Reject(reject) => panic!("the Mind opens: {reject:?}"),
        }
        .with_journal_publisher(crate::journal_dir(dir.path()));
        (dir, store, mind)
    }

    fn accepted(claims: &[ValidatedFactClaim]) -> Vec<ReviewedFactClaim> {
        let decisions: Vec<Value> = (0..claims.len())
            .map(|index| json!({ "index": index, "action": "accept", "reason": "the bytes support it" }))
            .collect();
        match validate_claim_review(&json!({ "decisions": decisions }), claims) {
            SpokeResult::Ok(reviewed) => reviewed,
            SpokeResult::Reject(reject) => panic!("the review validates: {reject:?}"),
        }
    }

    #[test]
    fn admitted_evidence_is_cut_from_the_pins_and_an_unsettled_prior_is_refused() {
        let document = DOCUMENT;
        let digest = blake3::hash(document.as_bytes()).to_hex().to_string();
        let chunk = whole_chunk(document);
        let access = access(document);
        let leg = document_leg(document, &digest, &chunk, &access);
        let pins = [pin(document, &digest)];
        let facts = [fact(document, "备忘：补给船 11 月 28 日到站。")];

        let admitted = match AdmittedItem::admit(
            "ke_cited",
            ItemFamily::Knowledge,
            "补给船 11 月 28 日到站。",
            "11 月 28 日",
            &facts,
            &pins,
        ) {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => panic!("the admitted item builds: {reject:?}"),
        };
        assert_eq!(
            admitted.fact_texts(),
            ["备忘：补给船 11 月 28 日到站。".to_owned()]
        );
        assert_eq!(admitted.facts()[0].document_id, "spec.alpha");
        assert_eq!(admitted.facts()[0].version, 1);

        // A claim citing the admitted item keeps its references untouched.
        let reply = json!({ "claims": [{
            "family": "memory",
            "kind": "observation",
            "text": "补给船在封冻前到站。",
            "as_of": "10 月 20 日",
            "facts": ["观测：华山松结实良好。"],
            "prior": ["ke_cited"],
        }] });
        let claims = match validate_claim_output(&reply, &leg, std::slice::from_ref(&admitted)) {
            SpokeResult::Ok(claims) => claims,
            SpokeResult::Reject(reject) => panic!("the claim validates: {reject:?}"),
        };
        assert_eq!(claims[0].prior(), ["ke_cited"]);

        // An id this Mind has not settled (pending and foreign alike) is refused.
        let unsettled = json!({ "claims": [{
            "family": "memory",
            "kind": "observation",
            "text": "一条声称",
            "as_of": "10 月 20 日",
            "facts": ["观测：华山松结实良好。"],
            "prior": ["ke_pending"],
        }] });
        let reject = match validate_claim_output(&unsettled, &leg, &[]) {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("an unsettled prior is refused"),
        };
        assert!(
            reject.message.contains("has not settled"),
            "{}",
            reject.message
        );

        // A fact that does not resolve in the pin refuses before any passage is rendered.
        let mut wrong = facts[0].clone();
        wrong.digest = "0".repeat(64);
        assert!(matches!(
            AdmittedItem::admit(
                "ke_bad",
                ItemFamily::Knowledge,
                "x",
                "11 月 28 日",
                &[wrong],
                &pins,
            ),
            SpokeResult::Reject(_)
        ));
        let mut outside = facts[0].clone();
        outside.byte_end = document.len() as u64 + 1;
        assert!(matches!(
            AdmittedItem::admit(
                "ke_outside",
                ItemFamily::Knowledge,
                "x",
                "11 月 28 日",
                &[outside],
                &pins,
            ),
            SpokeResult::Reject(_)
        ));
    }

    #[test]
    fn the_payload_renders_the_date_quote_and_bounds_the_cited_items() {
        let document = DOCUMENT;
        let digest = blake3::hash(document.as_bytes()).to_hex().to_string();
        let chunk = whole_chunk(document);
        let access = access(document);
        let leg = document_leg(document, &digest, &chunk, &access);
        let pins = [pin(document, &digest)];
        let facts = [fact(document, "备忘：补给船 11 月 28 日到站。")];
        let cited: Vec<AdmittedItem> = (0..MAX_CITED_ITEMS + 1)
            .map(|index| {
                match AdmittedItem::admit(
                    &format!("ke_{index}"),
                    ItemFamily::Memory,
                    "补给船 11 月 28 日到站。",
                    "11 月 28 日",
                    &facts,
                    &pins,
                ) {
                    SpokeResult::Ok(admitted) => admitted,
                    SpokeResult::Reject(reject) => panic!("the admitted item builds: {reject:?}"),
                }
            })
            .collect();
        let perspective = Perspective {
            name: "白湖科考站".to_owned(),
            tags: Vec::new(),
            description: None,
            aliases: Vec::new(),
        };
        let payload: Value =
            serde_json::from_str(&documents_payload(&perspective, None, None, &leg, &cited))
                .expect("the payload is JSON");
        assert_eq!(payload["document"]["date_quote"], "观测记录 · 10 月 20 日");
        assert_eq!(
            payload["cited_items"]
                .as_array()
                .expect("cited items")
                .len(),
            MAX_CITED_ITEMS
        );
        assert_eq!(
            payload["cited_items"][0]["facts"],
            json!(["备忘：补给船 11 月 28 日到站。"])
        );

        // A receipt without a date renders null, and a fact passage over 240 bytes clips on a
        // character boundary.
        let without_date = AccessRecord {
            access: AccessDecision::Experienced,
            anchors: access.anchors.clone(),
            date: None,
        };
        let leg = document_leg(document, &digest, &chunk, &without_date);
        let payload: Value =
            serde_json::from_str(&documents_payload(&perspective, None, None, &leg, &[]))
                .expect("the payload is JSON");
        assert!(payload["document"]["date_quote"].is_null());

        let long = format!("# 记录 · 10 月 20 日\n\n{}", "长".repeat(100));
        let long_digest = blake3::hash(long.as_bytes()).to_hex().to_string();
        let long_chunk = whole_chunk(&long);
        let long_access = AccessRecord {
            access: AccessDecision::Experienced,
            anchors: vec![passage(&long, "长")],
            date: Some(passage(&long, "记录 · 10 月 20 日")),
        };
        let long_pins = [pin(&long, &long_digest)];
        let long_facts = [fact(&long, &"长".repeat(100))];
        let admitted = match AdmittedItem::admit(
            "ke_long",
            ItemFamily::Memory,
            "一条长记录",
            "10 月 20 日",
            &long_facts,
            &long_pins,
        ) {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => panic!("the admitted item builds: {reject:?}"),
        };
        let leg = document_leg(&long, &long_digest, &long_chunk, &long_access);
        let payload: Value = serde_json::from_str(&documents_payload(
            &perspective,
            None,
            None,
            &leg,
            std::slice::from_ref(&admitted),
        ))
        .expect("the payload is JSON");
        let text = payload["cited_items"][0]["facts"][0]
            .as_str()
            .expect("a fact text");
        assert!(text.len() <= MAX_FACT_TEXT_BYTES, "{}", text.len());
        assert!(text.is_char_boundary(text.len()));
        assert!("长".repeat(100).starts_with(text));
    }

    #[tokio::test]
    async fn settlement_writes_both_families_and_replays() {
        let (_dir, store, mind) = mind().await;
        let document = DOCUMENT;
        let digest = blake3::hash(document.as_bytes()).to_hex().to_string();
        let chunk = whole_chunk(document);
        let access = access(document);
        let leg = document_leg(document, &digest, &chunk, &access);
        let claims = match validate_claim_output(
            &json!({ "claims": [
                {
                    "family": "memory",
                    "kind": "observation",
                    "text": "北坡的华山松结实良好。",
                    "as_of": "10 月 20 日",
                    "facts": ["观测：华山松结实良好。"],
                    "prior": [],
                },
                {
                    "family": "knowledge",
                    "kind": "condition",
                    "text": "补给船 11 月 28 日到站。",
                    "as_of": "11 月 28 日",
                    "facts": ["备忘：补给船 11 月 28 日到站。"],
                    "prior": [],
                }
            ] }),
            &leg,
            &[],
        ) {
            SpokeResult::Ok(claims) => claims,
            SpokeResult::Reject(reject) => panic!("the claims validate: {reject:?}"),
        };
        let reviewed = accepted(&claims);
        let key = RunKey {
            space_id: mind.row().id.as_str(),
            requester: OWNER,
            run_id: "run_documents",
        };
        let settled = match settle_claims(&mind, key, SUBJECT, &leg, &reviewed).await {
            SpokeResult::Ok(settled) => settled,
            SpokeResult::Reject(reject) => panic!("the claims settle: {reject:?}"),
        };
        assert_eq!(settled.len(), 2);
        assert_eq!(settled[0].family, ItemFamily::Memory);
        assert_eq!(settled[1].family, ItemFamily::Knowledge);

        let provenance: String =
            sqlx::query_scalar("SELECT provenance_json FROM memory_records WHERE record_id = ?")
                .bind(&settled[0].item_id)
                .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
                .await
                .expect("the memory record's provenance");
        let provenance: Value = serde_json::from_str(&provenance).expect("the provenance is JSON");
        let span = &provenance["anchors"][0]["extensions"]["mindcore"]["quote_span"];
        assert_eq!(span["facts"][0]["documentId"], "spec.alpha");
        assert_eq!(span["facts"][0]["version"], 1);
        assert_eq!(span["as_of"], "10 月 20 日");
        let (start, end) = (
            span["facts"][0]["byteStart"].as_u64().expect("a start"),
            span["facts"][0]["byteEnd"].as_u64().expect("an end"),
        );
        assert_eq!(
            (start as usize, end as usize),
            (
                passage(document, "观测：华山松结实良好。").byte_start as usize,
                passage(document, "观测：华山松结实良好。").byte_end as usize,
            )
        );

        let entry = match mind.knowledge_get(&settled[1].item_id, None).await {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject) => panic!("the entry reads: {reject:?}"),
        };
        assert_eq!(
            entry.body.summary.as_deref(),
            Some("补给船 11 月 28 日到站。")
        );
        let anchor = serde_json::to_value(entry.source_anchor.expect("the entry's anchor"))
            .expect("the anchor is JSON");
        assert_eq!(anchor["source_id"], "spec.alpha");
        assert_eq!(
            anchor["extensions"]["mindcore"]["quote_span"]["as_of"],
            "11 月 28 日"
        );

        // A replay writes nothing new.
        let replayed = match settle_claims(&mind, key, SUBJECT, &leg, &reviewed).await {
            SpokeResult::Ok(replayed) => replayed,
            SpokeResult::Reject(reject) => panic!("the replay settles: {reject:?}"),
        };
        assert_eq!(
            replayed
                .iter()
                .map(|item| item.item_id.clone())
                .collect::<Vec<_>>(),
            settled
                .iter()
                .map(|item| item.item_id.clone())
                .collect::<Vec<_>>()
        );
        let records: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_records")
            .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
            .await
            .expect("the record count");
        assert_eq!(records, 1);
        assert_eq!(
            match mind.knowledge_get(&settled[1].item_id, None).await {
                SpokeResult::Ok(entry) => entry.revision,
                SpokeResult::Reject(reject) => panic!("the entry reads: {reject:?}"),
            },
            Some(1)
        );
    }
}
