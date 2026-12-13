//! The `mindcore-perspective-v2` access leg: its fixed prompt, its closed output schema, the
//! bounded head and tail window one document is read through, the receipt and date anchors
//! resolved in the pinned bytes, and the journal checkpoint a resume revalidates.
//!
//! The window is at most 8,192 bytes: the whole document once it fits, otherwise a head and a tail
//! of at most 4,096 bytes each, cut on lines where that keeps the text and on UTF-8 scalar
//! boundaries where a long paragraph would otherwise be dropped.
//!
//! Every validated decision is journaled once per document; a decision other than `none` is run
//! only after at least one quoted receipt occurs exactly once in the pinned document, and `none`
//! carries no quote. The module compares no dates and matches no perspective name or alias in
//! text: it checks where a quote is written, and whether the quoted material belongs to the
//! perspective stays the reviewer's question. No provider is called here, so a refused decision
//! leaves the document undecided and the document leg never starts for it.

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

/// The document's bounded head and tail: the whole document once it fits the 8,192-byte window
/// (`2 * ACCESS_WINDOW_BYTES`), otherwise at most [`ACCESS_WINDOW_BYTES`] at each end on line
/// boundaries.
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

/// The whole document when it fits both ends' combined budget, otherwise its head and tail.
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

/// Resolve one exact quotation to its only occurrence in the document.
///
/// Occurrences are counted on every character boundary, not only on the non-overlapping ones a
/// `match_indices` walk yields: a quote that repeats inside itself ("aa" in "aaa") is two anchors,
/// not one, and an ambiguous receipt is refused. The first occurrence fixes the deterministic byte
/// offsets, and the scan starts one character past it so overlapping repeats are seen.
fn locate(document: &str, quote: &str, what: &str) -> Result<AccessQuote, SpokeReject> {
    if quote.is_empty() {
        return Err(refused(format!("the access {what} is empty")));
    }
    let Some(start) = document.find(quote) else {
        return Err(refused(format!(
            "the access {what} does not occur in the document"
        )));
    };
    // A later match always starts on a character boundary, so the smallest possible second start
    // is the next character after the first occurrence. A multibyte first character keeps the
    // slice on its boundary.
    let after_first = start
        + document[start..]
            .chars()
            .next()
            .map_or(0, |first| first.len_utf8());
    if document[after_first..].find(quote).is_some() {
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
