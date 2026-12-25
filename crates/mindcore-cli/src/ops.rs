use std::num::{NonZeroU32, NonZeroUsize};

use chrono::{DateTime, Utc};
use mindcore_runtime::minds::MindStatus;
use mindcore_runtime::scoped_read::write_receipt_value;
use mindcore_runtime::{
    Capture, Cognition, ContextPack, KnowledgeAdoptRequest, KnowledgeEntry, KnowledgeReadPlan,
    MemoryCandidatesReviewDecision, MemoryWriteReceipt, MemoryWriteReceiptState, Mind, Recall,
    SearchHit, SpokeResult,
};
use serde_json::{json, Map, Value};

use crate::cli::ReceiptKind;
use crate::context::{access_mode_str, MindConfig};
use crate::error::CliError;

const MAX_KEY_BYTES: usize = 128;

pub struct RecallParams<'a> {
    pub subject: &'a str,
    pub selection: Value,
    pub max_items: u64,
    pub max_bytes: Option<u64>,
    pub query: Option<&'a str>,
    pub cursor: Option<&'a str>,
}

pub struct RecallContextParams<'a> {
    pub recall: RecallParams<'a>,
    pub max_tokens: NonZeroUsize,
    pub knowledge_reserve: Option<usize>,
}

pub struct CaptureParams<'a> {
    pub subject: &'a str,
    pub content: Value,
    pub context: Option<&'a str>,
    pub kind_hint: Option<&'a str>,
    pub occurred_at: Option<DateTime<Utc>>,
    pub idempotency_key: &'a str,
    pub extensions: Value,
}

pub struct WriteReceiptParams<'a> {
    pub kind: ReceiptKind,
    pub operation: Option<&'a str>,
    pub idempotency_key: Option<&'a str>,
    pub request_id: Option<&'a str>,
    pub digest: Option<&'a str>,
}

/// Validate a caller idempotency key (`1..=128` bytes, no control characters).
pub fn validate_idempotency_key(key: &str) -> Result<(), CliError> {
    if !key.is_empty() && key.len() <= MAX_KEY_BYTES && !key.chars().any(char::is_control) {
        Ok(())
    } else {
        Err(CliError::invalid_input(format!(
            "idempotency_key must be 1 to {MAX_KEY_BYTES} bytes with no control characters"
        )))
    }
}

/// Build and strictly validate `extensions` carrying `mindcore.source_id` and `mindcore.quote_span`.
pub fn build_capture_extensions(
    extensions_json: Option<&str>,
    source_id: Option<&str>,
    quote_span_json: Option<&str>,
) -> Result<Value, CliError> {
    let mut root = match extensions_json {
        Some(raw) => {
            let parsed: Value = serde_json::from_str(raw).map_err(|err| {
                CliError::invalid_input(format!("invalid --extensions-json: {err}"))
            })?;
            match parsed {
                Value::Object(map) => map,
                _ => {
                    return Err(CliError::invalid_input(
                        "--extensions-json must be a JSON object",
                    ));
                }
            }
        }
        None => Map::new(),
    };

    let mut mindcore_ns = match root.remove("mindcore") {
        Some(Value::Object(map)) => map,
        Some(_) => {
            return Err(CliError::invalid_input(
                "extensions.mindcore must be a JSON object",
            ));
        }
        None => Map::new(),
    };

    if let Some(sid) = source_id {
        mindcore_ns.insert("source_id".to_owned(), Value::String(sid.to_owned()));
    }
    if let Some(raw_span) = quote_span_json {
        let parsed: Value = serde_json::from_str(raw_span)
            .map_err(|err| CliError::invalid_input(format!("invalid --quote-span JSON: {err}")))?;
        if !parsed.is_object() {
            return Err(CliError::invalid_input(
                "--quote-span must be a JSON object (e.g. {\"byte_start\":0,\"byte_end\":12})",
            ));
        }
        mindcore_ns.insert("quote_span".to_owned(), parsed);
    }

    root.insert("mindcore".to_owned(), Value::Object(mindcore_ns));
    let value = Value::Object(root);
    validate_capture_extensions(&value)?;
    Ok(value)
}

/// Strictly require `extensions.mindcore.source_id` (non-empty string) and
/// `extensions.mindcore.quote_span` (JSON object).
pub fn validate_capture_extensions(extensions: &Value) -> Result<(), CliError> {
    let ns = extensions
        .as_object()
        .and_then(|obj| obj.get("mindcore"))
        .and_then(Value::as_object);

    let source_id_ok = ns
        .and_then(|m| m.get("source_id"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());

    let quote_span_ok = ns
        .and_then(|m| m.get("quote_span"))
        .is_some_and(Value::is_object);

    if !source_id_ok || !quote_span_ok {
        return Err(CliError::invalid_input(
            "capture requires non-empty extensions.mindcore.source_id and object extensions.mindcore.quote_span",
        ));
    }
    Ok(())
}

pub fn parse_json_object(raw: &str, label: &str) -> Result<Value, CliError> {
    let parsed: Value = serde_json::from_str(raw)
        .map_err(|err| CliError::invalid_input(format!("invalid JSON for {label}: {err}")))?;
    if !parsed.is_object() {
        return Err(CliError::invalid_input(format!(
            "{label} must be a JSON object"
        )));
    }
    Ok(parsed)
}

pub fn parse_rfc3339(raw: &str) -> Result<DateTime<Utc>, CliError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|err| CliError::invalid_input(format!("invalid RFC 3339 occurred_at: {err}")))
}

pub fn status(mind: &Mind, config: &MindConfig) -> Value {
    let mind_status = match mind.row().status {
        MindStatus::Active => "active",
        MindStatus::Frozen => "frozen",
    };
    json!({
        "tenant": config.tenant,
        "mind_id": mind.row().id.as_str(),
        "principal_id": config.principal_id,
        "access_mode": access_mode_str(mind.access_mode()),
        "mind_status": mind_status,
        "carrier_entry_id": mind.carrier_entry_id(),
        "collection": mind.row().knowledge.collection,
        "authority_root": config.authority_root.display().to_string(),
        "allow_admin_writes": config.allow_admin_writes,
    })
}

pub async fn recall_context(
    mind: &Mind,
    params: RecallContextParams<'_>,
) -> Result<Value, CliError> {
    if params.recall.max_items == 0 {
        return Err(CliError::invalid_input("max_items must be greater than 0"));
    }
    let recall = Recall {
        subject: params.recall.subject,
        selection: &params.recall.selection,
        max_items: params.recall.max_items,
        max_bytes: params.recall.max_bytes,
        query: params.recall.query,
        cursor: params.recall.cursor,
    };
    let plan = KnowledgeReadPlan {
        knowledge_reserve: params.knowledge_reserve,
        ..KnowledgeReadPlan::default()
    };
    match mind
        .recall_context_with_plan(&recall, params.max_tokens, &plan)
        .await
    {
        SpokeResult::Ok(pack) => context_pack_to_json(pack),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn recall(mind: &Mind, params: RecallParams<'_>) -> Result<Value, CliError> {
    if params.max_items == 0 {
        return Err(CliError::invalid_input("max_items must be greater than 0"));
    }
    let recall = Recall {
        subject: params.subject,
        selection: &params.selection,
        max_items: params.max_items,
        max_bytes: params.max_bytes,
        query: params.query,
        cursor: params.cursor,
    };
    match mind.recall(&recall).await {
        SpokeResult::Ok(response) => serde_json::to_value(response).map_err(|err| {
            CliError::internal(format!("failed to serialize recall response: {err}"))
        }),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn search(mind: &Mind, query: &str, limit: usize) -> Result<Value, CliError> {
    if limit == 0 {
        return Err(CliError::invalid_input("limit must be greater than 0"));
    }
    match mind.search(query, limit).await {
        SpokeResult::Ok(hits) => Ok(json!({
            "hits": hits.into_iter().map(search_hit_to_json).collect::<Vec<_>>(),
        })),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn knowledge_list(
    mind: &Mind,
    limit: Option<u32>,
    cursor: Option<&str>,
) -> Result<Value, CliError> {
    if limit.is_some() || cursor.is_some() {
        let page_limit = match limit {
            Some(0) => return Err(CliError::invalid_input("limit must be greater than 0")),
            Some(n) => NonZeroU32::new(n).expect("checked nonzero"),
            None => NonZeroU32::new(50).expect("nonzero"),
        };
        match mind.knowledge_list_page(page_limit, cursor).await {
            SpokeResult::Ok(page) => Ok(json!({
                "entries": page.entries,
                "next_cursor": page.next_cursor,
            })),
            SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
        }
    } else {
        match mind.knowledge_list().await {
            SpokeResult::Ok(entries) => Ok(json!({
                "entries": entries,
                "next_cursor": Value::Null,
            })),
            SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
        }
    }
}

pub async fn knowledge_get(
    mind: &Mind,
    entry_id: &str,
    revision: Option<u64>,
) -> Result<Value, CliError> {
    match mind.knowledge_get(entry_id, revision).await {
        SpokeResult::Ok(entry) => serde_json::to_value(entry).map_err(|err| {
            CliError::internal(format!("failed to serialize knowledge entry: {err}"))
        }),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn knowledge_put(
    mind: &Mind,
    allow_admin_writes: bool,
    entry: KnowledgeEntry,
    expected_base_revision: Option<u64>,
    idempotency_key: &str,
) -> Result<Value, CliError> {
    if !allow_admin_writes {
        return Err(CliError::admin_writes_disabled("knowledge put"));
    }
    validate_idempotency_key(idempotency_key)?;
    match mind
        .knowledge_put(entry, expected_base_revision, idempotency_key)
        .await
    {
        SpokeResult::Ok(outcome) => Ok(json!({
            "entry": outcome.entry,
            "receipt": receipt_to_json(&outcome.receipt),
            "replayed": outcome.replayed,
        })),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn cognition_read(mind: &Mind) -> Result<Value, CliError> {
    match mind.cognition_read().await {
        SpokeResult::Ok(Some(cognition)) => Ok(cognition_to_json(cognition)),
        SpokeResult::Ok(None) => Ok(Value::Null),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn read_source(
    mind: &Mind,
    entry_id: &str,
    version: Option<u64>,
) -> Result<Value, CliError> {
    match mind.read_source_at(entry_id, version).await {
        SpokeResult::Ok(view) => serde_json::to_value(view)
            .map_err(|err| CliError::internal(format!("failed to serialize source view: {err}"))),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn source_passage(
    mind: &Mind,
    entry_id: &str,
    version: u64,
    byte_start: u64,
    byte_end: u64,
) -> Result<Value, CliError> {
    let source = match mind.read_source_at(entry_id, Some(version)).await {
        SpokeResult::Ok(view) => view,
        SpokeResult::Reject(reject) => return Err(CliError::from_reject(reject)),
    };
    let start = usize::try_from(byte_start)
        .map_err(|_| CliError::invalid_input("byte_start out of platform range"))?;
    let end = usize::try_from(byte_end)
        .map_err(|_| CliError::invalid_input("byte_end out of platform range"))?;
    if start >= end || end > source.bytes.len() {
        return Err(CliError::invalid_input(format!(
            "invalid passage byte range [{start}, {end}) for document of length {}",
            source.bytes.len()
        )));
    }
    let text = source.bytes.get(start..end).ok_or_else(|| {
        CliError::invalid_input("passage byte range does not fall on UTF-8 character boundaries")
    })?;
    Ok(json!({
        "entry_id": source.entry_id,
        "version": source.version,
        "path": source.path,
        "byte_start": byte_start,
        "byte_end": byte_end,
        "text": text,
    }))
}

pub async fn capture(mind: &Mind, params: CaptureParams<'_>) -> Result<Value, CliError> {
    validate_idempotency_key(params.idempotency_key)?;
    if !params.content.is_object() {
        return Err(CliError::invalid_input(
            "capture content must be a JSON object (e.g. {\"text\":\"...\"})",
        ));
    }
    validate_capture_extensions(&params.extensions)?;
    let req = Capture {
        subject: params.subject,
        context: params.context,
        content: &params.content,
        occurred_at: params.occurred_at,
        kind_hint: params.kind_hint,
        idempotency_key: params.idempotency_key,
        extensions: Some(&params.extensions),
    };
    match mind.capture_with_receipt(&req).await {
        SpokeResult::Ok(outcome) => Ok(json!({
            "response": outcome.response,
            "receipt": receipt_to_json(&outcome.receipt),
            "replayed": outcome.replayed,
        })),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn review(
    mind: &Mind,
    allow_admin_writes: bool,
    candidate_id: &str,
    decision: &MemoryCandidatesReviewDecision,
    idempotency_key: &str,
) -> Result<Value, CliError> {
    if !allow_admin_writes {
        return Err(CliError::admin_writes_disabled("review"));
    }
    validate_idempotency_key(idempotency_key)?;
    match mind
        .review_with_receipt(candidate_id, decision, idempotency_key)
        .await
    {
        SpokeResult::Ok(outcome) => Ok(json!({
            "response": outcome.response,
            "receipt": receipt_to_json(&outcome.receipt),
            "replayed": outcome.replayed,
        })),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn adopt(
    mind: &Mind,
    allow_admin_writes: bool,
    request: &KnowledgeAdoptRequest,
) -> Result<Value, CliError> {
    if !allow_admin_writes {
        return Err(CliError::admin_writes_disabled("adopt"));
    }
    validate_idempotency_key(&request.idempotency_key)?;
    match mind.adopt_with_receipt(request).await {
        SpokeResult::Ok(outcome) => Ok(json!({
            "response": outcome.response,
            "receipt": receipt_to_json(&outcome.receipt),
            "replayed": outcome.replayed,
        })),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn write_receipt(
    mind: &Mind,
    allow_admin_writes: bool,
    params: WriteReceiptParams<'_>,
) -> Result<Value, CliError> {
    if !allow_admin_writes {
        return Err(CliError::admin_writes_disabled("write-receipt"));
    }
    match params.kind {
        ReceiptKind::Memory => {
            let operation = params.operation.ok_or_else(|| {
                CliError::invalid_input("--operation is required when --kind memory")
            })?;
            let idempotency_key = params.idempotency_key.ok_or_else(|| {
                CliError::invalid_input("--idempotency-key is required when --kind memory")
            })?;
            match mind.memory_write_receipt(operation, idempotency_key).await {
                SpokeResult::Ok(receipt) => Ok(json!({
                    "kind": "memory",
                    "operation": operation,
                    "idempotency_key": idempotency_key,
                    "receipt": receipt.as_ref().map(receipt_to_json),
                })),
                SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
            }
        }
        ReceiptKind::Document => {
            let request_id = params.request_id.ok_or_else(|| {
                CliError::invalid_input("--request-id is required when --kind document")
            })?;
            match mind.document_write_receipt(request_id, params.digest).await {
                SpokeResult::Ok(receipt) => {
                    Ok(write_receipt_value(receipt, request_id, params.digest))
                }
                SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
            }
        }
        ReceiptKind::Knowledge => {
            if let Some(idempotency_key) = params.idempotency_key {
                let operation = params.operation.unwrap_or("knowledge.put");
                match mind.memory_write_receipt(operation, idempotency_key).await {
                    SpokeResult::Ok(receipt) => Ok(json!({
                        "kind": "knowledge",
                        "operation": operation,
                        "idempotency_key": idempotency_key,
                        "receipt": receipt.as_ref().map(receipt_to_json),
                    })),
                    SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
                }
            } else if let Some(request_id) = params.request_id {
                // Uses document_write_receipt because knowledge_write_receipt requires scoped_scope().
                match mind.document_write_receipt(request_id, params.digest).await {
                    SpokeResult::Ok(receipt) => {
                        Ok(write_receipt_value(receipt, request_id, params.digest))
                    }
                    SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
                }
            } else {
                Err(CliError::invalid_input(
                    "--kind knowledge requires either --idempotency-key or --request-id",
                ))
            }
        }
    }
}

fn context_pack_to_json(pack: ContextPack) -> Result<Value, CliError> {
    let records = serde_json::to_value(pack.records)
        .map_err(|err| CliError::internal(format!("failed to serialize pack records: {err}")))?;
    let knowledge = serde_json::to_value(pack.knowledge)
        .map_err(|err| CliError::internal(format!("failed to serialize pack knowledge: {err}")))?;
    Ok(json!({
        "records": records,
        "knowledge": knowledge,
        "tokens_used": pack.tokens_used,
    }))
}

fn cognition_to_json(cognition: Cognition) -> Value {
    json!({
        "carrier_revision": cognition.carrier_revision,
        "records": cognition.records,
        "mind_state": cognition.mind_state,
    })
}

fn search_hit_to_json(hit: SearchHit) -> Value {
    json!({
        "handle": hit.handle,
        "score": hit.score,
    })
}

fn receipt_to_json(receipt: &MemoryWriteReceipt) -> Value {
    let state = match &receipt.state {
        MemoryWriteReceiptState::InFlight => json!({ "status": "in_flight" }),
        MemoryWriteReceiptState::Committed {
            completed_at,
            result,
        } => json!({
            "status": "committed",
            "completed_at": completed_at,
            "result": result,
        }),
        MemoryWriteReceiptState::Failed {
            completed_at,
            code,
            message,
            details,
        } => json!({
            "status": "failed",
            "completed_at": completed_at,
            "code": code,
            "message": message,
            "details": details,
        }),
    };
    json!({
        "receipt_id": receipt.receipt_id,
        "request_digest": receipt.request_digest,
        "created_at": receipt.created_at,
        "state": state,
    })
}
