//! The `mindcore-perspective-v2` access leg: its fixed prompt, its closed output schema, the
//! bounded head and tail window one document is read through, the receipt and date anchors
//! resolved in the pinned bytes, and the journal checkpoint a resume revalidates.
//!
//! A decision other than `none` is journaled once per document and run only after at least one
//! quoted receipt occurs exactly once in the pinned document; `none` carries no quote. The module
//! compares no dates and matches no perspective name or alias in text: it checks where a quote is
//! written, and whether the quoted material belongs to the perspective stays the reviewer's
//! question. No provider is called here, so a refused decision leaves the document undecided and
//! the document leg never starts for it.

use std::sync::LazyLock;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use mindcore_sqlite::ingest::{access_checkpoints, checkpoint_access, RunKey};
use mindcore_sqlite::ConnectionHandle;
use spoke_operations::{jcs_sha256_hex, SpokeReject, SpokeRejectCode, SpokeResult};

/// The methodology this access leg belongs to.
pub const METHODOLOGY_VERSION: &str = "mindcore-perspective-v2";

/// The most bytes each end of the access window carries.
pub const ACCESS_WINDOW_BYTES: usize = 4_096;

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
     none carries no anchors and no date_quote. Never infer access from a name, tag or alias \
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

/// The document's bounded head and tail, each at most [`ACCESS_WINDOW_BYTES`] on line boundaries.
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

/// The document's head and tail on line boundaries, or the whole document when it is short.
pub fn access_window(document: &str) -> AccessWindow {
    if document.len() <= ACCESS_WINDOW_BYTES {
        return AccessWindow {
            head: document.to_owned(),
            tail: String::new(),
        };
    }
    let head_end = line_end_at_or_before(document, ACCESS_WINDOW_BYTES);
    let tail_start = if document.len() - head_end <= ACCESS_WINDOW_BYTES {
        head_end
    } else {
        line_start_at_or_after(document, document.len() - ACCESS_WINDOW_BYTES).max(head_end)
    };
    AccessWindow {
        head: document[..head_end].to_owned(),
        tail: document[tail_start..].to_owned(),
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

/// The access reply as the closed schema declares it. `date_quote` may be omitted or null.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AccessOutput {
    access: AccessDecision,
    anchors: Vec<String>,
    #[serde(default, deserialize_with = "nullable_quote")]
    date_quote: Option<String>,
}

fn nullable_quote<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer)
}

fn validated(value: &Value, document: &str) -> Result<AccessRecord, SpokeReject> {
    let output: AccessOutput = decode(value)?;
    if output.access == AccessDecision::None {
        if !output.anchors.is_empty() {
            return Err(refused("a none access decision carries no receipt quote"));
        }
        if output.date_quote.is_some() {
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
    let date = match output.date_quote.as_deref() {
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

/// Resolve one exact quotation to its only occurrence in the document.
fn locate(document: &str, quote: &str, what: &str) -> Result<AccessQuote, SpokeReject> {
    if quote.is_empty() {
        return Err(refused(format!("the access {what} is empty")));
    }
    let mut occurrences = document.match_indices(quote);
    let Some((start, _)) = occurrences.next() else {
        return Err(refused(format!(
            "the access {what} does not occur in the document"
        )));
    };
    if occurrences.next().is_some() {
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

/// Resolve the date quotation, refusing one that is only the tail of a longer number.
fn locate_date(document: &str, quote: &str) -> Result<AccessQuote, SpokeReject> {
    let found = locate(document, quote, "date quote")?;
    let starts_with_digit = quote
        .as_bytes()
        .first()
        .is_some_and(|byte| byte.is_ascii_digit());
    let preceded_by_digit = document[..found.byte_start as usize]
        .chars()
        .next_back()
        .is_some_and(|previous| previous.is_ascii_digit());
    if starts_with_digit && preceded_by_digit {
        return Err(refused(
            "the access date quote begins inside a longer number",
        ));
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

/// The last byte offset at or before `at` that closes a line, or the offset itself when the
/// document carries no newline there.
fn line_end_at_or_before(document: &str, at: usize) -> usize {
    let bound = floor_char_boundary(document, at);
    match document[..bound].rfind('\n') {
        Some(newline) => newline + 1,
        None => bound,
    }
}

/// The first byte offset at or after `at` that starts a line, or the offset itself when the
/// remaining document carries no newline.
fn line_start_at_or_after(document: &str, at: usize) -> usize {
    let bound = ceil_char_boundary(document, at);
    match document[bound..].find('\n') {
        Some(newline) => bound + newline + 1,
        None => bound,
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
