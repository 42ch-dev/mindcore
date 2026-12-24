//! The built-in `mindcore-source-memory-v1` methodology: its fixed prompts, closed output schemas
//! and the source-bound validation both production roles answer to.
//!
//! The module owns no storage and makes no provider call: it turns one role reply into typed
//! claims or decisions whose every anchor resolves to an exact subrange of one admitted chunk. A
//! reply that names another chunk, a span outside it, a span the pinned bytes do not carry, a
//! member the schema does not declare or a replacement anchor is refused here, before any proposal
//! exists. Structural bounding is not semantic truth: whether the bytes support a claim stays the
//! reviewer's judgement.

use std::sync::LazyLock;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use mindcore_spi::{CognitiveTaskKind, StructuredReasonRequest};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};

use super::{IngestChunk, CHUNK_VERSION};

/// The one built-in methodology this runtime serves.
pub const METHODOLOGY_VERSION: &str = "mindcore-source-memory-v1";

/// The prompt generation of [`METHODOLOGY_VERSION`]. A changed skeleton or schema bumps it once a
/// run has recorded this generation; no run can have recorded one before the orchestration exists.
pub const PROMPT_VERSION: u64 = 1;

/// The most claims one chunk may yield in a single extractor reply.
pub const MAX_CLAIMS_PER_CHUNK: usize = 32;

/// Fixed skeleton of the extractor leg; the run's bound extractor reasoner receives it verbatim.
pub const EXTRACTOR_PROMPT: &str = "Extract the durable claims one source chunk makes for its \
     subject. Return one claims array holding only claims the chunk itself states. kind names the \
     claim's sort in two or three words. content.text restates the claim in one self-contained \
     sentence. anchor names where the chunk states it: chunk_id is the supplied chunk id and \
     byte_start and byte_end are a half-open byte range of the whole document, counted from the \
     document's first byte and never from the chunk's first byte, with byte_start before byte_end \
     and both inside the chunk's own span. Never widen a span to cover material \
     the claim does not state, never merge two claims into one span, and return at most \
     thirty-two claims. Ids, spans and requests are fixed outside this reply: never invent a \
     chunk id or a span outside the supplied chunk.";

/// Fixed skeleton of the reviewer leg.
pub const REVIEWER_PROMPT: &str = "Review the claims one extracted source chunk yielded for its \
     subject. Return exactly one decision for every claim index, zero through the last index, each \
     index once. accept keeps the claim as extracted. reject refuses it: reason says why the \
     chunk's bytes do not support it. revise replaces the claim's kind, its text, or both when the \
     chunk supports a truer statement: content.text is the replacement and must be non-empty. \
     accept and reject carry no replacement. Every decision carries a reason. The anchor belongs \
     to the extractor: never supply, widen or move one, and never decide a claim from another \
     chunk.";

/// The methodology every run records in its manifest and report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Methodology {
    pub methodology_version: String,
    pub prompt_version: u64,
    pub chunk_version: String,
}

/// The built-in methodology descriptor a run records.
pub fn methodology() -> Methodology {
    Methodology {
        methodology_version: METHODOLOGY_VERSION.to_owned(),
        prompt_version: PROMPT_VERSION,
        chunk_version: CHUNK_VERSION.to_owned(),
    }
}

/// Whether `version` names the methodology this runtime serves.
pub fn is_supported(version: &str) -> bool {
    version == METHODOLOGY_VERSION
}

/// Output schema handed to the extractor reasoner. The workflow validates the reply and every
/// anchor itself; the schema only describes the closed shape.
pub fn extractor_schema() -> &'static Value {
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
                            "kind": { "type": "string", "minLength": 1 },
                            "content": {
                                "type": "object",
                                "properties": { "text": { "type": "string", "minLength": 1 } },
                                "required": ["text"],
                                "additionalProperties": false,
                            },
                            "anchor": {
                                "type": "object",
                                "properties": {
                                    "chunk_id": { "type": "string", "minLength": 1 },
                                    "byte_start": {
                                        "type": "integer",
                                        "minimum": 0,
                                        "description": "Document-absolute byte offset of the span's first byte.",
                                    },
                                    "byte_end": {
                                        "type": "integer",
                                        "minimum": 0,
                                        "description": "Document-absolute byte offset one past the span's last byte.",
                                    },
                                },
                                "required": ["chunk_id", "byte_start", "byte_end"],
                                "additionalProperties": false,
                            },
                        },
                        "required": ["kind", "content", "anchor"],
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

/// Output schema handed to the reviewer reasoner: one decision per claim, and no anchor member
/// anywhere, so the reviewer cannot supply or move the source of a claim.
///
/// Strict structured-output providers require every declared object property in `required` and
/// reject `oneOf`/`const`; the one closed decision object therefore uses an `enum` action and
/// nullable `kind`/`content` members. `match_reviewer` still enforces the per-action rules.
pub fn reviewer_schema() -> &'static Value {
    reviewer_schema_for(true)
}

/// The reviewer schema for one leg. `kind_allowed` also decides whether a revise may replace a
/// claim's kind; the judgments role has no kind and uses the closed variant without it.
pub(crate) fn reviewer_schema_for(kind_allowed: bool) -> &'static Value {
    static WITH_KIND: LazyLock<Value> = LazyLock::new(|| reviewer_schema_value(true));
    static WITHOUT_KIND: LazyLock<Value> = LazyLock::new(|| reviewer_schema_value(false));
    if kind_allowed {
        &WITH_KIND
    } else {
        &WITHOUT_KIND
    }
}

fn reviewer_schema_value(kind_allowed: bool) -> Value {
    let mut properties = serde_json::Map::new();
    properties.insert(
        "index".to_owned(),
        json!({ "type": "integer", "minimum": 0 }),
    );
    properties.insert(
        "action".to_owned(),
        json!({ "type": "string", "enum": ["accept", "reject", "revise"] }),
    );
    properties.insert(
        "reason".to_owned(),
        json!({ "type": "string", "minLength": 1 }),
    );
    let mut required = vec!["index", "action", "reason"];
    if kind_allowed {
        properties.insert(
            "kind".to_owned(),
            json!({ "type": ["string", "null"], "minLength": 1 }),
        );
        required.push("kind");
    }
    properties.insert(
        "content".to_owned(),
        json!({
            "type": ["object", "null"],
            "properties": { "text": { "type": "string", "minLength": 1 } },
            "required": ["text"],
            "additionalProperties": false,
        }),
    );
    required.push("content");
    json!({
        "type": "object",
        "properties": {
            "decisions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": properties,
                    "required": required,
                    "additionalProperties": false,
                },
            },
        },
        "required": ["decisions"],
        "additionalProperties": false,
    })
}

/// The extractor's one request shape over an already-authorized chunk payload.
pub fn extract_request(payload: &str) -> StructuredReasonRequest<'_> {
    StructuredReasonRequest {
        task_kind: CognitiveTaskKind::IngestExtract,
        system_prompt: EXTRACTOR_PROMPT,
        user_payload: payload,
        output_schema: extractor_schema(),
    }
}

/// The reviewer's one request shape over an already-authorized chunk payload.
pub fn review_request(payload: &str) -> StructuredReasonRequest<'_> {
    StructuredReasonRequest {
        task_kind: CognitiveTaskKind::IngestReview,
        system_prompt: REVIEWER_PROMPT,
        user_payload: payload,
        output_schema: reviewer_schema(),
    }
}

/// The source an anchor resolved to: the admitted chunk, the anchor's absolute byte span in the
/// pinned version and the BLAKE3 of exactly those bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatedAnchor {
    pub document_id: String,
    pub version: u64,
    pub chunk_id: String,
    pub byte_start: u64,
    pub byte_end: u64,
    /// Lowercase BLAKE3 of the anchor's exact bytes.
    pub digest: String,
}

/// One extractor claim whose anchor resolved inside the supplied chunk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatedClaim {
    /// The claim's position in the reply: the index a reviewer decision names.
    pub index: u32,
    pub kind: String,
    pub text: String,
    pub anchor: ValidatedAnchor,
}

/// What the reviewer decided about one claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewAction {
    Accept,
    Reject,
    Revise,
}

/// One reviewed claim: the extractor's claim and anchor, unchanged, plus the decision's outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedClaim {
    pub claim: ValidatedClaim,
    pub action: ReviewAction,
    /// The replacement kind for a revise; the extractor's kind otherwise.
    pub kind: String,
    /// The replacement text for a revise; the extractor's text otherwise.
    pub text: String,
    pub reason: String,
}

/// The extractor reply, before any anchor is resolved.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExtractorOutput {
    claims: Vec<Claim>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    kind: String,
    content: ClaimContent,
    anchor: ClaimAnchor,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimContent {
    text: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimAnchor {
    chunk_id: String,
    byte_start: u64,
    byte_end: u64,
}

/// The reviewer reply, before it is matched against the chunk's claims.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewerOutput {
    decisions: Vec<ReviewDecision>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewDecision {
    index: u32,
    action: ReviewAction,
    /// Omitted or explicit `null` both mean no replacement; `match_reviewer` refuses a non-null
    /// replacement on an accept or reject.
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    content: Option<ClaimContent>,
    reason: String,
}

/// The judgment reviewer's closed shape: it declares no `kind` member at all, so the decoder
/// refuses a reply that carries one instead of silently accepting the default.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewerOutputWithoutKind {
    decisions: Vec<ReviewDecisionWithoutKind>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewDecisionWithoutKind {
    index: u32,
    action: ReviewAction,
    /// Omitted or explicit `null` both mean no replacement; `match_reviewer` refuses a non-null
    /// replacement on an accept or reject.
    #[serde(default)]
    content: Option<ClaimContent>,
    reason: String,
}

/// One decoded decision, whatever decoder shape the role declared.
#[derive(Debug)]
struct MatchedDecision {
    index: u32,
    action: ReviewAction,
    kind: Option<String>,
    content: Option<ClaimContent>,
    reason: String,
}

/// Validate one extractor reply against the exact admitted chunk it was prompted with.
///
/// Every claim must anchor inside `chunk` in document-absolute bytes, every span must fall on
/// `document`'s UTF-8 boundaries and the chunk's own digest must still match the bytes handed in, so
/// a reply cannot be validated against bytes other than the journaled ones. Claims keep their reply
/// order, and each one's index is that position — the only index a reviewer decision may name.
pub fn validate_extractor_output(
    value: &Value,
    chunk: &IngestChunk,
    document: &str,
) -> SpokeResult<Vec<ValidatedClaim>> {
    finish(extracted(value, chunk, document))
}

fn extracted(
    value: &Value,
    chunk: &IngestChunk,
    document: &str,
) -> Result<Vec<ValidatedClaim>, SpokeReject> {
    let ExtractorOutput { claims } = decode(value, "extractor")?;
    if claims.len() > MAX_CLAIMS_PER_CHUNK {
        return Err(refused(format!(
            "the extractor returned {} claims for one chunk, more than the {MAX_CLAIMS_PER_CHUNK} the methodology admits",
            claims.len()
        )));
    }
    prove_chunk(chunk, document)?;
    let mut validated = Vec::with_capacity(claims.len());
    for (position, claim) in claims.into_iter().enumerate() {
        let index = position as u32;
        if claim.kind.trim().is_empty() {
            return Err(refused(format!("claim {index} carries no kind")));
        }
        if claim.content.text.trim().is_empty() {
            return Err(refused(format!("claim {index} carries no text")));
        }
        let anchor = resolve_anchor(&claim.anchor, chunk, document)?;
        validated.push(ValidatedClaim {
            index,
            kind: claim.kind,
            text: claim.content.text,
            anchor,
        });
    }
    Ok(validated)
}

/// Validate one reviewer reply against the exact claims the extractor produced for its chunk.
///
/// The reply must decide every claim index exactly once. Each reviewed claim carries the
/// extractor's claim and anchor unchanged, so no decision can move a claim to another chunk or
/// another span; a revise may replace only the kind and the text.
pub fn validate_reviewer_output(
    value: &Value,
    claims: &[ValidatedClaim],
) -> SpokeResult<Vec<ReviewedClaim>> {
    finish(reviewed(value, claims))
}

/// One reviewer decision resolved against the claim it names, before the claim is rebuilt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReviewOutcome {
    pub action: ReviewAction,
    /// The replacement kind for a revise; the extractor's kind otherwise.
    pub kind: String,
    /// The replacement text for a revise; the extractor's text otherwise.
    pub text: String,
    pub reason: String,
}

/// Match one reviewer reply against `count` claims, whatever leg they belong to.
///
/// Every claim index is decided exactly once and carries a reason; accept and reject carry no
/// replacement, and a revise needs a non-empty text with an optional non-empty kind when the role
/// allows one. `kind_allowed` selects the decoder and schema variant: the judgments role has no
/// kind, so a reply carrying one is refused as schema-invalid. `kind_of` and `text_of` return the
/// extractor's values a decision keeps or replaces, so the legs share one matcher.
pub(crate) fn match_reviewer<'a, K, T>(
    value: &Value,
    count: usize,
    kind_allowed: bool,
    kind_of: K,
    text_of: T,
) -> Result<Vec<ReviewOutcome>, SpokeReject>
where
    K: Fn(usize) -> &'a str,
    T: Fn(usize) -> &'a str,
{
    let decisions: Vec<MatchedDecision> = if kind_allowed {
        let ReviewerOutput { decisions } = decode(value, "reviewer")?;
        decisions
            .into_iter()
            .map(|decision| MatchedDecision {
                index: decision.index,
                action: decision.action,
                kind: decision.kind,
                content: decision.content,
                reason: decision.reason,
            })
            .collect()
    } else {
        let ReviewerOutputWithoutKind { decisions } = decode(value, "reviewer")?;
        decisions
            .into_iter()
            .map(|decision| MatchedDecision {
                index: decision.index,
                action: decision.action,
                kind: None,
                content: decision.content,
                reason: decision.reason,
            })
            .collect()
    };
    if decisions.len() != count {
        return Err(refused(format!(
            "the reviewer returned {} decisions for {count} claims",
            decisions.len()
        )));
    }
    let mut decided: Vec<Option<ReviewOutcome>> = vec![None; count];
    for decision in decisions {
        let Some(slot) = decided.get_mut(decision.index as usize) else {
            return Err(refused(format!(
                "the reviewer decided claim {} which this chunk did not yield",
                decision.index
            )));
        };
        if slot.is_some() {
            return Err(refused(format!(
                "the reviewer decided claim {} more than once",
                decision.index
            )));
        }
        if decision.reason.trim().is_empty() {
            return Err(refused(format!(
                "decision {} carries no reason",
                decision.index
            )));
        }
        let (kind, text) = match decision.action {
            ReviewAction::Accept | ReviewAction::Reject => {
                if decision.kind.is_some() || decision.content.is_some() {
                    return Err(refused(format!(
                        "decision {} replaces a claim it does not revise",
                        decision.index
                    )));
                }
                (
                    kind_of(decision.index as usize).to_owned(),
                    text_of(decision.index as usize).to_owned(),
                )
            }
            ReviewAction::Revise => {
                let Some(content) = decision.content else {
                    return Err(refused(format!(
                        "the revise of claim {} carries no replacement text",
                        decision.index
                    )));
                };
                if content.text.trim().is_empty() {
                    return Err(refused(format!(
                        "the revise of claim {} carries empty replacement text",
                        decision.index
                    )));
                }
                let kind = decision
                    .kind
                    .unwrap_or_else(|| kind_of(decision.index as usize).to_owned());
                if kind.trim().is_empty() {
                    return Err(refused(format!(
                        "the revise of claim {} carries no kind",
                        decision.index
                    )));
                }
                (kind, content.text)
            }
        };
        *slot = Some(ReviewOutcome {
            action: decision.action,
            kind,
            text,
            reason: decision.reason,
        });
    }
    let mut outcomes = Vec::with_capacity(count);
    for (position, slot) in decided.into_iter().enumerate() {
        let Some(outcome) = slot else {
            return Err(refused(format!(
                "the reviewer decided no claim at index {position}"
            )));
        };
        outcomes.push(outcome);
    }
    Ok(outcomes)
}

fn reviewed(value: &Value, claims: &[ValidatedClaim]) -> Result<Vec<ReviewedClaim>, SpokeReject> {
    let outcomes = match_reviewer(
        value,
        claims.len(),
        true,
        |index| claims[index].kind.as_str(),
        |index| claims[index].text.as_str(),
    )?;
    Ok(claims
        .iter()
        .cloned()
        .zip(outcomes)
        .map(|(claim, outcome)| ReviewedClaim {
            claim,
            action: outcome.action,
            kind: outcome.kind,
            text: outcome.text,
            reason: outcome.reason,
        })
        .collect())
}

/// Prove the bytes being validated are the journaled chunk's own.
fn prove_chunk(chunk: &IngestChunk, document: &str) -> Result<(), SpokeReject> {
    let (Ok(start), Ok(end)) = (usize::try_from(chunk.start), usize::try_from(chunk.end)) else {
        return Err(refused("the chunk span does not fit this machine"));
    };
    let Some(body) = document.get(start..end) else {
        return Err(refused(
            "the pinned document does not carry the chunk's byte span",
        ));
    };
    if blake3::hash(body.as_bytes()).to_hex().as_str() != chunk.digest {
        return Err(refused(
            "the chunk digest does not match the bytes being validated",
        ));
    }
    Ok(())
}

/// Resolve one claim's anchor to the exact subrange of the supplied chunk it names.
///
/// The anchor's span is document-absolute, the same coordinates `chunk.start`/`chunk.end` use, so a
/// chunk later in the document can never be read with offsets counted from its own first byte.
fn resolve_anchor(
    anchor: &ClaimAnchor,
    chunk: &IngestChunk,
    document: &str,
) -> Result<ValidatedAnchor, SpokeReject> {
    if anchor.chunk_id != chunk.chunk_id {
        return Err(refused(format!(
            "the claim anchors to chunk {} instead of the supplied chunk {}",
            anchor.chunk_id, chunk.chunk_id
        )));
    }
    if anchor.byte_start >= anchor.byte_end {
        return Err(refused("the claim's span is empty or runs backwards"));
    }
    if anchor.byte_start < chunk.start || anchor.byte_end > chunk.end {
        return Err(refused(format!(
            "the claim's span {}..{} falls outside the chunk's {}..{}",
            anchor.byte_start, anchor.byte_end, chunk.start, chunk.end
        )));
    }
    let (Ok(start), Ok(end)) = (
        usize::try_from(anchor.byte_start),
        usize::try_from(anchor.byte_end),
    ) else {
        return Err(refused("the claim's span does not fit this machine"));
    };
    let Some(bytes) = document.get(start..end) else {
        return Err(refused(
            "the claim's span does not fall on the document's UTF-8 boundaries",
        ));
    };
    Ok(ValidatedAnchor {
        document_id: chunk.document_id.clone(),
        version: chunk.version,
        chunk_id: chunk.chunk_id.clone(),
        byte_start: anchor.byte_start,
        byte_end: anchor.byte_end,
        digest: blake3::hash(bytes.as_bytes()).to_hex().to_string(),
    })
}

/// Decode one role reply under its closed schema; an undeclared member refuses here.
fn decode<T: DeserializeOwned>(value: &Value, role: &str) -> Result<T, SpokeReject> {
    T::deserialize(value).map_err(|error| {
        refused(format!(
            "the {role} reply does not match the closed schema: {error}"
        ))
    })
}

fn refused(message: impl Into<String>) -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::InvalidInput,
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn without_kind(decisions: Value) -> Result<Vec<ReviewOutcome>, SpokeReject> {
        match_reviewer(
            &json!({ "decisions": decisions }),
            1,
            false,
            |_| "judgment",
            |_| "statement",
        )
    }

    #[test]
    fn the_without_kind_decoder_accepts_null_content_and_refuses_a_kind_member() {
        let accepted = without_kind(json!([
            { "index": 0, "action": "accept", "reason": "ok", "content": null }
        ]))
        .expect("an explicit null content is the same as an omitted one");
        assert_eq!(accepted[0].text, "statement");

        let revise_without_content = without_kind(json!([
            { "index": 0, "action": "revise", "reason": "truer", "content": null }
        ]))
        .expect_err("a revise still needs replacement text");
        assert!(
            revise_without_content
                .message
                .contains("no replacement text"),
            "{}",
            revise_without_content.message
        );

        let with_null_kind = without_kind(json!([
            { "index": 0, "action": "accept", "reason": "ok", "kind": null, "content": null }
        ]))
        .expect_err("the judgments role declares no kind member");
        assert!(
            with_null_kind.message.contains("closed schema"),
            "{}",
            with_null_kind.message
        );
    }
}
