use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};

use chrono::{DateTime, Utc};
use mindcore_runtime::minds::{self, CreateMind, Mind as MindRecord, MindStatus};
use mindcore_runtime::scoped_read::write_receipt_value;
use mindcore_runtime::{
    activation, AccessMode, Capture, Cognition, ContextPack, KnowledgeAdoptRequest, KnowledgeEntry,
    KnowledgeReadPlan, MemoryCandidatesListRequest, MemoryCandidatesReviewDecision,
    MemoryGrantsGrantRequest, MemoryGrantsListRequest, MemoryGrantsRevokeRequest,
    MemorySubjectsEnsureRequest, MemoryWriteReceipt, MemoryWriteReceiptState, Mind, MindId, Recall,
    SearchHit, SpokeResult,
};
use serde_json::{json, Map, Value};

use crate::cli::{CandidateStatusArg, ReceiptKind};
use crate::context::{access_mode_str, validate_mind_id, MindConfig, OpenedTenant};
use crate::error::{CliError, EXIT_NOT_AUTHORIZED};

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

pub struct GrantIssueParams<'a> {
    pub grantee: &'a str,
    pub capabilities: &'a [String],
    pub subject: Option<&'a str>,
    pub context_ids: &'a [String],
    pub shared_access: bool,
    pub expires_at: Option<DateTime<Utc>>,
    pub idempotency_key: &'a str,
}

pub struct GrantListParams<'a> {
    pub grantee: Option<&'a str>,
    pub subject: Option<&'a str>,
    pub limit: Option<NonZeroU64>,
    pub cursor: Option<&'a str>,
}

pub struct CandidatesListParams<'a> {
    pub subject: &'a str,
    pub status: Option<CandidateStatusArg>,
    pub limit: Option<NonZeroU64>,
    pub cursor: Option<&'a str>,
}

pub struct FrameParams<'a> {
    pub subject: &'a str,
    pub counterparty_id: &'a str,
    pub scene_ctx: &'a str,
    pub query: &'a str,
    pub selection: Value,
    pub max_items: u64,
    pub k: usize,
    pub per_document_cap: usize,
    pub budget: usize,
    pub min_reserve: usize,
    pub now: Option<DateTime<Utc>>,
    pub host_ext: Option<Value>,
    pub watermark: Option<Value>,
}

pub struct AutoPromoteContext<'a> {
    pub allow_admin_writes: bool,
    pub principal_id: &'a str,
    pub has_journal_dir: bool,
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

pub fn parse_rfc3339(raw: &str, field: &str) -> Result<DateTime<Utc>, CliError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|err| CliError::invalid_input(format!("invalid RFC 3339 {field}: {err}")))
}

fn mind_status_str(status: MindStatus) -> &'static str {
    match status {
        MindStatus::Active => "active",
        MindStatus::Frozen => "frozen",
    }
}

fn mind_to_json(mind: &MindRecord) -> Value {
    json!({
        "mind_id": mind.id.as_str(),
        "display_name": mind.display_name,
        "status": mind_status_str(mind.status),
        "collection": mind.knowledge.collection,
        "carrier_entry_id": mind.carrier_entry_id,
        "created_at": mind.created_at,
    })
}

pub async fn mind_create(
    opened: &OpenedTenant,
    mind_id: Option<&str>,
    display_name: Option<&str>,
) -> Result<Value, CliError> {
    let parsed_mind_id = match mind_id {
        Some(raw) => {
            validate_mind_id(raw)?;
            Some(MindId::new(raw))
        }
        None => None,
    };
    let created = match minds::create(
        &opened.store,
        &CreateMind {
            mind_id: parsed_mind_id,
            display_name: display_name.map(str::to_owned),
            owner: opened.caller.clone(),
        },
    )
    .await
    {
        SpokeResult::Ok(mind) => mind,
        SpokeResult::Reject(reject) => return Err(CliError::from_reject(reject)),
    };
    // Ensure a freshly bootstrapped tenant is activated idempotently for document writes.
    if let SpokeResult::Reject(reject) = activation::activate(&opened.db.connection).await {
        return Err(CliError::from_reject(reject));
    }
    Ok(mind_to_json(&created))
}

pub async fn mind_list(opened: &OpenedTenant) -> Result<Value, CliError> {
    match minds::list(&opened.store, &opened.caller).await {
        SpokeResult::Ok(minds) => Ok(json!({
            "minds": minds.iter().map(mind_to_json).collect::<Vec<_>>(),
        })),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn mind_get(opened: &OpenedTenant, mind_id: &str) -> Result<Value, CliError> {
    validate_mind_id(mind_id)?;
    let id = MindId::new(mind_id);
    match minds::get(&opened.store, &opened.caller, &id).await {
        SpokeResult::Ok(mind) => Ok(mind_to_json(&mind)),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn subject_ensure(
    mind: &Mind,
    subject: &str,
    kind_ns: Option<&str>,
    kind_id: Option<&str>,
) -> Result<Value, CliError> {
    let mut body = json!({
        "space_id": mind.row().id.as_str(),
        "subject_id": subject,
    });
    match (kind_ns, kind_id) {
        (Some(ns), Some(id)) => {
            body["kind"] = json!({ "ns": ns, "id": id });
        }
        (None, None) => {}
        _ => {
            return Err(CliError::invalid_input(
                "--kind-ns and --kind-id must be provided together",
            ));
        }
    }
    let request: MemorySubjectsEnsureRequest = serde_json::from_value(body).map_err(|err| {
        CliError::invalid_input(format!("invalid subject ensure parameters: {err}"))
    })?;
    match mind.ensure_subject(&request).await {
        SpokeResult::Ok(response) => serde_json::to_value(response).map_err(|err| {
            CliError::internal(format!("failed to serialize subject response: {err}"))
        }),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn grant_issue(
    mind: &Mind,
    allow_admin_writes: bool,
    params: GrantIssueParams<'_>,
) -> Result<Value, CliError> {
    if !allow_admin_writes {
        return Err(CliError::admin_writes_disabled("grant issue"));
    }
    validate_idempotency_key(params.idempotency_key)?;
    if params.capabilities.is_empty() {
        return Err(CliError::invalid_input(
            "grant issue requires at least one --capability",
        ));
    }
    if params.context_ids.is_empty() && params.shared_access {
        return Err(CliError::invalid_input(
            "--shared-access is only valid when at least one --context-id is provided",
        ));
    }
    let mut body = json!({
        "space_id": mind.row().id.as_str(),
        "principal_id": params.grantee,
        "capabilities": params.capabilities,
        "idempotency_key": params.idempotency_key,
    });
    if let Some(subject) = params.subject {
        body["subject_id"] = Value::String(subject.to_owned());
    }
    if !params.context_ids.is_empty() {
        body["context_ids"] = json!(params.context_ids);
        if params.shared_access {
            body["shared_access"] = Value::Bool(true);
        }
    }
    if let Some(expires_at) = params.expires_at {
        body["expires_at"] = Value::String(expires_at.to_rfc3339());
    }
    let request: MemoryGrantsGrantRequest = serde_json::from_value(body)
        .map_err(|err| CliError::invalid_input(format!("invalid grant issue parameters: {err}")))?;
    match mind.issue_grant(&request).await {
        SpokeResult::Ok(response) => serde_json::to_value(response).map_err(|err| {
            CliError::internal(format!("failed to serialize grant response: {err}"))
        }),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn grant_revoke(
    mind: &Mind,
    allow_admin_writes: bool,
    grant_id: &str,
    expected_revision: NonZeroU64,
    idempotency_key: &str,
) -> Result<Value, CliError> {
    if !allow_admin_writes {
        return Err(CliError::admin_writes_disabled("grant revoke"));
    }
    validate_idempotency_key(idempotency_key)?;
    let body = json!({
        "space_id": mind.row().id.as_str(),
        "grant_id": grant_id,
        "expected_revision": expected_revision.get(),
        "idempotency_key": idempotency_key,
    });
    let request: MemoryGrantsRevokeRequest = serde_json::from_value(body).map_err(|err| {
        CliError::invalid_input(format!("invalid grant revoke parameters: {err}"))
    })?;
    match mind.revoke_grant(&request).await {
        SpokeResult::Ok(response) => serde_json::to_value(response).map_err(|err| {
            CliError::internal(format!("failed to serialize grant revoke response: {err}"))
        }),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn grant_list(mind: &Mind, params: GrantListParams<'_>) -> Result<Value, CliError> {
    let mut body = json!({
        "space_id": mind.row().id.as_str(),
    });
    if let Some(grantee) = params.grantee {
        body["principal_id"] = Value::String(grantee.to_owned());
    }
    if let Some(subject) = params.subject {
        body["subject_id"] = Value::String(subject.to_owned());
    }
    if let Some(limit) = params.limit {
        body["limit"] = Value::Number(limit.get().into());
    }
    if let Some(cursor) = params.cursor {
        body["cursor"] = Value::String(cursor.to_owned());
    }
    let request: MemoryGrantsListRequest = serde_json::from_value(body)
        .map_err(|err| CliError::invalid_input(format!("invalid grant list parameters: {err}")))?;
    match mind.list_grants(&request).await {
        SpokeResult::Ok(response) => serde_json::to_value(response).map_err(|err| {
            CliError::internal(format!("failed to serialize grant list response: {err}"))
        }),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn candidates_list(
    mind: &Mind,
    params: CandidatesListParams<'_>,
) -> Result<Value, CliError> {
    let mut body = json!({
        "space_id": mind.row().id.as_str(),
        "subject_id": params.subject,
    });
    if let Some(status) = params.status {
        let status_str = match status {
            CandidateStatusArg::Pending => "pending",
            CandidateStatusArg::Consumed => "consumed",
        };
        body["status"] = Value::String(status_str.to_owned());
    }
    if let Some(limit) = params.limit {
        body["limit"] = Value::Number(limit.get().into());
    }
    if let Some(cursor) = params.cursor {
        body["cursor"] = Value::String(cursor.to_owned());
    }
    let request: MemoryCandidatesListRequest = serde_json::from_value(body).map_err(|err| {
        CliError::invalid_input(format!("invalid candidates list parameters: {err}"))
    })?;
    match mind.list_candidates(&request).await {
        SpokeResult::Ok(response) => serde_json::to_value(response).map_err(|err| {
            CliError::internal(format!(
                "failed to serialize candidates list response: {err}"
            ))
        }),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub fn build_frame_arguments(mind: &Mind, params: FrameParams<'_>) -> Result<Value, CliError> {
    if params.max_items == 0 {
        return Err(CliError::invalid_input("max_items must be greater than 0"));
    }
    if !params.selection.is_object() {
        return Err(CliError::invalid_input("selection must be a JSON object"));
    }
    let now = params.now.unwrap_or_else(Utc::now).to_rfc3339();
    let mut args = json!({
        "mind_id": mind.row().id.as_str(),
        "memory": {
            "space_id": mind.row().id.as_str(),
            "subject_id": params.subject,
            "selection": params.selection,
            "budget": { "max_items": params.max_items },
        },
        "counterparty_id": params.counterparty_id,
        "scene_ctx": params.scene_ctx,
        "collection": mind.row().knowledge.collection,
        "retrieval": {
            "text": params.query,
            "k": params.k,
            "per_document_cap": params.per_document_cap,
        },
        "budget": params.budget,
        "min_reserve": params.min_reserve,
        "now": now,
    });
    if let Some(host_ext) = params.host_ext {
        if !host_ext.is_object() {
            return Err(CliError::invalid_input("host_ext must be a JSON object"));
        }
        args["host_ext"] = host_ext;
    }
    if let Some(watermark) = params.watermark {
        if !watermark.is_object() {
            return Err(CliError::invalid_input("watermark must be a JSON object"));
        }
        args["watermark"] = watermark;
    }
    Ok(args)
}

pub async fn frame(mind: &Mind, arguments: Value) -> Result<Value, CliError> {
    match mind.assemble_frame(arguments).await {
        SpokeResult::Ok(frame) => Ok(frame),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub fn status(mind: &Mind, config: &MindConfig) -> Value {
    json!({
        "tenant": config.tenant,
        "mind_id": mind.row().id.as_str(),
        "principal_id": config.principal_id,
        "access_mode": access_mode_str(mind.access_mode()),
        "mind_status": mind_status_str(mind.row().status),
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

pub async fn knowledge_supersede(
    mind: &Mind,
    allow_admin_writes: bool,
    entry_id: &str,
    expected_base_revision: u64,
    superseding_entry_id: &str,
    idempotency_key: &str,
) -> Result<Value, CliError> {
    if !allow_admin_writes {
        return Err(CliError::admin_writes_disabled("knowledge supersede"));
    }
    validate_idempotency_key(idempotency_key)?;
    match mind
        .knowledge_supersede(
            entry_id,
            expected_base_revision,
            superseding_entry_id,
            idempotency_key,
        )
        .await
    {
        SpokeResult::Ok(outcome) => Ok(json!({
            "entry_id": outcome.entry_id,
            "revision": outcome.revision,
            "superseded_by": outcome.superseded_by,
            "receipt": receipt_to_json(&outcome.receipt),
            "replayed": outcome.replayed,
        })),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn knowledge_revoke(
    mind: &Mind,
    allow_admin_writes: bool,
    entry_id: &str,
    expected_base_revision: Option<u64>,
    idempotency_key: &str,
) -> Result<Value, CliError> {
    if !allow_admin_writes {
        return Err(CliError::admin_writes_disabled("knowledge revoke"));
    }
    validate_idempotency_key(idempotency_key)?;
    match mind
        .knowledge_revoke(entry_id, expected_base_revision, idempotency_key)
        .await
    {
        SpokeResult::Ok(outcome) => Ok(json!({
            "entry_id": outcome.entry_id,
            "revision": outcome.revision,
            "superseded_by": outcome.superseded_by,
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

/// Capture one memory and immediately promote all resulting candidate(s).
///
/// Pre-checks `--allow-admin-writes`, write mode / `--journal-dir` restrictions, and live
/// `review` + `records_write` grants BEFORE capturing so authorization failures leave no
/// dangling pending candidate.
pub async fn capture_auto_promote(
    mind: &Mind,
    params: CaptureParams<'_>,
    ctx: AutoPromoteContext<'_>,
) -> Result<Value, CliError> {
    if !ctx.allow_admin_writes {
        return Err(CliError::admin_writes_disabled("capture --auto-promote"));
    }
    validate_idempotency_key(params.idempotency_key)?;
    if !params.content.is_object() {
        return Err(CliError::invalid_input(
            "capture content must be a JSON object (e.g. {\"text\":\"...\"})",
        ));
    }
    validate_capture_extensions(&params.extensions)?;

    match mind.access_mode() {
        AccessMode::SharedSqlite if ctx.has_journal_dir => {
            return Err(CliError::new(
                "READ_ONLY_SECONDARY",
                "capture --auto-promote with --journal-dir is refused in shared_sqlite mode",
                Some(json!({
                    "reason": "READ_ONLY_SECONDARY",
                    "access_mode": "shared_sqlite",
                    "journal_dir_attached": true,
                })),
                EXIT_NOT_AUTHORIZED,
            ));
        }
        AccessMode::ReadOnly => {
            return Err(CliError::new(
                "READ_ONLY_SECONDARY",
                "capture --auto-promote is refused in read_only mode",
                Some(json!({
                    "reason": "READ_ONLY_SECONDARY",
                    "access_mode": "read_only",
                })),
                EXIT_NOT_AUTHORIZED,
            ));
        }
        AccessMode::SharedSqlite | AccessMode::ReadWrite => {}
    }

    ensure_live_auto_promote_grants(mind, ctx.principal_id, params.subject, params.context).await?;

    let capture_result = capture(mind, params_clone_ref(&params)).await?;
    let candidate_ids: Vec<String> = capture_result
        .get("response")
        .and_then(|r| r.get("result"))
        .and_then(|r| r.get("candidate_ids"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let promote_decision = MemoryCandidatesReviewDecision::Promote {
        content_override: None,
        kind: None,
    };
    let mut promotions = Vec::with_capacity(candidate_ids.len());
    for (idx, candidate_id) in candidate_ids.iter().enumerate() {
        let promote_key = derive_auto_promote_key(params.idempotency_key, idx, candidate_ids.len());
        match mind
            .review_with_receipt(candidate_id, &promote_decision, &promote_key)
            .await
        {
            SpokeResult::Ok(outcome) => {
                promotions.push(json!({
                    "candidate_id": candidate_id,
                    "response": outcome.response,
                    "receipt": receipt_to_json(&outcome.receipt),
                    "replayed": outcome.replayed,
                }));
            }
            SpokeResult::Reject(reject) => {
                let mut err = CliError::from_reject(reject);
                let mut details = match err.details.take() {
                    Some(Value::Object(map)) => map,
                    _ => Map::new(),
                };
                details.insert(
                    "captured_candidate_id".to_owned(),
                    Value::String(candidate_id.clone()),
                );
                details.insert("auto_promote_failed".to_owned(), Value::Bool(true));
                err.details = Some(Value::Object(details));
                return Err(err);
            }
        }
    }

    Ok(json!({
        "response": capture_result["response"],
        "receipt": capture_result["receipt"],
        "replayed": capture_result["replayed"],
        "auto_promote": true,
        "promotions": promotions,
    }))
}

fn params_clone_ref<'a>(params: &'a CaptureParams<'a>) -> CaptureParams<'a> {
    CaptureParams {
        subject: params.subject,
        content: params.content.clone(),
        context: params.context,
        kind_hint: params.kind_hint,
        occurred_at: params.occurred_at,
        idempotency_key: params.idempotency_key,
        extensions: params.extensions.clone(),
    }
}

/// Derive a deterministic `1..=128` byte idempotency key for the promote step of
/// `capture --auto-promote`.
pub fn derive_auto_promote_key(capture_key: &str, idx: usize, total: usize) -> String {
    let suffix = if total <= 1 {
        ":auto-promote".to_owned()
    } else {
        format!(":auto-promote:{idx}")
    };
    if !capture_key.starts_with("ap1:") && capture_key.len() + suffix.len() <= MAX_KEY_BYTES {
        return format!("{capture_key}{suffix}");
    }
    // 128-bit FNV-1a hash over (capture_key, idx, total) -> fixed-length 36-byte ASCII key.
    const FNV_OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const FNV_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = FNV_OFFSET;
    for byte in capture_key
        .as_bytes()
        .iter()
        .copied()
        .chain([0u8])
        .chain((idx as u64).to_le_bytes())
        .chain((total as u64).to_le_bytes())
    {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    format!("ap1:{hash:032x}")
}

async fn ensure_live_auto_promote_grants(
    mind: &Mind,
    principal_id: &str,
    subject: &str,
    context: Option<&str>,
) -> Result<(), CliError> {
    let now = Utc::now();
    let mut has_review = false;
    let mut has_records_write = false;
    let mut cursor: Option<String> = None;

    loop {
        let mut body = json!({
            "space_id": mind.row().id.as_str(),
            "principal_id": principal_id,
            "limit": 100,
        });
        if let Some(c) = &cursor {
            body["cursor"] = Value::String(c.clone());
        }
        let request: MemoryGrantsListRequest = serde_json::from_value(body).map_err(|err| {
            CliError::internal(format!("failed to build grant check request: {err}"))
        })?;
        let response = match mind.list_grants(&request).await {
            SpokeResult::Ok(resp) => resp,
            SpokeResult::Reject(reject) => return Err(CliError::from_reject(reject)),
        };
        let value = serde_json::to_value(&response)
            .map_err(|err| CliError::internal(format!("failed to read grants response: {err}")))?;
        if let Some(grants) = value.get("grants").and_then(Value::as_array) {
            for grant in grants {
                if !grant_covers_scope(grant, principal_id, now, subject, context) {
                    continue;
                }
                let mut grant_has_review = false;
                let mut grant_has_records_write = false;
                if let Some(caps) = grant.get("capabilities").and_then(Value::as_array) {
                    for cap in caps.iter().filter_map(Value::as_str) {
                        if cap == "review" {
                            grant_has_review = true;
                        } else if cap == "records_write" {
                            grant_has_records_write = true;
                        }
                    }
                }
                has_review |= grant_has_review;
                has_records_write |= grant_has_records_write;
                if grant_has_review && grant_has_records_write {
                    return Ok(());
                }
            }
        }
        match value.get("next_cursor").and_then(Value::as_str) {
            Some(next) if !next.is_empty() => cursor = Some(next.to_owned()),
            _ => break,
        }
    }

    let mut missing = Vec::new();
    if !has_review {
        missing.push("review");
    }
    if !has_records_write {
        missing.push("records_write");
    }
    let split_across_grants = has_review && has_records_write;
    let message = if split_across_grants {
        format!(
            "capture --auto-promote requires a single live grant carrying both review and records_write covering subject '{subject}' (found split across separate grants)"
        )
    } else {
        format!(
            "capture --auto-promote requires a single live grant carrying both review and records_write covering subject '{subject}' (missing {})",
            missing.join(" and ")
        )
    };
    Err(CliError::new(
        "NOT_AUTHORIZED",
        message,
        Some(json!({
            "missing_capabilities": missing,
            "required_capabilities": ["review", "records_write"],
            "split_across_grants": split_across_grants,
            "subject_id": subject,
            "context_id": context,
            "pre_checked": true,
        })),
        EXIT_NOT_AUTHORIZED,
    ))
}

fn grant_covers_scope(
    grant: &Value,
    principal_id: &str,
    now: DateTime<Utc>,
    subject: &str,
    context: Option<&str>,
) -> bool {
    if grant.get("principal_id").and_then(Value::as_str) != Some(principal_id) {
        return false;
    }
    if grant.get("revoked_at").is_some_and(|v| !v.is_null()) {
        return false;
    }
    match grant.get("expires_at") {
        None | Some(Value::Null) => {}
        Some(Value::String(expires_raw)) => {
            let Ok(expires_at) = DateTime::parse_from_rfc3339(expires_raw) else {
                return false;
            };
            if expires_at.with_timezone(&Utc) <= now {
                return false;
            }
        }
        Some(_) => return false,
    }
    match grant.get("subject_id") {
        None | Some(Value::Null) => {}
        Some(Value::String(grant_subject)) => {
            if grant_subject != subject {
                return false;
            }
        }
        Some(_) => return false,
    }
    match grant.get("context_ids") {
        None | Some(Value::Null) => {}
        Some(Value::Array(contexts)) => {
            if !contexts.is_empty() {
                return match context {
                    Some(ctx) => contexts.iter().any(|c| c.as_str() == Some(ctx)),
                    None => grant
                        .get("shared_access")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                };
            }
        }
        Some(_) => return false,
    }
    true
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grant_covers_scope_fails_closed_on_principal_and_unexpected_types() {
        let now = Utc::now();
        let future = (now + chrono::Duration::hours(1)).to_rfc3339();
        let base = json!({
            "principal_id": "agent_a",
            "revoked_at": null,
            "expires_at": future,
            "subject_id": "subj_1",
            "context_ids": null,
        });
        assert!(grant_covers_scope(&base, "agent_a", now, "subj_1", None));
        assert!(!grant_covers_scope(&base, "agent_b", now, "subj_1", None));

        let mut missing_principal = base.clone();
        missing_principal
            .as_object_mut()
            .unwrap()
            .remove("principal_id");
        assert!(!grant_covers_scope(
            &missing_principal,
            "agent_a",
            now,
            "subj_1",
            None
        ));

        let mut bad_expires = base.clone();
        bad_expires["expires_at"] = json!(12345);
        assert!(!grant_covers_scope(
            &bad_expires,
            "agent_a",
            now,
            "subj_1",
            None
        ));

        let mut bad_subject = base.clone();
        bad_subject["subject_id"] = json!(["subj_1"]);
        assert!(!grant_covers_scope(
            &bad_subject,
            "agent_a",
            now,
            "subj_1",
            None
        ));

        let mut bad_contexts = base.clone();
        bad_contexts["context_ids"] = json!("ctx_1");
        assert!(!grant_covers_scope(
            &bad_contexts,
            "agent_a",
            now,
            "subj_1",
            Some("ctx_1")
        ));

        let mut null_unrestricted = base;
        null_unrestricted["expires_at"] = Value::Null;
        null_unrestricted["subject_id"] = Value::Null;
        null_unrestricted["context_ids"] = Value::Null;
        assert!(grant_covers_scope(
            &null_unrestricted,
            "agent_a",
            now,
            "any_subject",
            Some("any_ctx")
        ));
    }

    #[test]
    fn parse_rfc3339_includes_field_label_in_error() {
        for field in ["occurred_at", "expires_at", "now"] {
            let err = parse_rfc3339("not-a-timestamp", field).unwrap_err();
            assert!(
                err.message.contains(&format!("invalid RFC 3339 {field}:")),
                "unexpected message for {field}: {}",
                err.message
            );
        }
    }
}
