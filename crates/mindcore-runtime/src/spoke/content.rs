//! D1–D15 and Y04: captures, candidates, retained records, recall, profiles
//! and the receipt channel.
//!
//! Mutations that project a file (record, consumed candidate, profile) stage
//! their effect, pending receipt and durable intent in the caller's transaction
//! and report [`MemoryStage::JournalPending`]; the caller commits, publishes and
//! then settles. Captures own no projection, so they commit their receipt here.

use chrono::{DateTime, Utc};
use serde_json::{json, Map, Number, Value};
use spoke_operations::{
    validate_memory_candidates_list, validate_memory_candidates_review, validate_memory_capture,
    validate_memory_recall, validate_memory_records_create, validate_memory_records_list,
    validate_memory_records_update, SpokeRejectCode, SpokeResult,
};
use spoke_schemas::data::memory_candidate::PlacementScope;
use spoke_schemas::{
    MemoryCandidatesDismissRequest, MemoryCandidatesDismissResponse, MemoryCandidatesGetRequest,
    MemoryCandidatesGetResponse, MemoryCandidatesListRequest, MemoryCandidatesListResponse,
    MemoryCandidatesReviewRequest, MemoryCandidatesReviewResponse, MemoryCaptureRequest,
    MemoryCaptureResponse, MemoryGrant, MemoryProfileGetRequest, MemoryProfileGetResponse,
    MemoryProfileUpdateRequest, MemoryProfileUpdateResponse, MemoryRecallRequest,
    MemoryRecallResponse, MemoryReceiptsGetRequest, MemoryReceiptsGetResponse,
    MemoryRecordsCreateRequest, MemoryRecordsCreateResponse, MemoryRecordsDeleteRequest,
    MemoryRecordsDeleteResponse, MemoryRecordsGetRequest, MemoryRecordsGetResponse,
    MemoryRecordsListRequest, MemoryRecordsListResponse, MemoryRecordsPromoteRequest,
    MemoryRecordsPromoteResponse, MemoryRecordsUpdateRequest, MemoryRecordsUpdateResponse,
    Principal, RetainedRecord,
};
use std::collections::HashMap;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::{SpaceId, SubjectId};
use mindcore_base::ir::wire::{memory_candidate_from_wire, memory_record_from_wire};
use mindcore_base::ir::{
    CandidateSelection, CandidateState, MemoryCandidateIr, MemoryGrantRow, MemoryJournalRow,
    MemoryProfileRow, MemoryRecordIr, MemoryRepository, PlacementSelection, ReceiptRead,
    ReceiptState, RecordSelection, RecordState, ReviewReceiptIr,
};
use mindcore_base::knowledge::SOURCE_ANCHOR_REQUIRED;

use crate::spoke::admission::{self, Admission, Coverage, Op, Scope};
use crate::spoke::effects;
use crate::spoke::policy;
use crate::spoke::project;
use crate::spoke::reject::{settle, unsettled, AResult, Reject};
use crate::spoke::wire;
use crate::spoke::{bump, mint, principal_id, recorded_failure, MemoryAdapter, MemoryStage, Tx};

fn validated(result: SpokeResult<()>) -> AResult<()> {
    match result {
        SpokeResult::Ok(()) => Ok(()),
        SpokeResult::Reject(reject) => Err(Reject::terminal(reject.code, reject.message)),
    }
}

/// Run canonical Write Lint over content staged into a Memory row.
fn lint_review_content(content: &Value) -> AResult<()> {
    let violations = mindcore_base::write_lint::lint_memory_content(content);
    if violations.is_empty() {
        return Ok(());
    }
    let report = mindcore_base::write_lint::WriteLintReport::from_violations(violations);
    let violations =
        serde_json::to_value(&report.violations).unwrap_or_else(|_| Value::Array(Vec::new()));
    Err(
        Reject::terminal(SpokeRejectCode::InvalidInput, "write failed lint checks")
            .detail(
                "code",
                Value::String(mindcore_base::write_lint::WRITE_LINT_FAILED.to_owned()),
            )
            .detail("violations", violations),
    )
}

/// The content object normalized to the retained-record wire shape: original
/// subtrees preserved, no `null` members invented.
pub(crate) fn content_wire(value: &Value) -> AResult<Value> {
    let object = wire::object(value, "content")?;
    let mut out = Map::new();
    out.insert(
        "text".to_string(),
        Value::String(wire::required(object, "text")?.to_string()),
    );
    if let Some(structured) = object.get("structured") {
        out.insert("structured".to_string(), structured.clone());
    }
    if let Some(Value::Array(records)) = object.get("cognition") {
        out.insert("cognition".to_string(), Value::Array(records.clone()));
    }
    Ok(Value::Object(out))
}

/// The provenance of one written record.
///
/// `anchor` is the capture's required extension anchor: when the request supplies no explicit
/// `anchors`, this becomes the record's one traceable source. A record written by another path
/// passes `None` and keeps only what the caller supplied.
fn provenance_value(
    object: &Map<String, Value>,
    principal: &str,
    now: chrono::DateTime<Utc>,
    anchor: Option<&Value>,
) -> AResult<Value> {
    let supplied = match object.get("anchors") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(anchors)) => anchors.clone(),
        // A non-array `anchors` value cannot carry the validated capture anchor; accepting it
        // would store a candidate the later PAC gate treats as unanchored.
        Some(_) => {
            return Err(Reject::invalid(
                "request carries a non-array anchors value; anchors must be an array",
            ))
        }
    };
    // Every supplied anchor is validated with the wire's own anchor rule before it can reach a
    // stored provenance: an invalid element refuses the request (and, for a batch, the whole
    // batch) instead of surfacing later as a per-item candidate failure.
    for (index, supplied) in supplied.iter().enumerate() {
        if let Err(error) = mindcore_base::ir::wire::validate_anchor(supplied) {
            return Err(Reject::invalid(format!(
                "request anchor {index} is invalid: {error}"
            )));
        }
    }
    let mut anchors = supplied;
    if let Some(anchor) = anchor {
        // The capture's validated extension anchor is required, so an explicit list can only add
        // to it: it is appended once and never displaces what the caller supplied.
        if !anchors.iter().any(|existing| existing == anchor) {
            anchors.push(anchor.clone());
        }
    }
    Ok(json!({
        "source_context_ids": wire::strings(object, "source_context_ids")?,
        "anchors": anchors,
        "captured_by": principal,
        "captured_at": policy::timestamp(now),
    }))
}

/// The `mindcore` extension namespace a capture's anchor rides in.
const ANCHOR_NAMESPACE: &str = "mindcore";

/// The typed provenance kinds a capture anchor declares under `extensions.mindcore`.
const DOCUMENT_SPAN: &str = "document_span";
const CONVERSATION_REF: &str = "conversation_ref";
const MANUAL_NOTE: &str = "manual_note";

fn anchor_required() -> Reject {
    Reject::invalid(
        "memory.capture request carries no source anchor: \
         extensions.mindcore.source_id and quote_span are required",
    )
    .detail("reason", Value::String(SOURCE_ANCHOR_REQUIRED.to_string()))
}

fn provenance_invalid(message: impl Into<String>) -> Reject {
    Reject::invalid(message).detail("reason", Value::String("PROVENANCE_INVALID".to_string()))
}

/// The byte range a `document_span` quote span declares: `{start, end}` or
/// `{byte_start, byte_end}` with unsigned integer coordinates and `start <= end`. Extra members
/// (a full document anchor's `document_ref`/`version`/`section_id`/`span_digest`, or an ingest
/// claim's `as_of`/`facts`) ride beside the coordinates; an object with no valid coordinate pair
/// is refused rather than stored as a quotation.
fn quote_span_coordinates(quote_span: &Value) -> Option<(u64, u64)> {
    let object = quote_span.as_object()?;
    let (start, end) = if object.contains_key("byte_start") || object.contains_key("byte_end") {
        (
            object.get("byte_start").and_then(Value::as_u64)?,
            object.get("byte_end").and_then(Value::as_u64)?,
        )
    } else {
        (
            object.get("start").and_then(Value::as_u64)?,
            object.get("end").and_then(Value::as_u64)?,
        )
    };
    (start <= end).then_some((start, end))
}

/// A non-empty string member a typed provenance kind requires.
fn provenance_field<'a>(
    namespace: &'a Map<String, Value>,
    kind: &str,
    field: &str,
) -> AResult<&'a str> {
    namespace
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            provenance_invalid(format!(
                "extensions.mindcore.{field} must be a non-empty string for provenance_kind {kind}"
            ))
        })
}

/// Refuse file byte-span members on a non-document provenance kind: a `conversation_ref` or
/// `manual_note` anchor names no file bytes and never fabricates a `byte_start`/`byte_end`.
fn refuse_file_span(namespace: &Map<String, Value>, kind: &str) -> AResult<()> {
    for field in [
        "source_id",
        "quote_span",
        "byte_start",
        "byte_end",
        "start",
        "end",
    ] {
        if namespace.contains_key(field) {
            return Err(provenance_invalid(format!(
                "extensions.mindcore.{field} is not allowed for provenance_kind {kind}: it names no file byte span"
            )));
        }
    }
    Ok(())
}

/// The anchor a capture must declare, typed by `extensions.mindcore.provenance_kind`:
///
/// - `document_span` (the default when the kind is absent): `source_id` and a structured
///   `quote_span` with coordinates. The closed anchor type spells the byte range `span`, so the
///   promised `quote_span` key rides beside it in the `mindcore` namespace — a consumer reads the
///   persisted `source_id` and `quote_span` without knowing a second spelling.
/// - `conversation_ref`: `conversation_id`, `turn_id` and `message_id`, stored under
///   `source_id` `conversation:<conversation_id>` with no file byte span.
/// - `manual_note`: `author_id` and `note`, stored under `source_id` `manual:<author_id>` with no
///   file byte span.
///
/// The capture stores the anchor in the record's `provenance.anchors`, which is the carrier the
/// cognition proposal check reads; a capture missing or misdeclaring its anchor is refused and
/// stores nothing.
fn capture_anchor<K>(extensions: Option<&HashMap<K, Map<String, Value>>>) -> AResult<Value>
where
    K: std::hash::Hash + Eq + std::ops::Deref<Target = String>,
{
    let Some(namespace) = extensions.and_then(|extensions| {
        extensions
            .iter()
            .find(|(key, _)| key.as_str() == ANCHOR_NAMESPACE)
            .map(|(_, member)| member)
    }) else {
        return Err(anchor_required());
    };
    let kind = match namespace.get("provenance_kind") {
        None => DOCUMENT_SPAN,
        Some(Value::String(kind)) => kind.as_str(),
        Some(_) => {
            return Err(provenance_invalid(
                "extensions.mindcore.provenance_kind must be a string: document_span, conversation_ref or manual_note",
            ))
        }
    };
    let kind = if kind == MANUAL_NOTE
        && namespace
            .get("source_id")
            .and_then(Value::as_str)
            .is_some_and(|id| !id.is_empty())
        && namespace
            .get("quote_span")
            .and_then(quote_span_coordinates)
            .is_some()
    {
        DOCUMENT_SPAN
    } else {
        kind
    };
    match kind {
        DOCUMENT_SPAN => {
            let source_id = namespace
                .get("source_id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or_else(anchor_required)?;
            let quote_span = namespace
                .get("quote_span")
                .filter(|span| span.is_object())
                .ok_or_else(anchor_required)?;
            let (start, end) = quote_span_coordinates(quote_span).ok_or_else(|| {
                provenance_invalid(
                    "extensions.mindcore.quote_span must declare a byte range: start/end or byte_start/byte_end with start <= end",
                )
            })?;
            let mut extensions = Map::new();
            extensions.insert(
                ANCHOR_NAMESPACE.to_string(),
                json!({ "quote_span": quote_span }),
            );
            Ok(json!({
                "schema_version": 1,
                "source_id": source_id,
                "span": { "start": start, "end": end },
                "extensions": extensions,
            }))
        }
        CONVERSATION_REF => {
            refuse_file_span(namespace, CONVERSATION_REF)?;
            let conversation_id =
                provenance_field(namespace, CONVERSATION_REF, "conversation_id")?;
            let turn_id = provenance_field(namespace, CONVERSATION_REF, "turn_id")?;
            let message_id = provenance_field(namespace, CONVERSATION_REF, "message_id")?;
            Ok(json!({
                "schema_version": 1,
                "source_id": format!("conversation:{conversation_id}"),
                "extensions": { ANCHOR_NAMESPACE: {
                    "provenance_kind": CONVERSATION_REF,
                    "conversation_id": conversation_id,
                    "turn_id": turn_id,
                    "message_id": message_id,
                }},
            }))
        }
        MANUAL_NOTE => {
            refuse_file_span(namespace, MANUAL_NOTE)?;
            let author_id = provenance_field(namespace, MANUAL_NOTE, "author_id")?;
            let note = provenance_field(namespace, MANUAL_NOTE, "note")?;
            Ok(json!({
                "schema_version": 1,
                "source_id": format!("manual:{author_id}"),
                "extensions": { ANCHOR_NAMESPACE: {
                    "provenance_kind": MANUAL_NOTE,
                    "author_id": author_id,
                    "note": note,
                }},
            }))
        }
        other => Err(provenance_invalid(format!(
            "extensions.mindcore.provenance_kind {other:?} is not supported: expected document_span, conversation_ref or manual_note"
        ))),
    }
}

pub(crate) fn placement_wire(scope: &Scope) -> Value {
    project::placement_body(&scope.ir())
}

fn extensions_wire(object: &Map<String, Value>) -> AResult<Value> {
    match object.get("extensions") {
        None | Some(Value::Null) => Ok(Value::Object(Map::new())),
        Some(Value::Object(map)) => Ok(Value::Object(map.clone())),
        Some(_) => Err(Reject::invalid("extensions must be an object")),
    }
}

/// Request-level extensions forwarded to every staged batch candidate, without duplicating the
/// `mindcore.batch` envelope across each candidate. If removing `batch` empties the `mindcore`
/// namespace, that empty namespace object is omitted.
fn batch_extensions_wire(object: &Map<String, Value>) -> AResult<Value> {
    let mut extensions = match object.get("extensions") {
        None | Some(Value::Null) => return Ok(Value::Object(Map::new())),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Err(Reject::invalid("extensions must be an object")),
    };
    let remove_namespace = match extensions.get_mut(ANCHOR_NAMESPACE) {
        Some(Value::Object(namespace)) => {
            namespace.remove("batch").is_some() && namespace.is_empty()
        }
        _ => false,
    };
    if remove_namespace {
        extensions.remove(ANCHOR_NAMESPACE);
    }
    Ok(Value::Object(extensions))
}

fn record_from_wire(wire_value: Value) -> AResult<MemoryRecordIr> {
    let (_, record) = memory_record_from_wire(wire_value)?;
    Ok(record)
}

fn candidate_from_wire(wire_value: Value) -> AResult<MemoryCandidateIr> {
    let (_, candidate) = memory_candidate_from_wire(wire_value)?;
    Ok(candidate)
}

fn grant_revisions(rows: &[MemoryGrantRow]) -> Vec<(String, i64)> {
    rows.iter()
        .map(|row| (row.grant_id.clone(), row.revision.as_i64().unwrap_or(0)))
        .collect()
}

/// The §6.12 read selection plus the provenance filter a read names.
pub(crate) fn read_selection(
    object: &Map<String, Value>,
) -> AResult<(PlacementSelection, Option<Vec<String>>)> {
    let selection = wire::selection(object, "selection")?.ir();
    let filter = wire::PlacementSelectionWire::filter(object, "filter")?;
    Ok((selection, filter))
}

/// One review decision, reduced to what the write path needs.
enum Decision {
    Promote {
        kind: Option<String>,
        content: Option<Value>,
    },
    Fragment {
        items: Vec<(String, Value)>,
    },
    Drop,
}

impl Decision {
    const fn outcome(&self) -> &'static str {
        match self {
            Self::Promote { .. } => "promoted",
            Self::Fragment { .. } => "fragmented",
            Self::Drop => "dropped",
        }
    }
}

fn decision_of(value: &Value) -> AResult<Decision> {
    let decision = wire::object(value, "decision")?;
    match wire::required(decision, "action")? {
        "promote" => {
            wire::closed(
                decision,
                "action",
                &["kind", "content_override"],
                "decision",
            )?;
            let kind = wire::optional(decision, "kind")?;
            let content = match decision.get("content_override") {
                None | Some(Value::Null) => None,
                Some(content) => Some(content_wire(content)?),
            };
            Ok(Decision::Promote { kind, content })
        }
        "fragment" => {
            wire::closed(decision, "action", &["fragments"], "decision")?;
            let Value::Array(items) = decision
                .get("fragments")
                .ok_or_else(|| Reject::invalid("decision.fragments is required"))?
            else {
                return Err(Reject::invalid("decision.fragments must be an array"));
            };
            let mut parsed = Vec::with_capacity(items.len());
            for item in items {
                let item = wire::object(item, "decision.fragments[]")?;
                wire::closed(item, "", &["kind", "content"], "decision.fragments[]")?;
                parsed.push((
                    wire::required(item, "kind")?.to_string(),
                    content_wire(
                        item.get("content")
                            .ok_or_else(|| Reject::invalid("fragment item content"))?,
                    )?,
                ));
            }
            Ok(Decision::Fragment { items: parsed })
        }
        "drop" => {
            wire::closed(decision, "action", &["rationale"], "decision")?;
            Ok(Decision::Drop)
        }
        _ => Err(Reject::invalid(
            "decision must be promote, fragment or drop",
        )),
    }
}

impl MemoryAdapter {
    pub async fn capture(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: Value,
    ) -> SpokeResult<MemoryStage> {
        settle(
            self.capture_body(tx, principal, request)
                .await
                .map(|captured| captured.0),
        )
    }

    /// §7.11 capture that also reports whether the dedup namespace already held
    /// this key's receipt: the ids are then the recorded ones, so nothing was
    /// captured now.
    pub async fn capture_with_replay(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: Value,
    ) -> SpokeResult<(MemoryStage, bool)> {
        settle(self.capture_body(tx, principal, request).await)
    }

    async fn capture_body(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        raw: Value,
    ) -> AResult<(MemoryStage, bool)> {
        let object = wire::object(&raw, "memory.capture request")?;
        let batch_member = object
            .get("extensions")
            .and_then(Value::as_object)
            .and_then(|extensions| extensions.get(ANCHOR_NAMESPACE))
            .and_then(Value::as_object)
            .is_some_and(|namespace| namespace.contains_key("batch"));
        let principal_id = principal_id(principal);
        // A batch's request-level provenance is validated once, before the typed request and
        // before any item loop: one invalid anchor or context id refuses the whole batch.
        if batch_member {
            provenance_value(object, principal_id, chrono::Utc::now(), None).map_err(|reject| {
                reject.detail(
                    "reason",
                    Value::String(crate::spoke::entry::batch::PROVENANCE_INVALID.to_string()),
                )
            })?;
        }
        let request: MemoryCaptureRequest = wire::decode(&raw, "memory.capture request")?;
        validated(validate_memory_capture(
            &request,
            policy::max_content_bytes(),
        ))?;
        let subject_id = request.subject_id.to_string();
        let placement = wire::placement(object, "capture_scope")?;
        let idempotency_key = request.idempotency_key.to_string();
        let op = Self::op(
            request.space_id.as_str(),
            principal_id,
            "memory.capture",
            Some(idempotency_key.as_str()),
            &raw,
        )?;
        let admission = Admission {
            operation: op.operation,
            space: &op.space,
            principal: principal_id,
            coverage: Coverage::Requirements(vec![
                placement.requirement("capture", subject_id.as_str())
            ]),
            issuance: None,
            subject_gate: Some(subject_id.as_str()),
            placement_gate: Some(&placement),
            freeze_gated: true,
        };
        admission::authorize(&self.repository, tx, &admission, op.now).await?;
        if let Some(receipt) = admission::probe(&self.repository, tx, &op).await? {
            return Self::replay::<MemoryCaptureResponse>(&receipt).map(|stage| (stage, true));
        }
        admission::gate(&self.repository, tx, &admission).await?;
        if batch_member {
            return self
                .capture_batch(tx, principal, object, &op, &placement, subject_id.as_str())
                .await
                .map(|stage| (stage, false));
        }
        let anchor = capture_anchor(request.extensions.as_ref().map(|extensions| &extensions.0))?;
        let content = content_wire(
            object
                .get("content")
                .ok_or_else(|| Reject::invalid("content is required"))?,
        )?;
        lint_review_content(&content)?;
        let text = content
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let kind_hint = wire::optional(object, "kind_hint")?;
        let classification = policy::classify(text.as_str(), kind_hint.as_deref());
        let mut candidate_ids: Vec<String> = Vec::new();
        if classification.disposition != "drop" {
            let candidate_id = mint("cnd");
            let kind = kind_hint.unwrap_or_else(|| "note".to_string());
            let mut candidate_wire = json!({
                "schema_version": project::SCHEMA_VERSION,
                "candidate_id": candidate_id,
                "space_id": op.space.as_str(),
                "subject_id": subject_id,
                "capture_scope": placement_wire(&placement),
                "classification": {
                    "disposition": classification.disposition,
                    "rationale_codes": classification.rationale_codes,
                },
                "provenance": provenance_value(object, principal_id, op.now, Some(&anchor))?,
                "status": "pending",
                "proposed": { "kind": kind, "content": content },
                "created_at": policy::timestamp(op.now),
                "revision": 1,
                "extensions": extensions_wire(object)?,
            });
            if let Some(occurred_at) = object.get("occurred_at").and_then(Value::as_str) {
                candidate_wire
                    .as_object_mut()
                    .expect("candidate wire is an object")
                    .insert("occurred_at".to_string(), json!(occurred_at));
            }
            let candidate = candidate_from_wire(candidate_wire)?;
            self.repository.insert_candidate(tx, &candidate).await?;
            candidate_ids.push(candidate_id);
        }
        let result = json!({
            "candidate_ids": candidate_ids,
            "classified": candidate_ids.len(),
        });
        let receipt = admission::committed_receipt(&op, &mint("rct"), result);
        self.repository.insert_receipt(tx, &receipt, None).await?;
        Self::ready::<MemoryCaptureResponse>(project::receipt_body(&receipt))
            .map(|stage| (stage, false))
    }

    pub async fn list_candidates(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: Value,
    ) -> SpokeResult<MemoryStage> {
        settle(self.list_candidates_body(tx, principal, request).await)
    }

    async fn list_candidates_body(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        raw: Value,
    ) -> AResult<MemoryStage> {
        let request: MemoryCandidatesListRequest =
            wire::decode(&raw, "memory.candidates.list request")?;
        validated(validate_memory_candidates_list(
            &request,
            policy::MAX_PAGE_SIZE_BOUND,
        ))?;
        let principal_id = principal_id(principal);
        let space = SpaceId::new(request.space_id.to_string());
        let subject_id = request.subject_id.to_string();
        let status = match request.status.as_ref() {
            Some(status) => Some(
                serde_json::to_value(status)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_string))
                    .ok_or_else(|| Reject::internal("candidate status projection"))?,
            ),
            None => None,
        };
        let now = Utc::now();
        let rows = admission::admit_mind(tx, principal_id, &space).await?;
        let wire_grants = admission::live_wire_grants(&rows, now)?;
        let base = admission::subject_requirement("review", subject_id.as_str());
        if !admission::covered(&wire_grants, principal_id, space.as_str(), now, &base) {
            return Err(Reject::not_authorized(format!(
                "principal {principal_id} holds no review grant on subject {subject_id}"
            )));
        }
        self.withhold_if_unsettled(tx, &space, subject_id.as_str())
            .await?;
        let subject = admission::subject(&self.repository, tx, &space, subject_id.as_str()).await?;
        let subject_status = subject.as_ref().map(|row| row.status.clone());
        let archived = status.is_none() && subject_status.as_deref() == Some("archived");
        let visible: Vec<MemoryCandidateIr> = if archived {
            Vec::new()
        } else {
            let selection = CandidateSelection {
                placement: PlacementSelection::SubjectAll,
                status,
            };
            self.repository
                .list_candidates(tx, &space, subject_id.as_str(), &selection)
                .await?
                .into_iter()
                .filter(|candidate| {
                    admission::covered(
                        &wire_grants,
                        principal_id,
                        space.as_str(),
                        now,
                        &admission::placement_requirement(
                            "review",
                            subject_id.as_str(),
                            &candidate.capture_scope,
                        ),
                    )
                })
                .collect()
        };
        let marker = policy::snapshot_marker(
            visible
                .iter()
                .map(|candidate| {
                    (
                        candidate.candidate_id.clone(),
                        candidate.revision.as_i64().unwrap_or(0),
                    )
                })
                .collect(),
            &grant_revisions(&rows),
            subject_status.as_deref(),
        )?;
        let scope = policy::cursor_scope(
            "memory.candidates.list",
            Some(space.as_str()),
            Some(subject_id.as_str()),
            None,
        );
        let cursor = request
            .cursor
            .as_ref()
            .map(|cursor| cursor.as_str().to_string());
        let (offset, claimed) = policy::cursor_page(cursor.as_deref(), principal_id, &scope)?;
        let (page, next) = policy::page(visible, policy::page_limit(request.limit), offset);
        let bodies: Vec<Value> = page.iter().map(project::candidate_body).collect();
        let next_cursor =
            next.map(|offset| policy::encode_cursor(principal_id, &scope, offset, &marker));
        policy::verify_cursor(claimed.as_deref(), &marker)?;
        Self::ready::<MemoryCandidatesListResponse>(
            json!({ "candidates": bodies, "next_cursor": next_cursor }),
        )
    }

    pub async fn get_candidate(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: Value,
    ) -> SpokeResult<MemoryStage> {
        settle(self.get_candidate_body(tx, principal, request).await)
    }

    async fn get_candidate_body(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        raw: Value,
    ) -> AResult<MemoryStage> {
        let request: MemoryCandidatesGetRequest =
            wire::decode(&raw, "memory.candidates.get request")?;
        let principal_id = principal_id(principal);
        let space = SpaceId::new(request.space_id.to_string());
        let candidate_id = request.candidate_id.to_string();
        let rows = admission::admit_mind(tx, principal_id, &space).await?;
        let Some(head) =
            admission::candidate_head(&self.repository, tx, &space, candidate_id.as_str()).await?
        else {
            return Err(Reject::not_found(format!("candidate {candidate_id}")));
        };
        let now = Utc::now();
        let wire_grants = admission::live_wire_grants(&rows, now)?;
        let subject_id = head.subject_id.as_str();
        if !admission::covered(
            &wire_grants,
            principal_id,
            space.as_str(),
            Utc::now(),
            &admission::placement_requirement("review", subject_id, &head.capture_scope),
        ) {
            return Err(Reject::not_found(format!("candidate {candidate_id}")));
        }
        self.withhold_if_unsettled(tx, &space, subject_id).await?;
        let Some(candidate) =
            admission::candidate(&self.repository, tx, &space, candidate_id.as_str()).await?
        else {
            return Err(Reject::not_found(format!("candidate {candidate_id}")));
        };
        Self::ready::<MemoryCandidatesGetResponse>(
            json!({ "candidate": project::candidate_body(&candidate) }),
        )
    }

    pub async fn review_candidate(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: Value,
    ) -> SpokeResult<MemoryStage> {
        settle(self.review_body(tx, principal, request).await)
    }

    async fn review_body(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        raw: Value,
    ) -> AResult<MemoryStage> {
        let request: MemoryCandidatesReviewRequest =
            wire::decode(&raw, "memory.candidates.review request")?;
        validated(validate_memory_candidates_review(&request))?;
        let object = wire::object(&raw, "memory.candidates.review request")?;
        let candidate_id = request.candidate_id.to_string();
        let expected_revision = Number::from(request.expected_revision.get());
        let idempotency_key = request.idempotency_key.to_string();
        let decision = decision_of(
            object
                .get("decision")
                .ok_or_else(|| Reject::invalid("decision is required"))?,
        )?;
        let principal_id = principal_id(principal);
        let op = Self::op(
            request.space_id.as_str(),
            principal_id,
            "memory.candidates.review",
            Some(idempotency_key.as_str()),
            &raw,
        )?;
        let admission = Admission {
            operation: op.operation,
            space: &op.space,
            principal: principal_id,
            coverage: Coverage::Candidate {
                candidate_id: candidate_id.as_str(),
                capabilities: &["review", "records_write"],
            },
            issuance: None,
            subject_gate: None,
            placement_gate: None,
            freeze_gated: true,
        };
        self.consume::<MemoryCandidatesReviewResponse>(
            tx,
            &op,
            &admission,
            candidate_id.as_str(),
            &expected_revision,
            Some(&decision),
        )
        .await
    }

    pub async fn dismiss_candidate(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: Value,
    ) -> SpokeResult<MemoryStage> {
        settle(self.dismiss_body(tx, principal, request).await)
    }

    async fn dismiss_body(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        raw: Value,
    ) -> AResult<MemoryStage> {
        let request: MemoryCandidatesDismissRequest =
            wire::decode(&raw, "memory.candidates.dismiss request")?;
        let candidate_id = request.candidate_id.to_string();
        let expected_revision = Number::from(request.expected_revision.get());
        let idempotency_key = request.idempotency_key.to_string();
        let principal_id = principal_id(principal);
        let op = Self::op(
            request.space_id.as_str(),
            principal_id,
            "memory.candidates.dismiss",
            Some(idempotency_key.as_str()),
            &raw,
        )?;
        let admission = Admission {
            operation: op.operation,
            space: &op.space,
            principal: principal_id,
            coverage: Coverage::Candidate {
                candidate_id: candidate_id.as_str(),
                capabilities: &["review"],
            },
            issuance: None,
            subject_gate: None,
            placement_gate: None,
            freeze_gated: true,
        };
        self.consume::<MemoryCandidatesDismissResponse>(
            tx,
            &op,
            &admission,
            candidate_id.as_str(),
            &expected_revision,
            None,
        )
        .await
    }

    pub async fn create_record(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: Value,
    ) -> SpokeResult<MemoryStage> {
        settle(self.create_record_body(tx, principal, request).await)
    }

    async fn create_record_body(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        raw: Value,
    ) -> AResult<MemoryStage> {
        let request: MemoryRecordsCreateRequest =
            wire::decode(&raw, "memory.records.create request")?;
        validated(validate_memory_records_create(
            &request,
            policy::max_content_bytes(),
        ))?;
        let object = wire::object(&raw, "memory.records.create request")?;
        let principal_id = principal_id(principal);
        let subject_id = request.subject_id.to_string();
        let scope = wire::placement(object, "scope")?;
        let idempotency_key = request.idempotency_key.to_string();
        let op = Self::op(
            request.space_id.as_str(),
            principal_id,
            "memory.records.create",
            Some(idempotency_key.as_str()),
            &raw,
        )?;
        let admission = Admission {
            operation: op.operation,
            space: &op.space,
            principal: principal_id,
            coverage: Coverage::Requirements(vec![
                scope.requirement("records_write", subject_id.as_str())
            ]),
            issuance: None,
            subject_gate: Some(subject_id.as_str()),
            placement_gate: Some(&scope),
            freeze_gated: true,
        };
        admission::authorize(&self.repository, tx, &admission, op.now).await?;
        if let Some(receipt) = admission::probe(&self.repository, tx, &op).await? {
            return Self::replay::<MemoryRecordsCreateResponse>(&receipt);
        }
        admission::gate(&self.repository, tx, &admission).await?;
        let record_id = mint("rec");
        let content = content_wire(
            object
                .get("content")
                .ok_or_else(|| Reject::invalid("content is required"))?,
        )?;
        lint_review_content(&content)?;
        let kind = wire::required(object, "kind")?.to_string();
        let mut record_wire = json!({
            "schema_version": project::SCHEMA_VERSION,
            "record_id": record_id,
            "space_id": op.space.as_str(),
            "subject_id": subject_id,
            "kind": kind,
            "content": content,
            "scope": placement_wire(&scope),
            "provenance": provenance_value(object, principal_id, op.now, None)?,
            "created_at": policy::timestamp(op.now),
            "updated_at": policy::timestamp(op.now),
            "revision": 1,
            "extensions": extensions_wire(object)?,
        });
        if let Some(occurred_at) = object.get("occurred_at").and_then(Value::as_str) {
            record_wire
                .as_object_mut()
                .expect("record wire is an object")
                .insert("occurred_at".to_string(), json!(occurred_at));
        }
        let record = record_from_wire(record_wire)?;
        self.repository.insert_record(tx, &record).await?;
        let effect = effects::record_effect(&record, None)?;
        let result = json!({ "record_id": record.record_id, "revision": 1 });
        let receipt_id = mint("rct");
        self.stage_journal(
            tx,
            &op,
            subject_id.as_str(),
            &receipt_id,
            vec![effect],
            &result,
        )
        .await
    }

    pub async fn get_record(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: Value,
    ) -> SpokeResult<MemoryStage> {
        settle(self.get_record_body(tx, principal, request).await)
    }

    async fn get_record_body(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        raw: Value,
    ) -> AResult<MemoryStage> {
        let request: MemoryRecordsGetRequest = wire::decode(&raw, "memory.records.get request")?;
        let principal_id = principal_id(principal);
        let space = SpaceId::new(request.space_id.to_string());
        let record_id = request.record_id.to_string();
        let now = Utc::now();
        let rows = admission::admit_mind_at(tx, principal_id, &space, now).await?;
        let wire_grants = admission::live_wire_grants(&rows, now)?;
        let Some(body) = self
            .admitted_record(tx, principal_id, &space, &wire_grants, now, &record_id)
            .await?
        else {
            return Err(Reject::not_found(format!("record {record_id}")));
        };
        Self::ready::<MemoryRecordsGetResponse>(body)
    }

    /// Read several named records through the caller's one transaction under one admission.
    ///
    /// The Mind admission and the caller's live grants are read once for the whole set, and each
    /// id then makes its own record decision — an absent, unreadable or tombstoned-without-admin
    /// id is simply `None` in its slot, the fixed answer [`Self::get_record`] conceals behind
    /// `NOT_FOUND`, while any other refusal fails the batch. Read-only; nothing is written.
    pub async fn get_records(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        space_id: &str,
        record_ids: &[String],
    ) -> SpokeResult<Vec<Option<MemoryRecordsGetResponse>>> {
        settle(
            self.get_records_body(tx, principal, space_id, record_ids)
                .await,
        )
    }

    async fn get_records_body(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        space_id: &str,
        record_ids: &[String],
    ) -> AResult<Vec<Option<MemoryRecordsGetResponse>>> {
        let principal_id = principal_id(principal);
        let space = SpaceId::new(space_id.to_string());
        let now = Utc::now();
        let rows = admission::admit_mind_at(tx, principal_id, &space, now).await?;
        let wire_grants = admission::live_wire_grants(&rows, now)?;
        let mut answers = Vec::with_capacity(record_ids.len());
        for record_id in record_ids {
            let body = self
                .admitted_record(tx, principal_id, &space, &wire_grants, now, record_id)
                .await?;
            answers.push(match body {
                Some(body) => Some(project::typed::<MemoryRecordsGetResponse>(body)?),
                None => None,
            });
        }
        Ok(answers)
    }

    /// One record's body under an admission the caller already read: the same head, scope,
    /// tombstone and withholding decisions [`Self::get_record`] makes, or `None` where that read
    /// conceals the record behind `NOT_FOUND`.
    async fn admitted_record(
        &self,
        tx: &mut Tx<'_>,
        principal_id: &str,
        space: &SpaceId,
        wire_grants: &[MemoryGrant],
        now: DateTime<Utc>,
        record_id: &str,
    ) -> AResult<Option<Value>> {
        let Some(head) = admission::record_head(&self.repository, tx, space, record_id).await?
        else {
            return Ok(None);
        };
        let subject_id = head.subject_id.as_str();
        let scope = Scope::from(&head.scope);
        let reads = admission::covered(
            wire_grants,
            principal_id,
            space.as_str(),
            now,
            &scope.requirement("records_read", subject_id),
        ) || admission::covered(
            wire_grants,
            principal_id,
            space.as_str(),
            now,
            &scope.requirement("recall", subject_id),
        );
        let tombstoned = head.tombstoned;
        let admin = admission::covered(
            wire_grants,
            principal_id,
            space.as_str(),
            now,
            &admission::subject_requirement("admin", subject_id),
        );
        if !reads || (tombstoned && !admin) {
            return Ok(None);
        }
        self.withhold_if_unsettled(tx, space, subject_id).await?;
        let Some(record) = admission::record(&self.repository, tx, space, record_id).await? else {
            return Ok(None);
        };
        Ok(Some(json!({ "record": project::record_body(&record) })))
    }

    pub async fn list_records(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: Value,
    ) -> SpokeResult<MemoryStage> {
        settle(self.list_records_body(tx, principal, request).await)
    }

    async fn list_records_body(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        raw: Value,
    ) -> AResult<MemoryStage> {
        wire::reject_cognition_filter(&raw)?;
        let request: MemoryRecordsListRequest = wire::decode(&raw, "memory.records.list request")?;
        validated(validate_memory_records_list(
            &request,
            policy::MAX_PAGE_SIZE_BOUND,
        ))?;
        let object = wire::object(&raw, "memory.records.list request")?;
        let principal_id = principal_id(principal);
        let space = SpaceId::new(request.space_id.to_string());
        let subject_id = request.subject_id.to_string();
        let (placement, filter) = read_selection(object)?;
        let kinds = request.kinds.clone();
        let include_tombstoned = request.include_tombstoned;
        let now = Utc::now();
        let rows = admission::admit_mind(tx, principal_id, &space).await?;
        let wire_grants = admission::live_wire_grants(&rows, now)?;
        let list = admission::covered(
            &wire_grants,
            principal_id,
            space.as_str(),
            now,
            &admission::selection_requirement("records_read", subject_id.as_str(), &placement),
        );
        let recall = admission::covered(
            &wire_grants,
            principal_id,
            space.as_str(),
            now,
            &admission::selection_requirement("recall", subject_id.as_str(), &placement),
        );
        if !list && !recall {
            return Err(Reject::not_authorized(format!(
                "principal {principal_id} holds no read grant covering the selection"
            )));
        }
        if include_tombstoned
            && !admission::covered(
                &wire_grants,
                principal_id,
                space.as_str(),
                now,
                &admission::subject_requirement("admin", subject_id.as_str()),
            )
        {
            return Err(Reject::not_authorized(
                "include_tombstoned requires an admin grant on the subject",
            ));
        }
        self.withhold_if_unsettled(tx, &space, subject_id.as_str())
            .await?;
        let subject = admission::subject(&self.repository, tx, &space, subject_id.as_str()).await?;
        let subject_status = subject.as_ref().map(|row| row.status.clone());
        let selection = RecordSelection {
            placement,
            provenance_filter: filter,
            kinds,
            include_tombstoned,
        };
        let visible: Vec<MemoryRecordIr> = self
            .repository
            .list_records(tx, &space, subject_id.as_str(), &selection)
            .await?
            .into_iter()
            .filter(|record| {
                let scope = Scope::from(&record.scope);
                admission::covered(
                    &wire_grants,
                    principal_id,
                    space.as_str(),
                    now,
                    &scope.requirement("records_read", subject_id.as_str()),
                ) || admission::covered(
                    &wire_grants,
                    principal_id,
                    space.as_str(),
                    now,
                    &scope.requirement("recall", subject_id.as_str()),
                )
            })
            .collect();
        let marker = policy::snapshot_marker(
            visible
                .iter()
                .map(|record| {
                    (
                        record.record_id.clone(),
                        record.revision.as_i64().unwrap_or(0),
                    )
                })
                .collect(),
            &grant_revisions(&rows),
            subject_status.as_deref(),
        )?;
        let scope = policy::cursor_scope(
            "memory.records.list",
            Some(space.as_str()),
            Some(subject_id.as_str()),
            None,
        );
        let cursor = request
            .cursor
            .as_ref()
            .map(|cursor| cursor.as_str().to_string());
        let (offset, claimed) = policy::cursor_page(cursor.as_deref(), principal_id, &scope)?;
        let total = visible.len() as u64;
        let (page, next) = policy::page(visible, policy::page_limit(request.limit), offset);
        let bodies: Vec<Value> = page.iter().map(project::record_body).collect();
        let next_cursor =
            next.map(|offset| policy::encode_cursor(principal_id, &scope, offset, &marker));
        policy::verify_cursor(claimed.as_deref(), &marker)?;
        Self::ready::<MemoryRecordsListResponse>(json!({
            "records": bodies,
            "total_authorized": total,
            "next_cursor": next_cursor,
        }))
    }

    pub async fn update_record(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: Value,
    ) -> SpokeResult<MemoryStage> {
        settle(self.update_record_body(tx, principal, request).await)
    }

    async fn update_record_body(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        raw: Value,
    ) -> AResult<MemoryStage> {
        let request: MemoryRecordsUpdateRequest =
            wire::decode(&raw, "memory.records.update request")?;
        validated(validate_memory_records_update(
            &request,
            policy::max_content_bytes(),
        ))?;
        let object = wire::object(&raw, "memory.records.update request")?;
        let principal_id = principal_id(principal);
        let space_id = wire::required(object, "space_id")?.to_string();
        let record_id = wire::required(object, "record_id")?.to_string();
        let expected_revision = Number::from(wire::revision(object, "expected_revision")?);
        let idempotency_key = wire::required(object, "idempotency_key")?.to_string();
        let op = Self::op(
            space_id.as_str(),
            principal_id,
            "memory.records.update",
            Some(idempotency_key.as_str()),
            &raw,
        )?;
        let admission = Admission {
            operation: op.operation,
            space: &op.space,
            principal: principal_id,
            coverage: Coverage::Record {
                record_id: record_id.as_str(),
                capabilities: &["records_write"],
                target: None,
            },
            issuance: None,
            subject_gate: None,
            placement_gate: None,
            freeze_gated: true,
        };
        admission::authorize(&self.repository, tx, &admission, op.now).await?;
        if let Some(receipt) = admission::probe(&self.repository, tx, &op).await? {
            return Self::replay::<MemoryRecordsUpdateResponse>(&receipt);
        }
        let Some(current) =
            admission::record(&self.repository, tx, &op.space, record_id.as_str()).await?
        else {
            return Err(Reject::not_found(format!("record {record_id}")));
        };
        let subject_id = current.subject_id.to_string();
        let record_scope = Scope::from(&current.scope);
        let gated = Admission {
            operation: op.operation,
            space: &op.space,
            principal: principal_id,
            coverage: admission.coverage,
            issuance: None,
            subject_gate: Some(subject_id.as_str()),
            placement_gate: Some(&record_scope),
            freeze_gated: true,
        };
        admission::gate(&self.repository, tx, &gated).await?;
        if matches!(current.state, RecordState::Tombstoned { .. }) {
            return Err(Reject::terminal(
                SpokeRejectCode::InvalidStatusTransition,
                format!("record {record_id} is tombstoned"),
            ));
        }
        if current.revision != expected_revision {
            return Err(Reject::terminal(
                SpokeRejectCode::RevisionConflict,
                format!("record {record_id} is at revision {}", current.revision),
            ));
        }
        let prior = effects::record_effect(&current, None)?;
        let mut next = project::record_body(&current);
        let members = next
            .as_object_mut()
            .expect("record projection is an object");
        if let Some(content) = object.get("content") {
            let normalized = content_wire(content)?;
            lint_review_content(&normalized)?;
            members.insert("content".to_string(), normalized);
        }
        if let Some(kind) = object.get("kind").and_then(Value::as_str) {
            members.insert("kind".to_string(), json!(kind));
        }
        members.insert("updated_at".to_string(), json!(policy::timestamp(op.now)));
        members.insert("revision".to_string(), json!(bump(&current.revision)));
        let updated = record_from_wire(next)?;
        if !self
            .repository
            .update_record(tx, &updated, &current.revision)
            .await?
        {
            return Err(Reject::terminal(
                SpokeRejectCode::RevisionConflict,
                "record revision changed while the update was written",
            ));
        }
        let effect = effects::record_effect(
            &updated,
            Some(effects::projection_digest(
                &effects::record_target(&record_id),
                prior
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )?),
        )?;
        let result = json!({ "record_id": record_id, "revision": updated.revision });
        let receipt_id = mint("rct");
        self.stage_journal(
            tx,
            &op,
            subject_id.as_str(),
            &receipt_id,
            vec![effect],
            &result,
        )
        .await
    }

    pub async fn promote_record(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: Value,
    ) -> SpokeResult<MemoryStage> {
        settle(self.promote_body(tx, principal, request).await)
    }

    async fn promote_body(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        raw: Value,
    ) -> AResult<MemoryStage> {
        let request: MemoryRecordsPromoteRequest =
            wire::decode(&raw, "memory.records.promote request")?;
        let object = wire::object(&raw, "memory.records.promote request")?;
        let principal_id = principal_id(principal);
        let record_id = request.record_id.to_string();
        let expected_revision = Number::from(request.expected_revision.get());
        let target = wire::placement(object, "target_scope")?;
        let op = Self::op(
            request.space_id.as_str(),
            principal_id,
            "memory.records.promote",
            Some(request.idempotency_key.as_str()),
            &raw,
        )?;
        let admission = Admission {
            operation: op.operation,
            space: &op.space,
            principal: principal_id,
            coverage: Coverage::Record {
                record_id: record_id.as_str(),
                capabilities: &["promote", "records_write"],
                target: Some(&target),
            },
            issuance: None,
            subject_gate: None,
            placement_gate: None,
            freeze_gated: true,
        };
        admission::authorize(&self.repository, tx, &admission, op.now).await?;
        if let Some(receipt) = admission::probe(&self.repository, tx, &op).await? {
            return Self::replay::<MemoryRecordsPromoteResponse>(&receipt);
        }
        admission::gate(&self.repository, tx, &admission).await?;
        let Some(current) =
            admission::record(&self.repository, tx, &op.space, record_id.as_str()).await?
        else {
            return Err(Reject::not_found(format!("record {record_id}")));
        };
        let subject_id = current.subject_id.to_string();
        let source_scope = Scope::from(&current.scope);
        if let Some(subject) =
            admission::subject(&self.repository, tx, &op.space, subject_id.as_str()).await?
        {
            admission::require_write_allowed(&subject, &[&source_scope, &target])?;
        } else {
            return Err(Reject::not_found(format!("subject {subject_id}")));
        }
        if current.revision != expected_revision {
            return Err(Reject::terminal(
                SpokeRejectCode::RevisionConflict,
                format!("record {record_id} is at revision {}", current.revision),
            ));
        }
        let prior = effects::record_effect(&current, None)?;
        let revision = if current.scope == target.ir() {
            current.revision.clone()
        } else {
            let mut next = project::record_body(&current);
            let members = next
                .as_object_mut()
                .expect("record projection is an object");
            members.insert("scope".to_string(), placement_wire(&target));
            members.insert("updated_at".to_string(), json!(policy::timestamp(op.now)));
            members.insert("revision".to_string(), json!(bump(&current.revision)));
            let updated = record_from_wire(next)?;
            if !self
                .repository
                .update_record(tx, &updated, &current.revision)
                .await?
            {
                return Err(Reject::terminal(
                    SpokeRejectCode::RevisionConflict,
                    "record revision changed while the promotion was written",
                ));
            }
            updated.revision.clone()
        };
        let result = json!({
            "record_id": record_id,
            "revision": revision,
            "scope": placement_wire(&target),
        });
        if revision == current.revision {
            let receipt = admission::committed_receipt(&op, &mint("rct"), result);
            self.repository.insert_receipt(tx, &receipt, None).await?;
            return Self::ready::<MemoryRecordsPromoteResponse>(project::receipt_body(&receipt));
        }
        let updated = admission::record(&self.repository, tx, &op.space, record_id.as_str())
            .await?
            .ok_or_else(|| Reject::not_found(format!("record {record_id}")))?;
        let effect = effects::record_effect(
            &updated,
            Some(effects::projection_digest(
                &effects::record_target(&record_id),
                prior
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )?),
        )?;
        let receipt_id = mint("rct");
        self.stage_journal(
            tx,
            &op,
            subject_id.as_str(),
            &receipt_id,
            vec![effect],
            &result,
        )
        .await
    }

    pub async fn delete_record(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: Value,
    ) -> SpokeResult<MemoryStage> {
        settle(self.delete_body(tx, principal, request).await)
    }

    async fn delete_body(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        raw: Value,
    ) -> AResult<MemoryStage> {
        let request: MemoryRecordsDeleteRequest =
            wire::decode(&raw, "memory.records.delete request")?;
        let object = wire::object(&raw, "memory.records.delete request")?;
        let principal_id = principal_id(principal);
        let record_id = request.record_id.to_string();
        let expected_revision = Number::from(request.expected_revision.get());
        let reason = wire::optional(object, "reason")?;
        let op = Self::op(
            request.space_id.as_str(),
            principal_id,
            "memory.records.delete",
            Some(request.idempotency_key.as_str()),
            &raw,
        )?;
        let admission = Admission {
            operation: op.operation,
            space: &op.space,
            principal: principal_id,
            coverage: Coverage::Record {
                record_id: record_id.as_str(),
                capabilities: &["records_write"],
                target: None,
            },
            issuance: None,
            subject_gate: None,
            placement_gate: None,
            freeze_gated: true,
        };
        admission::authorize(&self.repository, tx, &admission, op.now).await?;
        if let Some(receipt) = admission::probe(&self.repository, tx, &op).await? {
            return Self::replay::<MemoryRecordsDeleteResponse>(&receipt);
        }
        let Some(current) =
            admission::record(&self.repository, tx, &op.space, record_id.as_str()).await?
        else {
            return Err(Reject::not_found(format!("record {record_id}")));
        };
        let subject_id = current.subject_id.to_string();
        let record_scope = Scope::from(&current.scope);
        let gated = Admission {
            operation: op.operation,
            space: &op.space,
            principal: principal_id,
            coverage: admission.coverage,
            issuance: None,
            subject_gate: Some(subject_id.as_str()),
            placement_gate: Some(&record_scope),
            freeze_gated: true,
        };
        admission::gate(&self.repository, tx, &gated).await?;
        // A durable intent for this subject may still owe its own projection: tombstoning now
        // would let that intent republish pre-deletion bytes over the tombstone.
        self.withhold_if_unsettled(tx, &op.space, subject_id.as_str())
            .await?;
        if matches!(current.state, RecordState::Tombstoned { .. }) {
            return Err(Reject::terminal(
                SpokeRejectCode::InvalidStatusTransition,
                format!("record {record_id} is tombstoned"),
            ));
        }
        if current.revision != expected_revision {
            return Err(Reject::terminal(
                SpokeRejectCode::RevisionConflict,
                format!("record {record_id} is at revision {}", current.revision),
            ));
        }
        let prior = effects::record_effect(&current, None)?;
        let mut next = project::record_body(&current);
        let members = next
            .as_object_mut()
            .expect("record projection is an object");
        members.insert("content".to_string(), json!({ "text": "" }));
        members.remove("import_ref");
        let mut tombstone = json!({
            "deleted_at": policy::timestamp(op.now),
            "deleted_by": principal_id,
        });
        if let Some(reason) = &reason {
            tombstone
                .as_object_mut()
                .expect("tombstone is an object")
                .insert("reason".to_string(), json!(reason));
        }
        members.insert("tombstone".to_string(), tombstone);
        members.insert("updated_at".to_string(), json!(policy::timestamp(op.now)));
        members.insert("revision".to_string(), json!(bump(&current.revision)));
        let updated = record_from_wire(next)?;
        if !self
            .repository
            .update_record(tx, &updated, &current.revision)
            .await?
        {
            return Err(Reject::terminal(
                SpokeRejectCode::RevisionConflict,
                "record revision changed while the tombstone was written",
            ));
        }
        let _ = mindcore_sqlite::vectors::delete_record_vectors(&mut **tx, &record_id).await;
        let effect = effects::record_effect(
            &updated,
            Some(effects::projection_digest(
                &effects::record_target(&record_id),
                prior
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )?),
        )?;
        let result = json!({
            "record_id": record_id,
            "tombstoned": true,
        });
        let receipt_id = mint("rct");
        self.stage_journal(
            tx,
            &op,
            subject_id.as_str(),
            &receipt_id,
            vec![effect],
            &result,
        )
        .await
    }

    pub async fn recall(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: Value,
    ) -> SpokeResult<MemoryStage> {
        settle(self.recall_body(tx, principal, request, Utc::now()).await)
    }

    pub(crate) async fn recall_at(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: Value,
        now: chrono::DateTime<Utc>,
    ) -> SpokeResult<MemoryStage> {
        settle(self.recall_body(tx, principal, request, now).await)
    }

    /// Return the subject's live, ACL- and withholding-admitted records for `scope`,
    /// ordered deterministically by `created_at DESC, record_id ASC`.
    pub(crate) async fn admitted_live_records(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        space_id: &str,
        subject_id: &str,
        scope: &PlacementScope,
    ) -> SpokeResult<Vec<RetainedRecord>> {
        settle(
            self.admitted_live_records_body(tx, principal, space_id, subject_id, scope)
                .await,
        )
    }

    async fn admitted_live_records_body(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        space_id: &str,
        subject_id: &str,
        scope: &PlacementScope,
    ) -> AResult<Vec<RetainedRecord>> {
        let selection_wire = match scope {
            PlacementScope::Shared => json!({ "selection": { "mode": "shared_only" } }),
            PlacementScope::Context(context_id) => json!({
                "selection": {
                    "mode": "selected_contexts",
                    "context_ids": [context_id],
                    "include_shared": true,
                }
            }),
        };
        let selection_object = wire::object(&selection_wire, "absorb placement selection")?;
        let (placement, filter) = read_selection(selection_object)?;
        let space = SpaceId::new(space_id.to_string());
        let principal_id = principal_id(principal);
        let (_, _, mut records) = self
            .load_admitted_live_records(
                tx,
                principal_id,
                &space,
                subject_id,
                placement,
                filter,
                Utc::now(),
            )
            .await?;
        records.sort_by(|left, right| {
            right
                .created_at
                .cmp(&left.created_at)
                .then_with(|| left.record_id.cmp(&right.record_id))
        });
        records
            .iter()
            .map(|record| {
                serde_json::from_value(project::record_body(record)).map_err(|error| {
                    Reject::internal(format!("admitted record did not decode: {error}"))
                })
            })
            .collect()
    }

    /// Single authorization path shared by `recall_body` and `admitted_live_records`:
    /// admission, recall coverage, unsettled-intent withholding, archived-subject check,
    /// and per-record grant filtering.
    #[allow(clippy::too_many_arguments)]
    async fn load_admitted_live_records(
        &self,
        tx: &mut Tx<'_>,
        principal_id: &str,
        space: &SpaceId,
        subject_id: &str,
        placement: PlacementSelection,
        filter: Option<Vec<String>>,
        now: DateTime<Utc>,
    ) -> AResult<(Vec<MemoryGrantRow>, Option<String>, Vec<MemoryRecordIr>)> {
        let rows = admission::admit_mind_at(tx, principal_id, space, now).await?;
        let wire_grants = admission::live_wire_grants(&rows, now)?;
        if !admission::covered(
            &wire_grants,
            principal_id,
            space.as_str(),
            now,
            &admission::selection_requirement("recall", subject_id, &placement),
        ) {
            return Err(Reject::not_authorized(format!(
                "principal {principal_id} holds no recall grant covering the selection"
            )));
        }
        self.withhold_if_unsettled(tx, space, subject_id).await?;
        let subject = admission::subject(&self.repository, tx, space, subject_id).await?;
        let subject_status = subject.as_ref().map(|row| row.status.clone());
        let archived = subject_status.as_deref() == Some("archived");
        let selection = RecordSelection {
            placement,
            provenance_filter: filter,
            kinds: Vec::new(),
            include_tombstoned: false,
        };
        let records: Vec<MemoryRecordIr> = if archived {
            Vec::new()
        } else {
            self.repository
                .list_records(tx, space, subject_id, &selection)
                .await?
                .into_iter()
                .filter(|record| {
                    let scope = Scope::from(&record.scope);
                    admission::covered(
                        &wire_grants,
                        principal_id,
                        space.as_str(),
                        now,
                        &scope.requirement("recall", subject_id),
                    )
                })
                .collect()
        };
        Ok((rows, subject_status, records))
    }

    async fn recall_body(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        raw: Value,
        now: chrono::DateTime<Utc>,
    ) -> AResult<MemoryStage> {
        wire::reject_cognition_filter(&raw)?;
        let request: MemoryRecallRequest = wire::decode(&raw, "memory.recall request")?;
        validated(validate_memory_recall(
            &request,
            policy::MAX_PAGE_SIZE_BOUND,
        ))?;
        let object = wire::object(&raw, "memory.recall request")?;
        let principal_id = principal_id(principal);
        let space = SpaceId::new(request.space_id.to_string());
        let subject_id = request.subject_id.to_string();
        let (placement, filter) = read_selection(object)?;
        let (rows, subject_status, records) = self
            .load_admitted_live_records(
                tx,
                principal_id,
                &space,
                subject_id.as_str(),
                placement,
                filter,
                now,
            )
            .await?;
        let terms = request
            .query
            .as_deref()
            .map(policy::query_terms)
            .unwrap_or_default();
        let mut ranked: Vec<(usize, &MemoryRecordIr)> = records
            .iter()
            .map(|record| (policy::recall_score(&record_text(record), &terms), record))
            .collect();
        ranked.sort_by(|(left_score, left), (right_score, right)| {
            right_score
                .cmp(left_score)
                .then_with(|| right.created_at.cmp(&left.created_at))
                .then_with(|| left.record_id.cmp(&right.record_id))
        });
        let marker = policy::snapshot_marker(
            records
                .iter()
                .map(|record| {
                    (
                        record.record_id.clone(),
                        record.revision.as_i64().unwrap_or(0),
                    )
                })
                .collect(),
            &grant_revisions(&rows),
            subject_status.as_deref(),
        )?;
        let scope = policy::cursor_scope(
            "memory.recall",
            Some(space.as_str()),
            Some(subject_id.as_str()),
            None,
        );
        let cursor = request
            .cursor
            .as_ref()
            .map(|cursor| cursor.as_str().to_string());
        let (offset, claimed) = policy::cursor_page(cursor.as_deref(), principal_id, &scope)?;
        policy::verify_cursor(claimed.as_deref(), &marker)?;
        let total = ranked.len() as u64;
        let start = usize::try_from(offset)
            .unwrap_or(ranked.len())
            .min(ranked.len());
        let remaining = &ranked[start..];
        let max_items = request.budget.max_items.get();
        let max_bytes = request.budget.max_bytes.map(|bound| bound.get());
        let mut bodies = Vec::new();
        let mut bytes = 0u64;
        let mut overflow_record_id = None;
        for (_, record) in remaining {
            if bodies.len() as u64 >= max_items {
                overflow_record_id = Some(record.record_id.clone());
                break;
            }
            let body = project::record_body(record);
            if let Some(budget) = max_bytes {
                let size = u64::try_from(body["content"].to_string().len()).unwrap_or(u64::MAX);
                if bytes.saturating_add(size) > budget {
                    overflow_record_id = Some(record.record_id.clone());
                    if bodies.is_empty() {
                        bodies.push(body);
                    }
                    break;
                }
                bytes = bytes.saturating_add(size);
            }
            bodies.push(body);
        }
        let consumed = start + bodies.len();
        let truncated = consumed < ranked.len();
        let next_cursor = truncated
            .then(|| policy::encode_cursor(principal_id, &scope, consumed as u64, &marker));
        Self::ready::<MemoryRecallResponse>(json!({
            "records": bodies,
            "total_authorized": total,
            "truncated": truncated,
            "overflow_record_id": overflow_record_id,
            "next_cursor": next_cursor,
            "engine_policy_version": policy::ENGINE_POLICY_VERSION,
        }))
    }

    pub async fn get_profile(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: Value,
    ) -> SpokeResult<MemoryStage> {
        settle(self.get_profile_body(tx, principal, request).await)
    }

    async fn get_profile_body(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        raw: Value,
    ) -> AResult<MemoryStage> {
        let request: MemoryProfileGetRequest = wire::decode(&raw, "memory.profile.get request")?;
        let principal_id = principal_id(principal);
        let space = SpaceId::new(request.space_id.to_string());
        let subject_id = request.subject_id.to_string();
        let rows = admission::admit_mind(tx, principal_id, &space).await?;
        if !admission::profile_visible(
            &rows,
            principal_id,
            space.as_str(),
            subject_id.as_str(),
            Utc::now(),
        ) {
            return Err(Reject::not_authorized(format!(
                "principal {principal_id} holds no profile-visible grant on subject {subject_id}"
            )));
        }
        self.withhold_if_unsettled(tx, &space, subject_id.as_str())
            .await?;
        let kinds: Vec<String> = request.profile_kinds.clone();
        let profiles = self
            .repository
            .list_profiles(tx, &space, subject_id.as_str(), &kinds)
            .await?;
        let bodies: Vec<Value> = profiles.iter().map(project::profile_body).collect();
        Self::ready::<MemoryProfileGetResponse>(json!({ "profiles": bodies }))
    }

    pub async fn update_profile(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: Value,
    ) -> SpokeResult<MemoryStage> {
        settle(self.update_profile_body(tx, principal, request).await)
    }

    async fn update_profile_body(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        raw: Value,
    ) -> AResult<MemoryStage> {
        let request: MemoryProfileUpdateRequest =
            wire::decode(&raw, "memory.profile.update request")?;
        let object = wire::object(&raw, "memory.profile.update request")?;
        let principal_id = principal_id(principal);
        let subject_id = request.subject_id.to_string();
        let profile_kind = request.profile_kind.to_string();
        let document = object
            .get("document")
            .cloned()
            .ok_or_else(|| Reject::invalid("document is required"))?;
        let expected = object
            .get("expected_revision")
            .and_then(Value::as_u64)
            .map(Number::from);
        let op = Self::op(
            request.space_id.as_str(),
            principal_id,
            "memory.profile.update",
            Some(request.idempotency_key.as_str()),
            &raw,
        )?;
        let admission = Admission {
            operation: op.operation,
            space: &op.space,
            principal: principal_id,
            coverage: Coverage::Requirements(vec![admission::subject_requirement(
                "profile_write",
                subject_id.as_str(),
            )]),
            issuance: None,
            subject_gate: Some(subject_id.as_str()),
            placement_gate: None,
            freeze_gated: true,
        };
        admission::authorize(&self.repository, tx, &admission, op.now).await?;
        if let Some(receipt) = admission::probe(&self.repository, tx, &op).await? {
            return Self::replay::<MemoryProfileUpdateResponse>(&receipt);
        }
        admission::gate(&self.repository, tx, &admission).await?;
        let kinds = [profile_kind.clone()];
        let existing = self
            .repository
            .list_profiles(tx, &op.space, subject_id.as_str(), &kinds)
            .await?
            .into_iter()
            .next();
        let revision = match existing {
            Some(current) => {
                if expected.as_ref() != Some(&current.revision) {
                    return Err(Reject::terminal(
                        SpokeRejectCode::RevisionConflict,
                        format!(
                            "profile {profile_kind} of subject {subject_id} is at revision {}",
                            current.revision
                        ),
                    ));
                }
                let mut updated = current.clone();
                updated.document = document;
                updated.updated_by = CallerId::new(principal_id);
                updated.updated_at = policy::timestamp(op.now);
                updated.revision = bump(&current.revision);
                if !self
                    .repository
                    .update_profile(tx, &updated, &current.revision)
                    .await?
                {
                    return Err(Reject::terminal(
                        SpokeRejectCode::RevisionConflict,
                        "profile revision changed while the document was written",
                    ));
                }
                updated
            }
            None => {
                if let Some(expected) = &expected {
                    return Err(Reject::terminal(
                        SpokeRejectCode::RevisionConflict,
                        format!(
                            "profile {profile_kind} of subject {subject_id} is absent (expected revision {expected})"
                        ),
                    )
                    .detail("current", json!(null)));
                }
                let row = MemoryProfileRow {
                    space_id: op.space.clone(),
                    subject_id: SubjectId::new(subject_id.as_str()),
                    profile_kind: profile_kind.clone(),
                    document,
                    updated_by: CallerId::new(principal_id),
                    revision: Number::from(1),
                    created_at: policy::timestamp(op.now),
                    updated_at: policy::timestamp(op.now),
                    extensions: Map::new(),
                };
                self.repository.insert_profile(tx, &row).await?;
                row
            }
        };
        let effect = effects::profile_effect(&revision)?;
        let result = json!({
            "profile_kind": profile_kind,
            "revision": revision.revision,
        });
        let receipt_id = mint("rct");
        self.stage_journal(
            tx,
            &op,
            subject_id.as_str(),
            &receipt_id,
            vec![effect],
            &result,
        )
        .await
    }

    pub async fn get_receipt(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: Value,
    ) -> SpokeResult<MemoryStage> {
        settle(self.get_receipt_body(tx, principal, request).await)
    }

    async fn get_receipt_body(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        raw: Value,
    ) -> AResult<MemoryStage> {
        let request: MemoryReceiptsGetRequest = wire::decode(&raw, "memory.receipts.get request")?;
        let principal_id = principal_id(principal);
        let space = SpaceId::new(request.space_id.to_string());
        let receipt_id = request.receipt_id.to_string();
        let rows = admission::admit_mind(tx, principal_id, &space).await?;
        let now = Utc::now();
        let wire_grants = admission::live_wire_grants(&rows, now)?;
        let admin = admission::covered(
            &wire_grants,
            principal_id,
            space.as_str(),
            now,
            &admission::space_requirement("admin"),
        );
        match self
            .repository
            .receipt(tx, &space, receipt_id.as_str())
            .await?
        {
            None => Err(Reject::not_found(format!("receipt {receipt_id}"))),
            Some(ReceiptRead::Retained(receipt)) => {
                if receipt.requester != principal_id && !admin {
                    return Err(Reject::not_authorized(format!(
                        "receipt {receipt_id} belongs to another requester"
                    )));
                }
                if matches!(receipt.state, ReceiptState::Pending) {
                    return Err(Reject::uncertain(format!(
                        "receipt {receipt_id} is still pending"
                    )));
                }
                Self::ready::<MemoryReceiptsGetResponse>(
                    json!({ "receipt": project::receipt_body(&receipt) }),
                )
            }
            Some(ReceiptRead::Evicted {
                requester, status, ..
            }) => {
                if requester != principal_id && !admin {
                    return Err(Reject::not_authorized(format!(
                        "receipt {receipt_id} belongs to another requester"
                    )));
                }
                Err(Reject::terminal(
                    SpokeRejectCode::ReceiptExpired,
                    format!("receipt {receipt_id} body was reclaimed"),
                )
                .detail("last_known_status", json!(status)))
            }
        }
    }

    /// §7.14/§7.15 consumption: authorize, replay, gate, stage records, scrub
    /// the candidate and leave the intent for its publisher.
    async fn consume<T: serde::de::DeserializeOwned>(
        &self,
        tx: &mut Tx<'_>,
        op: &crate::spoke::admission::Op<'_>,
        admission: &Admission<'_>,
        candidate_id: &str,
        expected_revision: &Number,
        decision: Option<&Decision>,
    ) -> AResult<MemoryStage> {
        admission::authorize(&self.repository, tx, admission, op.now).await?;
        if let Some(receipt) = admission::probe(&self.repository, tx, op).await? {
            return Self::replay::<T>(&receipt);
        }
        let Some(candidate) =
            admission::candidate(&self.repository, tx, &op.space, candidate_id).await?
        else {
            return Err(Reject::not_found(format!("candidate {candidate_id}")));
        };
        let subject_id = candidate.subject_id.to_string();
        let placement = Scope::from(&candidate.capture_scope);
        if let Some(subject) =
            admission::subject(&self.repository, tx, &op.space, subject_id.as_str()).await?
        {
            admission::require_write_allowed(&subject, &[&placement])?;
        }
        if admission::space(&self.repository, tx, &op.space)
            .await?
            .status
            == "frozen"
        {
            return Err(Reject::terminal(
                SpokeRejectCode::SpaceFrozen,
                format!(
                    "space {} is frozen; {} is outside the maintenance allowlist",
                    op.space.as_str(),
                    op.operation
                ),
            ));
        }
        if matches!(candidate.state, CandidateState::Consumed { .. }) {
            return Err(Reject::terminal(
                SpokeRejectCode::CandidateConsumed,
                format!("candidate {candidate_id} was already consumed"),
            ));
        }
        if candidate.revision != *expected_revision {
            return Err(Reject::terminal(
                SpokeRejectCode::RevisionConflict,
                format!(
                    "candidate {candidate_id} is at revision {}",
                    candidate.revision
                ),
            ));
        }
        let receipt_id = mint("rct");
        let outcome = decision.map_or("dismissed", Decision::outcome);
        let (records, record_ids) = match decision {
            Some(decision) => {
                self.stage_review_records(tx, op, &candidate, decision)
                    .await?
            }
            None => (Vec::new(), Vec::new()),
        };
        let consumed_by = json!({
            "op": op.operation,
            "receipt_id": receipt_id,
            "outcome": outcome,
            "record_ids": record_ids,
        });
        let mut effects = records;
        effects.push(
            self.consume_candidate(tx, &candidate, expected_revision, consumed_by)
                .await?,
        );
        let result = match decision {
            Some(decision) => json!({ "outcome": decision.outcome(), "record_ids": record_ids }),
            None => json!({ "candidate_id": candidate_id, "outcome": "dismissed" }),
        };
        self.stage_journal(tx, op, subject_id.as_str(), &receipt_id, effects, &result)
            .await
    }

    /// §7.15: the records one decision yields, inserted in decision order.
    async fn stage_review_records(
        &self,
        tx: &mut Tx<'_>,
        op: &crate::spoke::admission::Op<'_>,
        candidate: &MemoryCandidateIr,
        decision: &Decision,
    ) -> AResult<(Vec<Value>, Vec<String>)> {
        let (kind, content) = match &candidate.state {
            CandidateState::Pending { kind, content, .. } => (kind.clone(), content),
            CandidateState::Consumed { .. } => {
                return Err(Reject::terminal(
                    SpokeRejectCode::CandidateConsumed,
                    format!("candidate {} was already consumed", candidate.candidate_id),
                ))
            }
        };
        let mut content_members = Map::new();
        content_members.insert("text".to_string(), json!(content.text));
        if let Some(structured) = &content.structured {
            content_members.insert("structured".to_string(), structured.clone());
        }
        if let Some(cognition) = &content.cognition {
            content_members.insert("cognition".to_string(), Value::Array(cognition.clone()));
        }
        let content = Value::Object(content_members);
        let source_kind = content.get("text").map(|_| kind.clone()).unwrap_or(kind);
        let candidates: Vec<(String, Value)> = match decision {
            Decision::Promote {
                kind: override_kind,
                content: override_content,
            } => vec![(
                override_kind.clone().unwrap_or(source_kind),
                override_content.clone().unwrap_or(content),
            )],
            Decision::Fragment { items } => items.clone(),
            Decision::Drop => Vec::new(),
        };
        // Every candidate payload staged into a record runs the canonical Write Lint here, so
        // Connect absorb and review cannot bypass the facade's content gate.
        for (_, content) in &candidates {
            lint_review_content(content)?;
        }
        let mut effects = Vec::with_capacity(candidates.len());
        let mut record_ids = Vec::with_capacity(candidates.len());
        for (kind, content) in candidates {
            let record_id = mint("rec");
            let mut record_wire = json!({
                "schema_version": project::SCHEMA_VERSION,
                "record_id": record_id,
                "space_id": op.space.as_str(),
                "subject_id": candidate.subject_id.as_str(),
                "kind": kind,
                "content": content,
                "scope": placement_wire(&Scope::from(&candidate.capture_scope)),
                "provenance": {
                    "source_context_ids": candidate.provenance.source_context_ids,
                    "anchors": candidate.provenance.anchors,
                    "captured_by": candidate.provenance.captured_by,
                    "captured_at": candidate.provenance.captured_at,
                },
                "created_at": policy::timestamp(op.now),
                "updated_at": policy::timestamp(op.now),
                "revision": 1,
                "extensions": candidate.extensions,
            });
            if let Some(occurred_at) = &candidate.occurred_at {
                record_wire
                    .as_object_mut()
                    .expect("record wire is an object")
                    .insert("occurred_at".to_string(), json!(occurred_at));
            }
            let record = record_from_wire(record_wire)?;
            self.repository.insert_record(tx, &record).await?;
            effects.push(effects::record_effect(&record, None)?);
            record_ids.push(record_id);
        }
        Ok((effects, record_ids))
    }

    /// §6.7/§8.1: scrub the body, stamp the digest and outcome, bump the
    /// revision under the CAS, then project the consumed shell.
    async fn consume_candidate(
        &self,
        tx: &mut Tx<'_>,
        candidate: &MemoryCandidateIr,
        expected_revision: &Number,
        consumed_by: Value,
    ) -> AResult<Value> {
        let content = candidate_content(candidate)?;
        let digest = policy::digest(&content)?;
        let mut next = project::candidate_body(candidate);
        let members = next
            .as_object_mut()
            .expect("candidate projection is an object");
        let kind = members
            .get("proposed")
            .and_then(|proposed| proposed.get("kind"))
            .cloned()
            .unwrap_or_else(|| json!("note"));
        members.insert("status".to_string(), json!("consumed"));
        members.insert("proposed".to_string(), json!({ "kind": kind }));
        members.insert("consumed_by".to_string(), consumed_by);
        members.insert("content_digest".to_string(), json!(digest));
        members.remove("expires_at");
        members.insert("revision".to_string(), json!(bump(&candidate.revision)));
        let updated = candidate_from_wire(next)?;
        if !self
            .repository
            .update_candidate(tx, &updated, expected_revision)
            .await?
        {
            return Err(Reject::terminal(
                SpokeRejectCode::RevisionConflict,
                format!(
                    "candidate {} revision changed while it was consumed",
                    candidate.candidate_id
                ),
            ));
        }
        effects::candidate_effect(&updated)
    }

    /// Stage the pending receipt and its durable intent; the caller publishes
    /// the effects and then settles.
    async fn stage_journal(
        &self,
        tx: &mut Tx<'_>,
        op: &crate::spoke::admission::Op<'_>,
        subject_id: &str,
        receipt_id: &str,
        targets: Vec<Value>,
        result: &Value,
    ) -> AResult<MemoryStage> {
        let now = policy::timestamp(op.now);
        let intent = MemoryJournalRow {
            seq: 0,
            receipt_id: receipt_id.to_string(),
            space_id: op.space.clone(),
            subject_id: SubjectId::new(subject_id),
            requester: CallerId::new(op.requester),
            operation: op.operation.to_string(),
            idempotency_key: op.idempotency_key.clone(),
            state: "pending".to_string(),
            targets,
            result: Some(result.clone()),
            created_at: now.clone(),
            updated_at: now,
        };
        self.repository.insert_journal_intent(tx, &intent).await?;
        let receipt = admission::pending_receipt(op, receipt_id);
        self.repository.insert_receipt(tx, &receipt, None).await?;
        Ok(MemoryStage::JournalPending {
            space: op.space.clone(),
            receipt_id: receipt_id.to_string(),
        })
    }

    /// Settle one journaled intent and its pending receipt together in a
    /// fresh caller transaction. The caller invokes this only after it has
    /// confirmed the publication of every effect target the intent staged —
    /// settlement is the point of no return: it marks the intent `applied`,
    /// scrubs its owed targets and commits the receipt under one CAS pair.
    /// A still-pending receipt reports `OUTCOME_UNCERTAIN` on poll/replay
    /// until this method commits.
    pub async fn settle_journal(
        &self,
        tx: &mut Tx<'_>,
        space: &SpaceId,
        receipt_id: &str,
    ) -> SpokeResult<Value> {
        settle(
            self.settle_journal_body(tx, space, receipt_id)
                .await
                .map_err(unsettled),
        )
    }

    async fn settle_journal_body(
        &self,
        tx: &mut Tx<'_>,
        space: &SpaceId,
        receipt_id: &str,
    ) -> AResult<Value> {
        let receipt = match self.repository.receipt(tx, space, receipt_id).await? {
            None => return Err(Reject::not_found(format!("receipt {receipt_id}"))),
            Some(ReceiptRead::Evicted { status, .. }) => {
                return Err(Reject::terminal(
                    SpokeRejectCode::ReceiptExpired,
                    format!("receipt {receipt_id} body was reclaimed"),
                )
                .detail("last_known_status", json!(status)));
            }
            Some(ReceiptRead::Retained(receipt)) => receipt,
        };
        match &receipt.state {
            ReceiptState::Committed { .. } => {
                return Ok(project::receipt_body(&receipt));
            }
            ReceiptState::Failed { error, .. } => {
                return Err(recorded_failure(error));
            }
            ReceiptState::Pending => {}
        }
        let Some(mut intent) = self
            .repository
            .journal_intent(tx, space, receipt_id)
            .await?
        else {
            return Err(Reject::invalid(format!(
                "receipt {receipt_id} has no journaled intent to settle"
            )));
        };
        if intent.state != "pending" {
            return Err(Reject::uncertain(format!(
                "journal intent for receipt {receipt_id} is {}",
                intent.state
            )));
        }
        let settled_at = policy::timestamp(Utc::now());
        intent.state = "applied".to_string();
        intent.targets = Vec::new();
        intent.updated_at = settled_at.clone();
        if !self
            .repository
            .update_journal_intent(tx, &intent, "pending")
            .await?
        {
            return Err(Reject::uncertain(format!(
                "journal intent for receipt {receipt_id} moved before settlement"
            )));
        }
        let result = intent.result.clone().unwrap_or(Value::Null);
        let settled = ReviewReceiptIr {
            state: ReceiptState::Committed {
                completed_at: settled_at,
                result,
            },
            ..*receipt
        };
        if !self
            .repository
            .update_receipt(tx, &settled, "pending", None)
            .await?
        {
            return Err(Reject::uncertain(format!(
                "receipt {receipt_id} moved before settlement"
            )));
        }
        Ok(project::receipt_body(&settled))
    }
}

/// The candidate's pending content, as the digest and the fragment source read it.
fn candidate_content(candidate: &MemoryCandidateIr) -> AResult<Value> {
    match &candidate.state {
        CandidateState::Pending { content, .. } => Ok(json!({
            "text": content.text,
            "structured": content.structured,
            "cognition": content.cognition,
        })),
        CandidateState::Consumed { .. } => Err(Reject::terminal(
            SpokeRejectCode::CandidateConsumed,
            format!("candidate {} was already consumed", candidate.candidate_id),
        )),
    }
}

/// §9.2 ranking input: the record's untrusted text, never re-interpreted.
fn record_text(record: &MemoryRecordIr) -> String {
    match &record.state {
        RecordState::Live { content, .. } => content.text.clone(),
        RecordState::Tombstoned { .. } => String::new(),
    }
}

/// One batch item's outcome under the single-item capture rules, shared by the staging branch and
/// the replay reconstruction so both answer identically.
pub(crate) enum BatchItemDisposition {
    Candidate {
        content: Value,
        kind_hint: Option<String>,
        provenance: Value,
        disposition: String,
        rationale: Vec<String>,
        occurred_at: Option<String>,
        extensions: Value,
    },
    Refused {
        code: String,
        reason: String,
    },
    Skipped {
        reason: String,
        rationale: Vec<String>,
    },
}

/// One batch candidate wire value, assembled from a validated item and the request context.
#[allow(clippy::too_many_arguments)]
fn candidate_wire(
    content: &Value,
    kind_hint: Option<&str>,
    provenance: &Value,
    disposition: &str,
    rationale: &[String],
    space: &str,
    subject_id: &str,
    capture_scope: Value,
    created_at: &str,
    occurred_at: Option<&str>,
    extensions: &Value,
) -> Value {
    let mut candidate = json!({
        "schema_version": project::SCHEMA_VERSION,
        "candidate_id": mint("cnd"),
        "space_id": space,
        "subject_id": subject_id,
        "capture_scope": capture_scope,
        "classification": {
            "disposition": disposition,
            "rationale_codes": rationale,
        },
        "provenance": provenance,
        "status": "pending",
        "proposed": {
            "kind": kind_hint.unwrap_or("note"),
            "content": content,
        },
        "created_at": created_at,
        "revision": 1,
        "extensions": extensions,
    });
    if let Some(occurred_at) = occurred_at {
        candidate
            .as_object_mut()
            .expect("candidate wire is an object")
            .insert("occurred_at".to_string(), json!(occurred_at));
    }
    candidate
}

/// Map one item-level failure into a refusal naming what broke.
fn refused(code: SpokeRejectCode, reason: impl Into<String>) -> BatchItemDisposition {
    BatchItemDisposition::Refused {
        code: code.as_str().to_owned(),
        reason: reason.into(),
    }
}

/// Validate one batch item with the delivered single-item rules and classify it.
///
/// A malformed item is a refusal naming the rule it broke, never an empty skip and never an abort
/// of the batch: the next item is still attempted (`wp1-design.md` §11.1).
pub(crate) fn batch_item_disposition(
    item: &Map<String, Value>,
    request: &Map<String, Value>,
    principal: &str,
    now: chrono::DateTime<Utc>,
) -> BatchItemDisposition {
    let source_id = item
        .get("source_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    let span = item.get("quote_span").filter(|span| span.is_object());
    let (Some(source_id), Some(span)) = (source_id, span) else {
        return refused(SpokeRejectCode::InvalidInput, SOURCE_ANCHOR_REQUIRED);
    };
    let Some((start, end)) = quote_span_coordinates(span) else {
        return refused(SpokeRejectCode::InvalidInput, "SOURCE_ANCHOR_INVALID");
    };
    let Some(raw_content) = item.get("content").and_then(Value::as_object) else {
        return refused(SpokeRejectCode::InvalidInput, "CONTENT_REQUIRED");
    };
    let content = match content_wire(&Value::Object(raw_content.clone())) {
        Ok(content) => content,
        Err(reject) => {
            let reason = reject
                .details
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| reject.message.clone());
            return BatchItemDisposition::Refused {
                code: reject.code.as_str().to_owned(),
                reason,
            };
        }
    };
    // The single-item validator over this item's own content: the cognition-content rule and the
    // per-item size bound, never only the empty request-level placeholder.
    let probe: MemoryCaptureRequest = match serde_json::from_value(json!({
        "space_id": "batch-probe",
        "subject_id": "batch-probe",
        "capture_scope": { "visibility": "shared" },
        "content": Value::Object(raw_content.clone()),
        "idempotency_key": "batch-probe",
    })) {
        Ok(probe) => probe,
        Err(_) => return refused(SpokeRejectCode::InvalidInput, "CONTENT_INVALID"),
    };
    if let SpokeResult::Reject(reject) =
        validate_memory_capture(&probe, policy::max_content_bytes())
    {
        return refused(reject.code, reject.message);
    }
    let fallback_kind = request.get("kind_hint").and_then(Value::as_str);
    let kind_hint = match item.get("kind_hint") {
        None | Some(Value::Null) => fallback_kind.map(str::to_owned),
        Some(Value::String(hint)) => Some(hint.clone()),
        Some(_) => return refused(SpokeRejectCode::InvalidInput, "KIND_HINT_INVALID"),
    };
    let occurred_at = match item.get("occurred_at") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => return refused(SpokeRejectCode::InvalidInput, "OCCURRED_AT_INVALID"),
    };
    let text = content
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let classification = policy::classify(text.as_str(), kind_hint.as_deref());
    if classification.disposition == "drop" {
        return BatchItemDisposition::Skipped {
            reason: "drop".to_owned(),
            rationale: classification
                .rationale_codes
                .iter()
                .map(|code| (*code).to_owned())
                .collect(),
        };
    }
    let rationale: Vec<String> = classification
        .rationale_codes
        .iter()
        .map(|code| (*code).to_owned())
        .collect();
    let anchor = json!({
        "schema_version": 1,
        "source_id": source_id,
        "span": { "start": start, "end": end },
        "extensions": { ANCHOR_NAMESPACE: { "quote_span": span } },
    });
    // The request's own provenance, exactly as the single-item path builds it: the request-level
    // anchors and source_context_ids are preserved, and the item's anchor is appended once.
    let provenance = match provenance_value(request, principal, now, Some(&anchor)) {
        Ok(provenance) => provenance,
        Err(reject) => {
            let reason = reject
                .details
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| reject.message.clone());
            return BatchItemDisposition::Refused {
                code: reject.code.as_str().to_owned(),
                reason,
            };
        }
    };
    // Validate the candidate shape once, with the item's own content and classification, so a
    // conversion failure is this item's refusal rather than the batch's abort and a replay can
    // reproduce it from the same pure inputs.
    let extensions = match batch_extensions_wire(request) {
        Ok(extensions) => extensions,
        Err(reject) => {
            let reason = reject
                .details
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| reject.message.clone());
            return BatchItemDisposition::Refused {
                code: reject.code.as_str().to_owned(),
                reason,
            };
        }
    };
    let probe_wire = candidate_wire(
        &content,
        kind_hint.as_deref(),
        &provenance,
        classification.disposition,
        &rationale,
        "batch-probe",
        "batch-probe",
        json!({ "visibility": "shared" }),
        &policy::timestamp(now),
        occurred_at.as_deref(),
        &extensions,
    );
    if let Err(reject) = candidate_from_wire(probe_wire) {
        let reason = reject
            .details
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| reject.message.clone());
        return BatchItemDisposition::Refused {
            code: reject.code.as_str().to_owned(),
            reason,
        };
    }
    BatchItemDisposition::Candidate {
        content,
        kind_hint,
        provenance,
        disposition: classification.disposition.to_owned(),
        rationale,
        occurred_at,
        extensions,
    }
}

impl MemoryAdapter {
    /// The additive batch capture: one request staging `n` candidates, one receipt
    /// (`wp1-design.md` §10.3).
    ///
    /// The batch member is the selector; a request without it takes the single-candidate path
    /// byte for byte. Every item carries its own anchor and is refused alone when it has none; a
    /// `drop` classification is a skip with the classifier's reason.
    #[allow(clippy::too_many_arguments)]
    async fn capture_batch(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        object: &Map<String, Value>,
        op: &Op<'_>,
        placement: &Scope,
        subject_id: &str,
    ) -> AResult<MemoryStage> {
        let namespace = object
            .get("extensions")
            .and_then(Value::as_object)
            .and_then(|extensions| extensions.get(ANCHOR_NAMESPACE))
            .and_then(Value::as_object)
            .ok_or_else(|| Reject::invalid("the batch member is not an object"))?;
        if namespace.contains_key("source_id") || namespace.contains_key("quote_span") {
            return Err(Reject::invalid(
                "a batch carries per-item anchors, never a request-level one",
            )
            .detail("reason", Value::String("BATCH_ANCHOR".to_string())));
        }
        if object.get("content") != Some(&json!({ "text": "" })) {
            return Err(Reject::invalid(
                "a batch's request-level content must be exactly {\"text\": \"\"}",
            )
            .detail(
                "reason",
                Value::String("BATCH_CONTENT_AMBIGUOUS".to_string()),
            ));
        }
        let batch = namespace
            .get("batch")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                Reject::invalid("the batch member is not an object").detail(
                    "reason",
                    Value::String(crate::spoke::entry::batch::BATCH_SHAPE.to_string()),
                )
            })?;
        // A missing or non-array `items` is a shape fault; only an empty array is "no item".
        let raw_items = match batch.get("items") {
            Some(Value::Array(items)) if items.is_empty() => {
                return Err(
                    Reject::invalid("a batch declares at least one item").detail(
                        "reason",
                        Value::String(crate::spoke::entry::batch::BATCH_EMPTY.to_string()),
                    ),
                );
            }
            Some(Value::Array(items)) => items,
            None | Some(_) => {
                return Err(Reject::invalid("a batch declares an items array").detail(
                    "reason",
                    Value::String(crate::spoke::entry::batch::BATCH_SHAPE.to_string()),
                ));
            }
        };
        let mut ids = std::collections::HashSet::with_capacity(raw_items.len());
        for item in raw_items {
            let item_id = item
                .get("item_id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty() && id.len() <= 128)
                .ok_or_else(|| {
                    Reject::invalid("every batch item names a 1–128-byte item_id").detail(
                        "reason",
                        Value::String("BATCH_IDENTITY_INVALID".to_string()),
                    )
                })?;
            if !ids.insert(item_id.to_owned()) {
                return Err(
                    Reject::invalid("item ids must be unique inside one batch").detail(
                        "reason",
                        Value::String("BATCH_IDENTITY_INVALID".to_string()),
                    ),
                );
            }
        }
        let principal_id = principal_id(principal);
        let mut items_out = Vec::with_capacity(raw_items.len());
        let mut classified = 0usize;
        for item in raw_items {
            let item = match item.as_object() {
                Some(item) => item,
                None => return Err(Reject::invalid("a batch item must be an object")),
            };
            let item_id = item
                .get("item_id")
                .and_then(Value::as_str)
                .expect("validated above")
                .to_owned();
            match batch_item_disposition(item, object, principal_id, op.now) {
                BatchItemDisposition::Refused { code, reason } => {
                    items_out.push(json!({
                        "item_id": item_id,
                        "refusal": { "code": code, "reason": reason },
                    }));
                }
                BatchItemDisposition::Skipped { reason, rationale } => {
                    items_out.push(json!({
                        "item_id": item_id,
                        "skip": { "reason": reason, "rationale": rationale },
                    }));
                }
                BatchItemDisposition::Candidate {
                    content,
                    kind_hint,
                    provenance,
                    disposition,
                    rationale,
                    occurred_at,
                    extensions,
                } => {
                    lint_review_content(&content)?;
                    let candidate_wire = candidate_wire(
                        &content,
                        kind_hint.as_deref(),
                        &provenance,
                        &disposition,
                        &rationale,
                        op.space.as_str(),
                        subject_id,
                        placement_wire(placement),
                        &policy::timestamp(op.now),
                        occurred_at.as_deref(),
                        &extensions,
                    );
                    let candidate = match candidate_from_wire(candidate_wire) {
                        Ok(candidate) => candidate,
                        Err(reject) => {
                            let reason = reject
                                .details
                                .get("reason")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                                .unwrap_or_else(|| reject.message.clone());
                            items_out.push(json!({
                                "item_id": item_id,
                                "refusal": {
                                    "code": reject.code.as_str(),
                                    "reason": reason,
                                },
                            }));
                            continue;
                        }
                    };
                    let candidate_id = candidate.candidate_id.as_str().to_owned();
                    self.repository.insert_candidate(tx, &candidate).await?;
                    classified += 1;
                    items_out.push(json!({ "item_id": item_id, "candidate_id": candidate_id }));
                }
            }
        }
        let candidate_ids: Vec<Value> = items_out
            .iter()
            .filter_map(|item| item.get("candidate_id").cloned())
            .collect();
        let result = json!({ "candidate_ids": candidate_ids, "classified": classified });
        let receipt = admission::committed_receipt(op, &mint("rct"), result);
        self.repository.insert_receipt(tx, &receipt, None).await?;
        Self::ready::<MemoryCaptureResponse>(project::receipt_body(&receipt))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(value: Value) -> Map<String, Value> {
        value.as_object().expect("object").clone()
    }

    fn ok(result: AResult<Value>, label: &str) -> Value {
        match result {
            Ok(value) => value,
            Err(reject) => panic!(
                "{label}: unexpected reject {:?}: {}",
                reject.code, reject.message
            ),
        }
    }

    fn err(result: AResult<Value>, label: &str) -> Reject {
        match result {
            Ok(value) => panic!("{label}: expected reject, got {value}"),
            Err(reject) => reject,
        }
    }

    #[test]
    fn extensions_wire_accepts_absent_null_and_object_and_rejects_other_json_types() {
        assert_eq!(ok(extensions_wire(&obj(json!({}))), "absent"), json!({}));
        assert_eq!(
            ok(extensions_wire(&obj(json!({ "extensions": null }))), "null"),
            json!({})
        );
        assert_eq!(
            ok(
                extensions_wire(&obj(json!({ "extensions": { "ns": { "k": "v" } } }))),
                "object"
            ),
            json!({ "ns": { "k": "v" } })
        );

        for bad in [
            json!([]),
            json!("text"),
            json!(42),
            json!(true),
            json!(false),
        ] {
            let reject = err(
                extensions_wire(&obj(json!({ "extensions": bad }))),
                "non-object extensions must be rejected",
            );
            assert_eq!(
                reject.code,
                SpokeRejectCode::InvalidInput,
                "bad extensions {bad:?}"
            );
        }
    }

    #[test]
    fn batch_extensions_wire_accepts_absent_null_and_object_and_rejects_other_json_types() {
        assert_eq!(
            ok(batch_extensions_wire(&obj(json!({}))), "absent"),
            json!({})
        );
        assert_eq!(
            ok(
                batch_extensions_wire(&obj(json!({ "extensions": null }))),
                "null"
            ),
            json!({})
        );
        assert_eq!(
            ok(
                batch_extensions_wire(&obj(json!({
                    "extensions": { "mindcore": { "batch": {} }, "other": { "a": 1 } }
                }))),
                "object"
            ),
            json!({ "other": { "a": 1 } })
        );

        for bad in [
            json!([]),
            json!("text"),
            json!(42),
            json!(true),
            json!(false),
        ] {
            let reject = err(
                batch_extensions_wire(&obj(json!({ "extensions": bad }))),
                "non-object batch extensions must be rejected",
            );
            assert_eq!(
                reject.code,
                SpokeRejectCode::InvalidInput,
                "bad batch extensions {bad:?}"
            );
        }
    }

    #[derive(Hash, PartialEq, Eq)]
    struct AnchorKey(String);

    impl std::ops::Deref for AnchorKey {
        type Target = String;

        fn deref(&self) -> &String {
            &self.0
        }
    }

    fn anchor_extensions(namespace: Value) -> HashMap<AnchorKey, Map<String, Value>> {
        let mut extensions = HashMap::new();
        extensions.insert(AnchorKey(ANCHOR_NAMESPACE.to_string()), obj(namespace));
        extensions
    }

    fn capture_anchor_of(namespace: Value) -> AResult<Value> {
        let extensions = anchor_extensions(namespace);
        capture_anchor(Some(&extensions))
    }

    #[test]
    fn capture_anchor_keeps_legacy_and_full_document_spans_unchanged() {
        use mindcore_base::ir::wire::validate_anchor;

        let legacy = ok(
            capture_anchor_of(json!({
                "source_id": "docs/one",
                "quote_span": { "start": 0, "end": 5 }
            })),
            "legacy document span",
        );
        assert_eq!(
            legacy,
            json!({
                "schema_version": 1,
                "source_id": "docs/one",
                "span": { "start": 0, "end": 5 },
                "extensions": { "mindcore": { "quote_span": { "start": 0, "end": 5 } } }
            })
        );
        validate_anchor(&legacy).expect("legacy anchor stays wire-valid");

        let full_span = json!({
            "document_ref": { "collection": "mind:spc_wren", "entry_id": "spec.rules" },
            "version": 2,
            "section_id": "note",
            "byte_start": 10,
            "byte_end": 40,
            "span_digest": "0123456789abcdef0123456789abcdef"
        });
        let full = ok(
            capture_anchor_of(json!({
                "provenance_kind": "document_span",
                "source_id": "docs/spec.rules",
                "quote_span": full_span.clone()
            })),
            "full document span",
        );
        assert_eq!(
            full,
            json!({
                "schema_version": 1,
                "source_id": "docs/spec.rules",
                "span": { "start": 10, "end": 40 },
                "extensions": { "mindcore": { "quote_span": full_span } }
            })
        );

        let ingest = ok(
            capture_anchor_of(json!({
                "source_id": "docs/claim",
                "quote_span": {
                    "byte_start": 4,
                    "byte_end": 9,
                    "as_of": "2026-12-27",
                    "facts": []
                }
            })),
            "ingest claim span",
        );
        assert_eq!(ingest["span"], json!({ "start": 4, "end": 9 }));
        assert_eq!(
            ingest["extensions"]["mindcore"]["quote_span"]["as_of"],
            json!("2026-12-27")
        );
    }

    #[test]
    fn capture_anchor_refuses_empty_or_non_coordinate_quote_spans() {
        for bad in [
            json!({}),
            json!({ "as_of": "2026-12-27", "facts": [] }),
            json!({ "start": 5, "end": 2 }),
            json!({ "start": 0 }),
            json!({ "byte_start": "0", "byte_end": 4 }),
            json!({ "start": -1, "end": 4 }),
            json!({ "start": 1.5, "end": 4 }),
        ] {
            let reject = err(
                capture_anchor_of(json!({
                    "source_id": "docs/one",
                    "quote_span": bad.clone()
                })),
                "invalid document quote span",
            );
            assert_eq!(
                reject.code,
                SpokeRejectCode::InvalidInput,
                "bad quote span {bad}"
            );
        }
        let missing = err(
            capture_anchor_of(json!({ "source_id": "docs/one" })),
            "missing quote span",
        );
        assert_eq!(missing.code, SpokeRejectCode::InvalidInput);
        assert_eq!(
            missing.details.get("reason").and_then(Value::as_str),
            Some(SOURCE_ANCHOR_REQUIRED)
        );
        let unknown = err(
            capture_anchor_of(json!({
                "provenance_kind": "arbitrary",
                "source_id": "docs/one",
                "quote_span": { "start": 0, "end": 4 }
            })),
            "unknown provenance kind",
        );
        assert_eq!(unknown.code, SpokeRejectCode::InvalidInput);
    }

    #[test]
    fn capture_anchor_accepts_conversation_ref_without_byte_spans() {
        use mindcore_base::ir::wire::validate_anchor;

        let anchor = ok(
            capture_anchor_of(json!({
                "provenance_kind": "conversation_ref",
                "conversation_id": "conv_42",
                "turn_id": "turn_7",
                "message_id": "msg_3"
            })),
            "conversation_ref",
        );
        assert_eq!(
            anchor,
            json!({
                "schema_version": 1,
                "source_id": "conversation:conv_42",
                "extensions": { "mindcore": {
                    "provenance_kind": "conversation_ref",
                    "conversation_id": "conv_42",
                    "turn_id": "turn_7",
                    "message_id": "msg_3"
                }}
            })
        );
        assert!(anchor.get("span").is_none());
        validate_anchor(&anchor).expect("conversation_ref anchor is wire-valid");

        for bad in [
            json!({ "provenance_kind": "conversation_ref", "conversation_id": "conv_42", "turn_id": "turn_7" }),
            json!({
                "provenance_kind": "conversation_ref",
                "conversation_id": "conv_42",
                "turn_id": " ",
                "message_id": "msg_3"
            }),
            json!({
                "provenance_kind": "conversation_ref",
                "conversation_id": "conv_42",
                "turn_id": "turn_7",
                "message_id": "msg_3",
                "byte_start": 0,
                "byte_end": 4
            }),
            json!({
                "provenance_kind": "conversation_ref",
                "conversation_id": "conv_42",
                "turn_id": "turn_7",
                "message_id": "msg_3",
                "quote_span": { "start": 0, "end": 4 }
            }),
        ] {
            let reject = err(capture_anchor_of(bad.clone()), "invalid conversation_ref");
            assert_eq!(
                reject.code,
                SpokeRejectCode::InvalidInput,
                "bad conversation_ref {bad}"
            );
        }
    }

    #[test]
    fn capture_anchor_accepts_manual_note_without_byte_spans() {
        use mindcore_base::ir::wire::validate_anchor;

        let anchor = ok(
            capture_anchor_of(json!({
                "provenance_kind": "manual_note",
                "author_id": "operator_7",
                "note": "recorded from the morning review"
            })),
            "manual_note",
        );
        assert_eq!(
            anchor,
            json!({
                "schema_version": 1,
                "source_id": "manual:operator_7",
                "extensions": { "mindcore": {
                    "provenance_kind": "manual_note",
                    "author_id": "operator_7",
                    "note": "recorded from the morning review"
                }}
            })
        );
        assert!(anchor.get("span").is_none());
        validate_anchor(&anchor).expect("manual_note anchor is wire-valid");

        for bad in [
            json!({ "provenance_kind": "manual_note", "author_id": "operator_7" }),
            json!({ "provenance_kind": "manual_note", "author_id": "operator_7", "note": "" }),
            json!({
                "provenance_kind": "manual_note",
                "author_id": "operator_7",
                "note": "kept",
                "byte_start": 0,
                "byte_end": 5
            }),
            json!({
                "provenance_kind": "manual_note",
                "author_id": "operator_7",
                "note": "kept",
                "source_id": "docs/one"
            }),
        ] {
            let reject = err(capture_anchor_of(bad.clone()), "invalid manual_note");
            assert_eq!(
                reject.code,
                SpokeRejectCode::InvalidInput,
                "bad manual_note {bad}"
            );
        }
    }
}
