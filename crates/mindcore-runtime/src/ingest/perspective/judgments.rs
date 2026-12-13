//! The judgments leg of `mindcore-perspective-v2`: the fixed synthesis and reviewer prompts and
//! their closed schemas, the bounded batch, the citation, supersede and date checks over admitted
//! evidence, and the append-only settlement through the Mind's cognition carrier.
//!
//! The leg is private; its public items are re-exported from the parent `perspective` module, and
//! settlement stays crate-visible: no host-facing entry point is exported.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use mindcore_base::cognition::{append_cognition_record, carrier_records};
use mindcore_sqlite::ingest::RunKey;
use spoke_operations::{jcs_sha256_hex, SpokeReject, SpokeRejectCode, SpokeResult};
#[cfg(test)]
use spoke_schemas::KnowledgeEntry;

use crate::ingest::methodology::{match_reviewer, reviewer_schema_for, ReviewAction};
use crate::mind::Mind;

use super::documents::{clip, AdmittedItem, ItemFamily, PinnedDocument, MAX_FACT_TEXT_BYTES};
use super::{
    decode_role, finish, internal_reject, lifted, numeric_edge, occurrence_offsets, pinned,
    refused, AccessQuote, Perspective, METHODOLOGY_VERSION,
};

/// The most items settled in this run one synthesis batch may read.
pub(crate) const MAX_BATCH_ITEMS: usize = 256;

/// The most current judgments one synthesis batch may read.
pub(crate) const MAX_CURRENT_JUDGMENTS: usize = 128;

/// The most judgments one synthesis reply may carry.
pub(crate) const MAX_JUDGMENTS_PER_BATCH: usize = 32;

/// The most settled items one judgment may cite.
pub(crate) const MAX_JUDGMENT_EVIDENCE: usize = 8;

/// The placeholder kind a judgment has: a revise may replace only the statement, never this.
const JUDGMENT_KIND: &str = "judgment";

/// The `q.method` this leg stamps on every cognition record it writes. It is the marker that tells
/// a perspective judgment from an older or unrelated belief that also carries `extensions.mindcore`.
const JUDGMENT_METHOD: &str = "ingest_judgment";

/// The fixed skeleton of the judgments leg's synthesis call; the run's bound host receives it
/// verbatim. The library locates every judgment's date itself, so the reply never names an offset.
pub(crate) const SYNTHESIS_PROMPT: &str =
    "Produce the judgments this perspective now holds from the \
     items it settled in this run and the judgments it already holds. Read batch_items, the items \
     settled in this run with their facts and each fact's document date, and current_judgments, \
     the judgments the perspective currently holds with the evidence ids they cite. Return one \
     judgments array; return it empty when no new or changed judgment is supported. target names \
     the proposition the judgment is about, in one stable phrase; statement restates the judgment \
     in one self-contained sentence; as_of is the date the perspective made it, copied byte for \
     byte from a batch item's fact text or from the date of a document its evidence cites; \
     supersedes is the id of the current judgment this one revises, or null; evidence lists the \
     ids the judgment rests on: a new or changed judgment cites at least one batch_item id, and \
     may also cite ids of the evidence current_judgments cite; a judgment that repeats its \
     target's current statement may cite only the evidence current_judgments cite; no other id. \
     Repeating the current statement for the same target appends nothing. Never invent an id or a \
     date, and never return a member beyond target, statement, as_of, supersedes and evidence.";

/// The fixed skeleton of the judgments leg's reviewer call. The reviewer decides the synthesis
/// judgments and never supplies evidence, a date or a superseded judgment of its own.
pub(crate) const JUDGMENT_REVIEW_PROMPT: &str =
    "Review the judgments one synthesis batch produced for this perspective. Read batch_items, \
     current_judgments, the facts' document dates and judgments. Return one decisions array with \
     exactly one decision for every judgment index; when judgments is empty, return an empty \
     decisions array. accept keeps the judgment as synthesized. reject refuses it: reason says why \
     the batch items or the current judgments do not support it. revise replaces the judgment's \
     statement when the evidence supports a truer sentence: content.text is the replacement and \
     must be non-empty; a judgment carries no kind, so never supply one. accept and reject carry no \
     replacement. Every decision carries a reason. The target, the date, the superseded judgment \
     and the evidence belong to the synthesis: never supply, widen, move or replace one.";

/// One validated receipt date of a document a judgment's evidence cites.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct JudgmentDate {
    document_id: String,
    version: u64,
    date: AccessQuote,
}

impl JudgmentDate {
    pub(crate) fn new(document_id: &str, version: u64, date: AccessQuote) -> Self {
        Self {
            document_id: document_id.to_owned(),
            version,
            date,
        }
    }
}

/// One admitted item a judgment may cite, with the validated receipt dates of the documents its
/// facts name. Built only from a settled item and pinned bytes, so a host cannot supply a date the
/// receipt did not carry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct JudgmentItem {
    item: AdmittedItem,
    dates: Vec<JudgmentDate>,
}

impl JudgmentItem {
    /// Build the judgment input for one settled item.
    ///
    /// Every date must name a document version one of the item's facts cites, and its span must
    /// resolve inside the pinned bytes with the text the receipt carried.
    pub(crate) fn new(
        item: AdmittedItem,
        dates: Vec<JudgmentDate>,
        pins: &[PinnedDocument<'_>],
    ) -> SpokeResult<Self> {
        for date in &dates {
            if !item
                .facts()
                .iter()
                .any(|fact| fact.document_id == date.document_id && fact.version == date.version)
            {
                return SpokeResult::Reject(refused(
                    "a judgment date names a document the item's facts do not cite",
                ));
            }
            let Some(pin) = pins
                .iter()
                .find(|pin| pin.document_id == date.document_id && pin.version == date.version)
            else {
                return SpokeResult::Reject(refused(
                    "a judgment date does not resolve to a pinned document version",
                ));
            };
            if let SpokeResult::Reject(reject) = finish(pinned(pin.bytes, pin.digest)) {
                return SpokeResult::Reject(reject);
            }
            let (Ok(start), Ok(end)) = (
                usize::try_from(date.date.byte_start),
                usize::try_from(date.date.byte_end),
            ) else {
                return SpokeResult::Reject(refused(
                    "a judgment date span does not fit this machine",
                ));
            };
            let Some(body) = pin.bytes.get(start..end) else {
                return SpokeResult::Reject(refused(
                    "a judgment date span does not fall inside the pinned document",
                ));
            };
            if body != date.date.text {
                return SpokeResult::Reject(refused(
                    "a judgment date text does not match the pinned document bytes",
                ));
            }
        }
        SpokeResult::Ok(Self { item, dates })
    }

    #[cfg(test)]
    pub fn item(&self) -> &AdmittedItem {
        &self.item
    }

    pub fn dates(&self) -> &[JudgmentDate] {
        &self.dates
    }
}

/// One judgment the Mind currently holds, projected from its carrier record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CurrentJudgment {
    id: String,
    target: String,
    statement: String,
    as_of: String,
    fact_texts: Vec<String>,
    evidence: Vec<String>,
}

impl CurrentJudgment {
    #[cfg(test)]
    pub(crate) fn new(
        id: &str,
        target: &str,
        statement: &str,
        as_of: &str,
        fact_texts: Vec<String>,
        evidence: Vec<String>,
    ) -> Self {
        Self {
            id: id.to_owned(),
            target: target.to_owned(),
            statement: statement.to_owned(),
            as_of: as_of.to_owned(),
            fact_texts,
            evidence,
        }
    }

    #[cfg(test)]
    pub fn id(&self) -> &str {
        &self.id
    }

    #[cfg(test)]
    pub fn target(&self) -> &str {
        &self.target
    }

    #[cfg(test)]
    pub fn statement(&self) -> &str {
        &self.statement
    }
}

/// The bounded input one synthesis call reads: the items settled in this run, every item the
/// judgment may cite, the Mind's current judgments and the pinned documents every cited item's
/// date resolves in.
pub(crate) struct JudgmentBatch<'a, 'p> {
    pub settled_in_run: &'a [JudgmentItem],
    pub admitted: &'a [JudgmentItem],
    pub current: &'a [CurrentJudgment],
    pub pins: &'p [PinnedDocument<'p>],
}

/// One synthesis judgment whose target, citation and date resolved before review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ValidatedJudgment {
    index: u32,
    target: String,
    statement: String,
    as_of: String,
    as_of_pointer: Option<DatePointer>,
    /// Why the date did not resolve, when the synthesis only repeats its target's current statement.
    /// A reviewed change with no pointer refuses instead of writing an unverifiable date.
    as_of_refusal: Option<String>,
    supersedes: Option<String>,
    evidence: Vec<String>,
    current: Option<CurrentTarget>,
    repeats_current: bool,
    run_evidenced: bool,
}

/// The target's current judgment, as the synthesis reply was validated against it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CurrentTarget {
    id: String,
    statement: String,
}

/// One validated receipt date pointer: the document version and digest the date was cut from.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DatePointer {
    document_id: String,
    version: u64,
    digest: String,
    span: AccessQuote,
}

impl ValidatedJudgment {
    #[cfg(test)]
    pub(crate) fn as_of(&self) -> &str {
        &self.as_of
    }

    #[cfg(test)]
    pub(crate) fn evidence(&self) -> &[String] {
        &self.evidence
    }

    /// Where the runtime located the date; `None` when a repeat's date did not resolve and no
    /// record has been written for it yet.
    #[cfg(test)]
    pub(crate) fn as_of_span(&self) -> Option<&AccessQuote> {
        self.as_of_pointer.as_ref().map(|pointer| &pointer.span)
    }

    /// Whether the synthesis repeated its target's current statement.
    #[cfg(test)]
    pub(crate) fn repeats_current(&self) -> bool {
        self.repeats_current
    }
}

/// One reviewed judgment: the synthesis judgment, unchanged, plus the decision's outcome and the
/// revision eligibility decided on the final statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReviewedJudgment {
    judgment: ValidatedJudgment,
    action: ReviewAction,
    statement: String,
    supersedes: Option<String>,
    unchanged: bool,
    reason: String,
}

impl ReviewedJudgment {
    #[cfg(test)]
    pub(crate) fn judgment(&self) -> &ValidatedJudgment {
        &self.judgment
    }

    #[cfg(test)]
    pub(crate) fn action(&self) -> ReviewAction {
        self.action
    }

    /// The replacement statement for a revise; the synthesis statement otherwise.
    #[cfg(test)]
    pub(crate) fn statement(&self) -> &str {
        &self.statement
    }

    /// The record this changed judgment settles over: the synthesis's supersede when it named one,
    /// otherwise the target's current record a revise turned into a change.
    #[cfg(test)]
    pub(crate) fn supersedes(&self) -> Option<&str> {
        self.supersedes.as_deref()
    }

    /// Whether the final reviewed statement repeats the target's current statement, so settlement
    /// appends nothing.
    #[cfg(test)]
    pub(crate) fn unchanged(&self) -> bool {
        self.unchanged
    }
}

/// One judgment settlement appended to the Mind's carrier.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SettledJudgment {
    pub(crate) record_id: String,
    /// The carrier revision the record's own append committed, read back from the stored record.
    pub(crate) revision: u64,
    pub(crate) target: String,
    pub(crate) statement: String,
    pub(crate) as_of: String,
    pub(crate) supersedes: Option<String>,
    pub(crate) evidence: Vec<String>,
}

/// Output schema handed to the judgments leg's synthesis; the library validates the reply itself.
pub(crate) fn judgment_schema() -> &'static Value {
    static SCHEMA: LazyLock<Value> = LazyLock::new(|| {
        json!({
            "type": "object",
            "properties": {
                "judgments": {
                    "type": "array",
                    "maxItems": MAX_JUDGMENTS_PER_BATCH,
                    "items": {
                        "type": "object",
                        "properties": {
                            "target": { "type": "string", "minLength": 1 },
                            "statement": { "type": "string", "minLength": 1 },
                            "as_of": { "type": "string", "minLength": 1 },
                            "supersedes": { "type": ["string", "null"], "minLength": 1 },
                            "evidence": {
                                "type": "array",
                                "minItems": 1,
                                "maxItems": MAX_JUDGMENT_EVIDENCE,
                                "items": { "type": "string", "minLength": 1 },
                            },
                        },
                        "required": ["target", "statement", "as_of", "supersedes", "evidence"],
                        "additionalProperties": false,
                    },
                },
            },
            "required": ["judgments"],
            "additionalProperties": false,
        })
    });
    &SCHEMA
}

/// Output schema handed to the judgments leg's reviewer: the shared decision vocabulary, with no
/// member that could supply or move a judgment's evidence.
pub(crate) fn judgment_review_schema() -> &'static Value {
    reviewer_schema_for(false)
}

/// The most recent bound the payloads accept: a larger batch refuses rather than truncating,
/// because the caller (Task 7) forms bounded batches in ordinal order.
fn bounded_batch(batch: &JudgmentBatch<'_, '_>) -> Result<(), SpokeReject> {
    if batch.settled_in_run.len() > MAX_BATCH_ITEMS {
        return Err(refused(format!(
            "the batch carries {} items settled in this run, more than the {MAX_BATCH_ITEMS} one synthesis call reads; take bounded batches in ordinal order",
            batch.settled_in_run.len()
        )));
    }
    if batch.current.len() > MAX_CURRENT_JUDGMENTS {
        return Err(refused(format!(
            "the batch carries {} current judgments, more than the {MAX_CURRENT_JUDGMENTS} most recent one synthesis call reads; select the newest in carrier order",
            batch.current.len()
        )));
    }
    Ok(())
}

/// The one payload the judgments leg's synthesis reads. An input over either bound refuses; it is
/// never silently truncated, so the driver always sees the same batch the model did.
pub(crate) fn synthesis_payload(
    perspective: &Perspective,
    source_note: Option<&str>,
    batch: &JudgmentBatch<'_, '_>,
) -> SpokeResult<String> {
    finish(payload(perspective, source_note, batch, None))
}

/// The one payload the judgments leg's reviewer reads: the same bounded input and the validated
/// judgments.
pub(crate) fn synthesis_review_payload(
    perspective: &Perspective,
    source_note: Option<&str>,
    batch: &JudgmentBatch<'_, '_>,
    judgments: &[ValidatedJudgment],
) -> SpokeResult<String> {
    finish(payload(perspective, source_note, batch, Some(judgments)))
}

fn payload(
    perspective: &Perspective,
    source_note: Option<&str>,
    batch: &JudgmentBatch<'_, '_>,
    judgments: Option<&[ValidatedJudgment]>,
) -> Result<String, SpokeReject> {
    bounded_batch(batch)?;
    let mut value = json!({
        "methodology": METHODOLOGY_VERSION,
        "leg": "judgments",
        "perspective": perspective,
        "source_note": source_note,
        "batch_items": batch
            .settled_in_run
            .iter()
            .map(judgment_item_value)
            .collect::<Vec<_>>(),
        "current_judgments": batch
            .current
            .iter()
            .map(current_judgment_value)
            .collect::<Vec<_>>(),
    });
    if let Some(judgments) = judgments {
        value["judgments"] = judgments
            .iter()
            .map(|judgment| {
                json!({
                    "index": judgment.index,
                    "target": &judgment.target,
                    "statement": &judgment.statement,
                    "as_of": &judgment.as_of,
                    "supersedes": &judgment.supersedes,
                    "evidence": &judgment.evidence,
                })
            })
            .collect::<Vec<_>>()
            .into();
    }
    Ok(value.to_string())
}

/// Validate one synthesis reply against the bounded batch input.
///
/// Every judgment needs a target, a statement and a date; a target appears once per batch; every
/// evidence id is a settled item of this Mind; `supersedes` names the current judgment of the same
/// target, and a changed statement must cite it; a new or changed judgment cites at least one item
/// settled in this run; and the date is written inside a cited fact span or a cited document's
/// validated receipt date. A judgment that repeats the current statement for its target is
/// unchanged: it is accepted and appends nothing.
pub(crate) fn validate_judgment_output(
    value: &Value,
    batch: &JudgmentBatch<'_, '_>,
) -> SpokeResult<Vec<ValidatedJudgment>> {
    finish(validated_judgments(value, batch))
}

/// Validate one judgments reviewer reply against the exact judgments the synthesis produced.
pub(crate) fn validate_judgment_review(
    value: &Value,
    judgments: &[ValidatedJudgment],
) -> SpokeResult<Vec<ReviewedJudgment>> {
    finish(reviewed_judgments(value, judgments))
}

/// Append every accepted or revised change to the Mind's carrier.
///
/// The record id is derived from the run, the batch ordinal and the target, so a retried batch
/// replays the same record instead of appending a second one. A replay reads the committed record
/// back: identical input returns it, divergent input is `IDEMPOTENCY_CONFLICT`. A stale carrier
/// revision re-reads the carrier and retries once under the same key; earlier records are never
/// rewritten.
pub(crate) async fn settle_judgments(
    mind: &Mind,
    key: RunKey<'_>,
    batch_ordinal: u32,
    reviewed: &[ReviewedJudgment],
    admitted: &[JudgmentItem],
) -> SpokeResult<Vec<SettledJudgment>> {
    if key.space_id != mind.row().id.as_str() {
        return SpokeResult::Reject(refused("the run belongs to another space than this Mind"));
    }
    let mut settled = Vec::new();
    for judgment in reviewed {
        if judgment.action == ReviewAction::Reject || judgment.unchanged {
            continue;
        }
        let record_id = match judgment_identity(key, batch_ordinal, &judgment.judgment.target) {
            Ok(record_id) => record_id,
            Err(reject) => return SpokeResult::Reject(reject),
        };
        let mut retried = false;
        loop {
            let carrier = match mind.knowledge_get(mind.carrier_entry_id(), None).await {
                SpokeResult::Ok(carrier) => carrier,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let Some(revision) = carrier.revision else {
                return SpokeResult::Reject(internal_reject("the carrier holds no revision"));
            };
            if let Some(existing) = carrier_records(&carrier).iter().find(|existing| {
                existing.get("record_id").and_then(Value::as_str) == Some(record_id.as_str())
            }) {
                let stored = match stored_judgment(existing) {
                    Ok(stored) => stored,
                    Err(reject) => return SpokeResult::Reject(reject),
                };
                if !matches_review(&stored, judgment) {
                    let mut details = serde_json::Map::new();
                    details.insert("record_id".to_owned(), json!(record_id));
                    return SpokeResult::Reject(SpokeReject {
                        code: SpokeRejectCode::IdempotencyConflict,
                        message: format!(
                            "the committed judgment {record_id} differs from this replay"
                        ),
                        details: Some(details),
                    });
                }
                settled.push(stored);
                break;
            }
            let mut record =
                match judgment_record(mind, key, batch_ordinal, &record_id, judgment, admitted) {
                    Ok(record) => record,
                    Err(reject) => return SpokeResult::Reject(reject),
                };
            record["extensions"]["mindcore"]["carrier_revision"] = json!(revision + 1);
            let next = match append_cognition_record(&carrier, record) {
                Ok(next) => next,
                Err(error) => {
                    return SpokeResult::Reject(internal_reject(format!(
                        "the judgment record is invalid: {error}"
                    )))
                }
            };
            match mind
                .knowledge_put_carrier(next, Some(revision), &record_id)
                .await
            {
                SpokeResult::Ok(written) => {
                    let revision = written.entry.revision.unwrap_or(revision + 1);
                    settled.push(SettledJudgment {
                        record_id,
                        revision,
                        target: judgment.judgment.target.clone(),
                        statement: judgment.statement.clone(),
                        as_of: judgment.judgment.as_of.clone(),
                        supersedes: judgment.supersedes.clone(),
                        evidence: judgment.judgment.evidence.clone(),
                    });
                    break;
                }
                SpokeResult::Reject(reject)
                    if !retried
                        && matches!(
                            reject.code,
                            SpokeRejectCode::StoredRevisionStale
                                | SpokeRejectCode::RevisionConflict
                        ) =>
                {
                    retried = true;
                }
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        }
    }
    SpokeResult::Ok(settled)
}

/// Read the committed fields of one stored judgment record, including the carrier revision its
/// append committed.
fn stored_judgment(record: &Value) -> Result<SettledJudgment, SpokeReject> {
    let metadata = record
        .get("extensions")
        .and_then(|extensions| extensions.get("mindcore"))
        .ok_or_else(|| internal_reject("a committed judgment carries no judgment metadata"))?;
    let record_id = record
        .get("record_id")
        .and_then(Value::as_str)
        .ok_or_else(|| internal_reject("a committed judgment carries no record id"))?;
    let revision = metadata
        .get("carrier_revision")
        .and_then(Value::as_u64)
        .ok_or_else(|| internal_reject("a committed judgment carries no carrier revision"))?;
    let target = record
        .get("target")
        .and_then(|target| target.get("target_id"))
        .and_then(Value::as_str)
        .ok_or_else(|| internal_reject("a committed judgment carries no target"))?;
    let statement = metadata
        .get("statement")
        .and_then(Value::as_str)
        .ok_or_else(|| internal_reject("a committed judgment carries no statement"))?;
    let as_of = metadata
        .get("as_of")
        .and_then(Value::as_str)
        .ok_or_else(|| internal_reject("a committed judgment carries no as_of"))?;
    let supersedes = metadata
        .get("supersedes")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let evidence = record
        .get("basis")
        .and_then(|basis| basis.get("evidence"))
        .and_then(Value::as_array)
        .ok_or_else(|| internal_reject("a committed judgment carries no evidence"))?
        .iter()
        .filter_map(|reference| reference.get("id").and_then(Value::as_str))
        .map(str::to_owned)
        .collect();
    Ok(SettledJudgment {
        record_id: record_id.to_owned(),
        revision,
        target: target.to_owned(),
        statement: statement.to_owned(),
        as_of: as_of.to_owned(),
        supersedes,
        evidence,
    })
}

/// Whether a stored judgment is the one this reviewed judgment asks for.
fn matches_review(stored: &SettledJudgment, judgment: &ReviewedJudgment) -> bool {
    stored.target == judgment.judgment.target
        && stored.statement == judgment.statement
        && stored.as_of == judgment.judgment.as_of
        && stored.supersedes == judgment.supersedes
        && stored.evidence.iter().collect::<BTreeSet<_>>()
            == judgment.judgment.evidence.iter().collect::<BTreeSet<_>>()
}

/// Whether one carrier record was written by this perspective's judgments leg.
///
/// The method marker is the only reliable provenance: an older or unrelated belief may also carry
/// an `extensions.mindcore` object, so the extension alone never marks a judgment.
pub(crate) fn is_perspective_judgment(record: &Value) -> bool {
    record
        .get("q")
        .and_then(|q| q.get("method"))
        .and_then(Value::as_str)
        == Some(JUDGMENT_METHOD)
}

/// The Mind's current judgments, projected in carrier order with the last record of each target
/// winning. A marked perspective judgment whose projection data is missing fails closed, and so
/// does one whose evidence is not admitted: a malformed record must never vanish and let its
/// target be appended again without a revision link. An older or unrelated belief is skipped.
#[cfg(test)]
pub(crate) fn current_judgments(
    carrier: &KnowledgeEntry,
    admitted: &[JudgmentItem],
) -> SpokeResult<Vec<CurrentJudgment>> {
    current_judgments_of(&carrier_records(carrier), admitted)
}

/// The same projection over an explicit record list: the driver rebuilds the carrier as it stood
/// before a batch, so a settled batch revalidates against the inputs it actually read.
pub(crate) fn current_judgments_of(
    records: &[Value],
    admitted: &[JudgmentItem],
) -> SpokeResult<Vec<CurrentJudgment>> {
    // The current judgment of a target is the record no later record supersedes.
    let superseded: BTreeSet<&str> = records
        .iter()
        .filter(|record| is_perspective_judgment(record))
        .filter_map(|record| {
            record
                .get("extensions")
                .and_then(|extensions| extensions.get("mindcore"))
                .and_then(|metadata| metadata.get("supersedes"))
                .and_then(Value::as_str)
        })
        .collect();
    let mut current: Vec<CurrentJudgment> = Vec::new();
    for record in records {
        if !is_perspective_judgment(record) {
            continue;
        }
        if record.get("kind").and_then(Value::as_str) != Some("belief") {
            return SpokeResult::Reject(internal_reject(
                "a perspective judgment record is not a belief",
            ));
        }
        let Some(metadata) = record
            .get("extensions")
            .and_then(|extensions| extensions.get("mindcore"))
        else {
            return SpokeResult::Reject(internal_reject(
                "a perspective judgment carries no mindcore metadata",
            ));
        };
        let (Some(statement), Some(as_of)) = (
            metadata.get("statement").and_then(Value::as_str),
            metadata.get("as_of").and_then(Value::as_str),
        ) else {
            return SpokeResult::Reject(internal_reject(
                "a perspective judgment carries no statement or as_of",
            ));
        };
        let Some(target) = record
            .get("target")
            .and_then(|target| target.get("target_id"))
            .and_then(Value::as_str)
        else {
            return SpokeResult::Reject(internal_reject(
                "a perspective judgment carries no target",
            ));
        };
        let Some(id) = record.get("record_id").and_then(Value::as_str) else {
            return SpokeResult::Reject(internal_reject(
                "a perspective judgment carries no record id",
            ));
        };
        if superseded.contains(id) {
            continue;
        }
        let mut fact_texts = Vec::new();
        let mut evidence = Vec::new();
        for reference in record
            .get("basis")
            .and_then(|basis| basis.get("evidence"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(item_id) = reference.get("id").and_then(Value::as_str) else {
                continue;
            };
            evidence.push(item_id.to_owned());
            if let Some(item) = admitted.iter().find(|item| item.item.item_id() == item_id) {
                fact_texts.extend(item.item.fact_texts().iter().cloned());
            } else {
                return SpokeResult::Reject(refused(format!(
                    "current judgment {id} cites {item_id}, which is not admitted to this batch"
                )));
            }
        }
        current.retain(|existing| existing.target != target);
        current.push(CurrentJudgment {
            id: id.to_owned(),
            target: target.to_owned(),
            statement: statement.to_owned(),
            as_of: as_of.to_owned(),
            fact_texts,
            evidence,
        });
    }
    SpokeResult::Ok(current)
}

/// The reply the judgments leg's synthesis answers.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JudgmentsOutput {
    judgments: Vec<JudgmentOutput>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JudgmentOutput {
    target: String,
    statement: String,
    as_of: String,
    supersedes: NullableString,
    evidence: Vec<String>,
}

/// A required member that may still be JSON null. A missing member is refused, so the reply always
/// carries the schema's member.
#[derive(Debug)]
struct NullableString(Option<String>);

impl<'de> Deserialize<'de> for NullableString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = NullableString;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a string or null")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(NullableString(Some(value.to_owned())))
            }

            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(NullableString(Some(value)))
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(NullableString(None))
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(NullableString(None))
            }

            fn visit_some<D2: serde::Deserializer<'de>>(
                self,
                deserializer: D2,
            ) -> Result<Self::Value, D2::Error> {
                NullableString::deserialize(deserializer)
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

fn validated_judgments(
    value: &Value,
    batch: &JudgmentBatch<'_, '_>,
) -> Result<Vec<ValidatedJudgment>, SpokeReject> {
    bounded_batch(batch)?;
    let JudgmentsOutput { judgments } = decode_role(value, "synthesis")?;
    if judgments.len() > MAX_JUDGMENTS_PER_BATCH {
        return Err(refused(format!(
            "the synthesis reply carries {} judgments, more than the {MAX_JUDGMENTS_PER_BATCH} the methodology admits",
            judgments.len()
        )));
    }
    let visible_prior: BTreeSet<&str> = batch
        .current
        .iter()
        .flat_map(|current| current.evidence.iter().map(String::as_str))
        .collect();
    let mut targets = BTreeSet::new();
    let mut validated = Vec::with_capacity(judgments.len());
    for (position, judgment) in judgments.into_iter().enumerate() {
        let index = position as u32;
        if judgment.target.trim().is_empty() {
            return Err(refused(format!("judgment {index} carries no target")));
        }
        if judgment.statement.trim().is_empty() {
            return Err(refused(format!("judgment {index} carries no statement")));
        }
        if judgment.as_of.trim().is_empty() {
            return Err(refused(format!("judgment {index} carries no as_of date")));
        }
        if !targets.insert(judgment.target.clone()) {
            return Err(refused(format!(
                "judgment {index} repeats target {:?} in one batch",
                judgment.target
            )));
        }
        if judgment.evidence.is_empty() || judgment.evidence.len() > MAX_JUDGMENT_EVIDENCE {
            return Err(refused(format!(
                "judgment {index} cites {} items, one to {MAX_JUDGMENT_EVIDENCE} is the bound",
                judgment.evidence.len()
            )));
        }
        let mut cited = Vec::with_capacity(judgment.evidence.len());
        let mut seen = BTreeSet::new();
        for id in &judgment.evidence {
            if !seen.insert(id.clone()) {
                return Err(refused(format!(
                    "judgment {index} cites item {id} more than once"
                )));
            }
            let Some(item) = batch.admitted.iter().find(|item| item.item.item_id() == id) else {
                return Err(refused(format!(
                    "judgment {index} cites {id}, which is not a settled item of this Mind"
                )));
            };
            let from_batch = batch
                .settled_in_run
                .iter()
                .any(|item| item.item.item_id() == id);
            if !from_batch && !visible_prior.contains(id.as_str()) {
                return Err(refused(format!(
                    "judgment {index} cites {id}, which is not a batch item or a current judgment's citation"
                )));
            }
            cited.push(item);
        }
        let current = batch
            .current
            .iter()
            .find(|current| current.target == judgment.target)
            .map(|current| CurrentTarget {
                id: current.id.clone(),
                statement: current.statement.clone(),
            });
        if let Some(supersedes) = judgment.supersedes.0.as_deref() {
            let Some(superseded) = batch
                .current
                .iter()
                .find(|current| current.id == supersedes)
            else {
                return Err(refused(format!(
                    "judgment {index} supersedes {supersedes}, which is not a current judgment"
                )));
            };
            if superseded.target != judgment.target {
                return Err(refused(format!(
                    "judgment {index} supersedes another target's judgment"
                )));
            }
        }
        let repeats_current = current
            .as_ref()
            .is_some_and(|current| current.statement == judgment.statement);
        let run_evidenced = judgment.evidence.iter().any(|id| {
            batch
                .settled_in_run
                .iter()
                .any(|item| item.item.item_id() == id)
        });
        if !repeats_current && judgment.supersedes.0.is_none() {
            if let Some(current) = &current {
                return Err(refused(format!(
                    "judgment {index} changes target {:?} without superseding {}",
                    judgment.target, current.id
                )));
            }
        }
        // A change needs its date now; a repeat defers it, because only a reviewed change writes a
        // record and a repeat the reviewer leaves alone appends nothing.
        let (as_of_pointer, as_of_refusal) =
            match judgment_date_span(&cited, &judgment.as_of, batch.pins) {
                Ok(pointer) => (Some(pointer), None),
                Err(reject) if repeats_current => (None, Some(reject.message)),
                Err(reject) => return Err(reject),
            };
        validated.push(ValidatedJudgment {
            index,
            target: judgment.target,
            statement: judgment.statement,
            as_of: judgment.as_of,
            as_of_pointer,
            as_of_refusal,
            supersedes: judgment.supersedes.0,
            evidence: judgment.evidence,
            current,
            repeats_current,
            run_evidenced,
        });
    }
    Ok(validated)
}

fn reviewed_judgments(
    value: &Value,
    judgments: &[ValidatedJudgment],
) -> Result<Vec<ReviewedJudgment>, SpokeReject> {
    let outcomes = match_reviewer(
        value,
        judgments.len(),
        false,
        |_| JUDGMENT_KIND,
        |index| &judgments[index].statement,
    )?;
    let mut reviewed = Vec::with_capacity(judgments.len());
    for (judgment, outcome) in judgments.iter().cloned().zip(outcomes) {
        let statement = outcome.text;
        let unchanged = judgment
            .current
            .as_ref()
            .is_some_and(|current| current.statement == statement);
        let supersedes = if unchanged {
            judgment.supersedes.clone()
        } else {
            judgment
                .supersedes
                .clone()
                .or_else(|| judgment.current.as_ref().map(|current| current.id.clone()))
        };
        if outcome.action != ReviewAction::Reject && !unchanged {
            if !judgment.run_evidenced {
                return Err(refused(format!(
                    "judgment {} changes target {:?} but cites no item settled in this run",
                    judgment.index, judgment.target
                )));
            }
            if judgment.as_of_pointer.is_none() {
                return Err(refused(format!(
                    "judgment {} changes target {:?}, but {}",
                    judgment.index,
                    judgment.target,
                    judgment
                        .as_of_refusal
                        .as_deref()
                        .unwrap_or("its date does not resolve in the cited evidence")
                )));
            }
        }
        reviewed.push(ReviewedJudgment {
            judgment,
            action: outcome.action,
            statement,
            supersedes,
            unchanged,
            reason: outcome.reason,
        });
    }
    Ok(reviewed)
}

/// Locate a judgment's `as_of` inside a cited item's fact spans or a cited document's validated
/// receipt date, never at a partial number. The returned pointer names the document version and
/// digest the date was cut from, so the stored provenance can be byte-verified.
fn judgment_date_span(
    cited: &[&JudgmentItem],
    as_of: &str,
    pins: &[PinnedDocument<'_>],
) -> Result<DatePointer, SpokeReject> {
    if as_of.trim().is_empty() {
        return Err(refused("the judgment carries no as_of date"));
    }
    for item in cited {
        let pinned = |document_id: &str, version: u64| {
            pins.iter()
                .any(|pin| pin.document_id == document_id && pin.version == version)
        };
        for fact in item.item.facts() {
            if !pinned(&fact.document_id, fact.version) {
                return Err(refused(
                    "a cited item's document is not pinned for its date",
                ));
            }
        }
        for date in item.dates() {
            if !pinned(&date.document_id, date.version) {
                return Err(refused(
                    "a cited item's date document is not pinned for its date",
                ));
            }
        }
    }
    let mut seen = false;
    let mut non_edge_seen = false;
    for pin in pins {
        let mut allowed: Vec<(u64, u64)> = Vec::new();
        for item in cited {
            for fact in item.item.facts() {
                if fact.document_id == pin.document_id && fact.version == pin.version {
                    allowed.push((fact.byte_start, fact.byte_end));
                }
            }
            for date in item.dates() {
                if date.document_id == pin.document_id && date.version == pin.version {
                    allowed.push((date.date.byte_start, date.date.byte_end));
                }
            }
        }
        if allowed.is_empty() {
            continue;
        }
        pinned(pin.bytes, pin.digest)?;
        for start in occurrence_offsets(pin.bytes, as_of) {
            seen = true;
            if numeric_edge(pin.bytes, start, as_of) {
                continue;
            }
            non_edge_seen = true;
            let end = start + as_of.len();
            if allowed
                .iter()
                .any(|(low, high)| start as u64 >= *low && end as u64 <= *high)
            {
                return Ok(DatePointer {
                    document_id: pin.document_id.to_owned(),
                    version: pin.version,
                    digest: pin.digest.to_owned(),
                    span: AccessQuote {
                        text: as_of.to_owned(),
                        byte_start: start as u64,
                        byte_end: end as u64,
                    },
                });
            }
        }
    }
    if !seen {
        return Err(refused(
            "the as_of date does not occur in the cited evidence",
        ));
    }
    if !non_edge_seen {
        return Err(refused("the as_of date is part of a longer number"));
    }
    Err(refused(
        "the as_of date is not written inside a cited fact span or its document date",
    ))
}

fn judgment_identity(
    key: RunKey<'_>,
    batch_ordinal: u32,
    target: &str,
) -> Result<String, SpokeReject> {
    let digest = lifted(jcs_sha256_hex(&json!({
        "space_id": key.space_id,
        "requester": key.requester,
        "run_id": key.run_id,
        "batch": batch_ordinal,
        "target": target,
        "leg": "judgments",
    })))?;
    Ok(format!("cog_{}", &digest[..32]))
}

fn judgment_record(
    mind: &Mind,
    key: RunKey<'_>,
    batch_ordinal: u32,
    record_id: &str,
    judgment: &ReviewedJudgment,
    admitted: &[JudgmentItem],
) -> Result<Value, SpokeReject> {
    let carrier = mind.carrier_entry_id();
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
    let mut evidence = Vec::with_capacity(judgment.judgment.evidence.len());
    for id in &judgment.judgment.evidence {
        let Some(item) = admitted.iter().find(|item| item.item.item_id() == id) else {
            return Err(refused(format!(
                "the judgment cites {id}, which is not a settled item of this Mind"
            )));
        };
        let kind = match item.item.family() {
            ItemFamily::Memory => "memory_record",
            ItemFamily::Knowledge => "knowledge_entry",
        };
        evidence.push(reference(kind, id));
    }
    let Some(pointer) = &judgment.judgment.as_of_pointer else {
        return Err(internal_reject(
            "a settled judgment carries no date pointer",
        ));
    };
    let mut metadata = json!({
        "run_id": key.run_id,
        "batch": batch_ordinal,
        "as_of": &judgment.judgment.as_of,
        "statement": judgment.statement,
        "as_of_span": {
            "document_id": &pointer.document_id,
            "version": pointer.version,
            "digest": &pointer.digest,
            "byte_start": pointer.span.byte_start,
            "byte_end": pointer.span.byte_end,
        },
    });
    if let Some(supersedes) = &judgment.supersedes {
        metadata["supersedes"] = json!(supersedes);
    }
    Ok(json!({
        "kind": "belief",
        "order": 1,
        "record_id": record_id,
        "holder": reference("knowledge_entry", carrier),
        "target": {
            "carrier": reference("knowledge_entry", carrier),
            "target_id": &judgment.judgment.target,
            "kind": "proposition",
        },
        "assessor": reference("principal", key.requester),
        "assessor_role": "holder_self_report",
        "basis": { "kind": "evidence", "evidence": evidence },
        "assessment_context": { "context_id": mind.row().id.as_str() },
        "assessed_at": now,
        "effective_at": now,
        "view": "current",
        "q": {
            "value": 1.0,
            "assertion": "belief_attribution",
            "method": JUDGMENT_METHOD,
            "calibration": "uncalibrated",
        },
        "extensions": { "mindcore": metadata },
    }))
}

fn reference(kind: &str, id: &str) -> Value {
    json!({ "kind": kind, "namespace": "mindcore", "id": id })
}

fn judgment_item_value(item: &JudgmentItem) -> Value {
    let facts = item
        .item
        .facts()
        .iter()
        .zip(item.item.fact_texts())
        .map(|(fact, text)| {
            let document_date = item
                .dates()
                .iter()
                .find(|date| date.document_id == fact.document_id && date.version == fact.version)
                .map(|date| date.date.text.as_str());
            json!({
                "text": clip(text, MAX_FACT_TEXT_BYTES),
                "document_id": &fact.document_id,
                "version": fact.version,
                "document_date": document_date,
            })
        })
        .collect::<Vec<_>>();
    json!({
        "id": item.item.item_id(),
        "family": item.item.family(),
        "text": item.item.text(),
        "as_of": item.item.as_of(),
        "facts": facts,
    })
}

fn current_judgment_value(judgment: &CurrentJudgment) -> Value {
    json!({
        "id": &judgment.id,
        "target": &judgment.target,
        "statement": &judgment.statement,
        "as_of": &judgment.as_of,
        "facts": judgment
            .fact_texts
            .iter()
            .map(|text| clip(text, MAX_FACT_TEXT_BYTES))
            .collect::<Vec<_>>(),
        "evidence": &judgment.evidence,
    })
}
