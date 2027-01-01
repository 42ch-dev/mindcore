use std::future::Future;
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::pin::Pin;

use chrono::{DateTime, SecondsFormat, Utc};
use mindcore_runtime::ingest::{SourceDocument, SourceDocumentInput};
use mindcore_runtime::minds::{self, CreateMind, Mind as MindRecord, MindStatus};
use mindcore_runtime::scoped_read::write_receipt_value;
use mindcore_runtime::{
    activation, AbsorbCandidateOutcome, AbsorbPendingReport, AbsorbPendingRequest, AccessMode,
    Capture, Cognition, CognitionAppendRequest, ConsolidateReport, ConsolidateRequest,
    ConsolidateTarget, ContextPack, KnowledgeAdoptRequest, KnowledgeEntry, KnowledgeReadPlan,
    MemoryCandidatesListRequest, MemoryCandidatesReviewDecision, MemoryGrantsGrantRequest,
    MemoryGrantsListRequest, MemoryGrantsRevokeRequest, MemoryRecordsDeleteRequest,
    MemoryRecordsUpdateRequest, MemorySubjectsEnsureRequest, MemoryWriteReceipt,
    MemoryWriteReceiptState, Mind, MindId, MindProviders, Recall, SearchHit, SpiError,
    SpokeRejectCode, SpokeResult, WriteLintReport, WriteLintRequest,
};
#[cfg(feature = "deliberation")]
use mindcore_runtime::{CognitionTarget, DeliberateOutcome, Deliberation, Evidence};
use serde_json::{json, Map, Value};

use crate::cli::{CandidateStatusArg, ConnectionArgs, ReceiptKind, SourceKindArg};
use crate::context::{
    access_mode_str, open_mind_with, open_store_with, validate_mind_id, MindConfig, OpenedTenant,
    RuntimeComposition, TenantConfig,
};
use crate::error::{CliError, EXIT_INTERNAL, EXIT_INVALID_INPUT, EXIT_NOT_AUTHORIZED};
use crate::meta::{
    ENV_AUTHORITY_ROOT, ENV_JOURNAL_DIR, ENV_MIND_ID, ENV_MODE, ENV_PRINCIPAL_ID, ENV_TENANT,
};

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

pub struct AbsorbPendingParams<'a> {
    pub subject: &'a str,
    pub context: Option<&'a str>,
    pub max_candidates: usize,
    pub idempotency_key: &'a str,
    pub cursor: Option<&'a str>,
    pub skip_escalated: bool,
}

pub struct ConsolidateParams<'a> {
    pub subject: &'a str,
    pub context: Option<&'a str>,
    pub max_records: usize,
    pub target: ConsolidateTarget,
    pub idempotency_key: &'a str,
    pub cursor: Option<&'a str>,
}

pub struct AutoPromoteContext<'a> {
    pub allow_admin_writes: bool,
    pub principal_id: &'a str,
    pub has_journal_dir: bool,
}

pub struct InitParams<'a> {
    pub display_name: Option<&'a str>,
    pub subject: &'a str,
    pub mode: &'a str,
    pub server_name: &'a str,
    /// Executable `command` for the generated MCP client config, separate from `server_name`.
    pub command: &'a str,
}

pub struct SourceWriteParams<'a> {
    pub entry_id: &'a str,
    pub content: &'a str,
    pub expected_base_revision: Option<u64>,
    pub request_id: &'a str,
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

/// Build and validate `extensions` carrying typed provenance under `extensions.mindcore`.
pub fn build_capture_extensions(
    extensions: Option<Value>,
    source_kind: SourceKindArg,
    source_ref: Option<&str>,
    source_id: Option<&str>,
    quote_span_json: Option<&str>,
) -> Result<Value, CliError> {
    let mut root = match extensions {
        Some(Value::Object(map)) => map,
        Some(_) => {
            return Err(CliError::invalid_input(
                "--extensions-json must be a JSON object",
            ));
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

    match source_kind {
        SourceKindArg::DocumentSpan => {
            if source_ref.is_some() {
                return Err(CliError::invalid_input(
                    "--source-ref requires --source-kind conversation_ref or manual_note",
                ));
            }
            if let Some(sid) = source_id {
                mindcore_ns.insert("source_id".to_owned(), Value::String(sid.to_owned()));
            }
            if let Some(raw_span) = quote_span_json {
                let parsed: Value = serde_json::from_str(raw_span).map_err(|err| {
                    CliError::invalid_input(format!("invalid --quote-span JSON: {err}"))
                })?;
                if !parsed.is_object() {
                    return Err(CliError::invalid_input(
                        "--quote-span must be a JSON object (e.g. {\"byte_start\":0,\"byte_end\":12})",
                    ));
                }
                mindcore_ns.insert("quote_span".to_owned(), parsed);
            }
        }
        SourceKindArg::ConversationRef | SourceKindArg::ManualNote => {
            let kind = source_kind.as_str();
            if source_id.is_some() || quote_span_json.is_some() {
                return Err(CliError::invalid_input(format!(
                    "--source-id and --quote-span are not allowed for provenance_kind {kind}: it names no file byte span"
                )));
            }
            if let Some(existing) = mindcore_ns.get("provenance_kind") {
                match existing {
                    Value::String(existing) if existing == kind => {}
                    Value::String(existing) => {
                        return Err(CliError::invalid_input(format!(
                            "extensions.mindcore.provenance_kind {existing:?} conflicts with --source-kind {kind}"
                        )));
                    }
                    _ => {
                        return Err(CliError::invalid_input(
                            "extensions.mindcore.provenance_kind must be a string: document_span, conversation_ref or manual_note",
                        ));
                    }
                }
            }
            mindcore_ns.insert("provenance_kind".to_owned(), Value::String(kind.to_owned()));
            if let Some(raw_ref) = source_ref {
                if source_kind == SourceKindArg::ConversationRef {
                    let (conversation_id, turn_id, message_id) = parse_conversation_ref(raw_ref)?;
                    mindcore_ns
                        .insert("conversation_id".to_owned(), Value::String(conversation_id));
                    mindcore_ns.insert("turn_id".to_owned(), Value::String(turn_id));
                    mindcore_ns.insert("message_id".to_owned(), Value::String(message_id));
                } else {
                    let (author_id, note) = parse_manual_note(raw_ref)?;
                    mindcore_ns.insert("author_id".to_owned(), Value::String(author_id));
                    mindcore_ns.insert("note".to_owned(), Value::String(note));
                }
            }
        }
    }

    root.insert("mindcore".to_owned(), Value::Object(mindcore_ns));
    let value = Value::Object(root);
    validate_capture_extensions(&value)?;
    Ok(value)
}

fn require_non_empty_field(
    object: &Map<String, Value>,
    field: &str,
    label: &str,
) -> Result<String, CliError> {
    object
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            CliError::invalid_input(format!("{label} requires non-empty string field '{field}'"))
        })
}

fn parse_conversation_ref(raw: &str) -> Result<(String, String, String), CliError> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        let parsed: Value = serde_json::from_str(trimmed)
            .map_err(|err| CliError::invalid_input(format!("invalid --source-ref JSON: {err}")))?;
        let object = parsed
            .as_object()
            .ok_or_else(|| CliError::invalid_input("--source-ref JSON must be an object"))?;
        let label = "--source-ref conversation_ref";
        return Ok((
            require_non_empty_field(object, "conversation_id", label)?,
            require_non_empty_field(object, "turn_id", label)?,
            require_non_empty_field(object, "message_id", label)?,
        ));
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    if parts.len() == 3 && parts.iter().all(|part| !part.trim().is_empty()) {
        return Ok((
            parts[0].to_owned(),
            parts[1].to_owned(),
            parts[2].to_owned(),
        ));
    }
    Err(CliError::invalid_input(
        "--source-ref for conversation_ref must be conversation_id:turn_id:message_id or a JSON object with non-empty conversation_id, turn_id, and message_id",
    ))
}

fn parse_manual_note(raw: &str) -> Result<(String, String), CliError> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        let parsed: Value = serde_json::from_str(trimmed)
            .map_err(|err| CliError::invalid_input(format!("invalid --source-ref JSON: {err}")))?;
        let object = parsed
            .as_object()
            .ok_or_else(|| CliError::invalid_input("--source-ref JSON must be an object"))?;
        let label = "--source-ref manual_note";
        return Ok((
            require_non_empty_field(object, "author_id", label)?,
            require_non_empty_field(object, "note", label)?,
        ));
    }
    let Some((author_id, note)) = trimmed.split_once(':') else {
        return Err(CliError::invalid_input(
            "--source-ref for manual_note must be author_id:note or a JSON object with non-empty author_id and note",
        ));
    };
    if author_id.trim().is_empty() || note.trim().is_empty() {
        return Err(CliError::invalid_input(
            "--source-ref for manual_note must carry non-empty author_id and note",
        ));
    }
    Ok((author_id.to_owned(), note.to_owned()))
}

fn refuse_non_document_byte_members(ns: &Map<String, Value>, kind: &str) -> Result<(), CliError> {
    for field in [
        "source_id",
        "quote_span",
        "byte_start",
        "byte_end",
        "start",
        "end",
    ] {
        if ns.contains_key(field) {
            return Err(CliError::invalid_input(format!(
                "extensions.mindcore.{field} is not allowed for provenance_kind {kind}: it names no file byte span"
            )));
        }
    }
    Ok(())
}

fn require_provenance_field(
    ns: &Map<String, Value>,
    kind: &str,
    field: &str,
) -> Result<(), CliError> {
    ns.get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(|_| ())
        .ok_or_else(|| {
            CliError::invalid_input(format!(
                "extensions.mindcore.{field} must be a non-empty string for provenance_kind {kind}"
            ))
        })
}

/// Validate typed provenance under `extensions.mindcore`: strict `document_span`
/// (`source_id` + object `quote_span`), or `conversation_ref` / `manual_note` with required
/// members and no file byte-span fields.
pub fn validate_capture_extensions(extensions: &Value) -> Result<(), CliError> {
    let ns = extensions
        .as_object()
        .and_then(|obj| obj.get("mindcore"))
        .and_then(Value::as_object)
        .ok_or_else(|| {
            CliError::invalid_input(
                "capture requires non-empty extensions.mindcore.source_id and object extensions.mindcore.quote_span",
            )
        })?;

    let kind = match ns.get("provenance_kind") {
        None => "document_span",
        Some(Value::String(kind)) => kind.as_str(),
        Some(_) => {
            return Err(CliError::invalid_input(
                "extensions.mindcore.provenance_kind must be a string: document_span, conversation_ref or manual_note",
            ));
        }
    };

    match kind {
        "document_span" => {
            let source_id_ok = ns
                .get("source_id")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            let quote_span_ok = ns.get("quote_span").is_some_and(Value::is_object);
            if !source_id_ok || !quote_span_ok {
                return Err(CliError::invalid_input(
                    "capture requires non-empty extensions.mindcore.source_id and object extensions.mindcore.quote_span",
                ));
            }
        }
        "conversation_ref" => {
            refuse_non_document_byte_members(ns, kind)?;
            for field in ["conversation_id", "turn_id", "message_id"] {
                require_provenance_field(ns, kind, field)?;
            }
        }
        "manual_note" => {
            refuse_non_document_byte_members(ns, kind)?;
            for field in ["author_id", "note"] {
                require_provenance_field(ns, kind, field)?;
            }
        }
        other => {
            return Err(CliError::invalid_input(format!(
                "extensions.mindcore.provenance_kind {other:?} is not supported: expected document_span, conversation_ref or manual_note"
            )));
        }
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

/// Idempotently bootstrap authority root, tenant, Mind, and a default subject, then return a
/// copy-ready credential-free MCP client configuration.
pub async fn init(
    conn: &ConnectionArgs,
    runtime: &RuntimeComposition,
    params: InitParams<'_>,
) -> Result<Value, CliError> {
    let tenant_cfg = TenantConfig::from_args(conn)?;
    let mind_id_raw = conn.mind_id.clone().ok_or_else(|| {
        CliError::invalid_input(format!(
            "missing required --mind-id (or {ENV_MIND_ID}) for init"
        ))
    })?;
    validate_mind_id(&mind_id_raw)?;
    if params.subject.is_empty() || params.subject.chars().any(char::is_control) {
        return Err(CliError::invalid_input(
            "invalid --subject: must be non-empty with no control characters",
        ));
    }

    let opened = open_store_with(&tenant_cfg, runtime).await?;
    let tenant_result = async {
        if let SpokeResult::Reject(reject) = activation::activate(&opened.db.connection).await {
            return Err(CliError::from_reject(reject));
        }
        let id = MindId::new(&mind_id_raw);
        match minds::get(&opened.store, &opened.caller, &id).await {
            SpokeResult::Ok(existing) => Ok((false, existing)),
            SpokeResult::Reject(reject) if matches!(reject.code, SpokeRejectCode::NotFound) => {
                let created = match minds::create(
                    &opened.store,
                    &CreateMind {
                        mind_id: Some(id),
                        display_name: params.display_name.map(str::to_owned),
                        owner: opened.caller.clone(),
                    },
                )
                .await
                {
                    SpokeResult::Ok(created) => created,
                    SpokeResult::Reject(reject) => return Err(CliError::from_reject(reject)),
                };
                Ok((true, created))
            }
            SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
        }
    }
    .await;
    opened.close().await;
    let (mind_created, mind_record) = tenant_result?;

    let mind_config = MindConfig {
        authority_root: tenant_cfg.authority_root.clone(),
        journal_dir: tenant_cfg.journal_dir.clone(),
        tenant: tenant_cfg.tenant.clone(),
        mind_id: mind_id_raw.clone(),
        principal_id: tenant_cfg.principal_id.clone(),
        mode: tenant_cfg.mode,
        allow_admin_writes: tenant_cfg.allow_admin_writes,
    };
    let opened = open_mind_with(&mind_config, runtime).await?;
    let subject_result = subject_ensure(&opened.mind, params.subject, None, None).await;
    opened.close().await;
    subject_result?;

    let mut env = Map::new();
    env.insert(
        ENV_AUTHORITY_ROOT.to_owned(),
        json!(tenant_cfg.authority_root.display().to_string()),
    );
    env.insert(ENV_TENANT.to_owned(), json!(tenant_cfg.tenant));
    env.insert(ENV_MIND_ID.to_owned(), json!(mind_id_raw));
    env.insert(ENV_PRINCIPAL_ID.to_owned(), json!(tenant_cfg.principal_id));
    env.insert(ENV_MODE.to_owned(), json!(params.mode));
    if let Some(journal_dir) = &tenant_cfg.journal_dir {
        env.insert(
            ENV_JOURNAL_DIR.to_owned(),
            json!(journal_dir.display().to_string()),
        );
    }
    let mut server = Map::new();
    server.insert("command".to_owned(), json!(params.command));
    server.insert("args".to_owned(), json!(["mcp"]));
    server.insert("env".to_owned(), Value::Object(env));
    let mut servers = Map::new();
    servers.insert(params.server_name.to_owned(), Value::Object(server));

    Ok(json!({
        "authority_root": tenant_cfg.authority_root.display().to_string(),
        "tenant": tenant_cfg.tenant,
        "mind_id": mind_config.mind_id,
        "principal_id": mind_config.principal_id,
        "subject": params.subject,
        "mode": params.mode,
        "mind_created": mind_created,
        "mind": mind_to_json(&mind_record),
        "mcp_config": { "mcpServers": Value::Object(servers) },
    }))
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

pub async fn frame(
    mind: &Mind,
    arguments: Value,
    providers: &MindProviders,
) -> Result<Value, CliError> {
    let arguments = attach_frame_query_vector(arguments, providers).await?;
    match mind.assemble_frame(arguments).await {
        SpokeResult::Ok(frame) => Ok(frame),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

/// When an `Embedder` with a serving identity is injected, embed the frame's `retrieval.text` and
/// attach it as `retrieval.query` so the runtime retrieval channel fuses lexical and vector
/// rankings. An embedder without an identity, or `EmbeddingsUnavailable`, keeps the lexical-only
/// request, matching the runtime workflow contract.
async fn attach_frame_query_vector(
    mut arguments: Value,
    providers: &MindProviders,
) -> Result<Value, CliError> {
    let Some(embedder) = providers.embedder.as_deref() else {
        return Ok(arguments);
    };
    let Some(identity) = embedder.identity() else {
        return Ok(arguments);
    };
    let text = {
        let Some(retrieval) = arguments.get("retrieval").and_then(Value::as_object) else {
            return Ok(arguments);
        };
        if retrieval.get("query").is_some_and(|query| !query.is_null()) {
            return Ok(arguments);
        }
        retrieval
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    if text.is_empty() {
        return Ok(arguments);
    }
    let mut vectors = match embedder.embed_batch(std::slice::from_ref(&text)).await {
        Ok(vectors) => vectors,
        Err(SpiError::EmbeddingsUnavailable) => return Ok(arguments),
        Err(error) => {
            return Err(CliError::new(
                "EMBEDDING_FAILED",
                format!("embedder failed to embed the frame query: {error}"),
                None,
                EXIT_INTERNAL,
            ));
        }
    };
    if vectors.len() != 1 {
        return Err(CliError::new(
            "EMBEDDING_FAILED",
            format!(
                "embedder returned {} vectors for 1 frame query",
                vectors.len()
            ),
            None,
            EXIT_INTERNAL,
        ));
    }
    let vector = vectors.pop().expect("checked one vector");
    if vector.len() != identity.dim
        || vector.iter().any(|value| !value.is_finite())
        || vector.iter().all(|value| *value == 0.0)
    {
        return Err(CliError::new(
            "EMBEDDING_FAILED",
            format!(
                "embedder returned an invalid {}-dimension vector for identity dim {}",
                vector.len(),
                identity.dim
            ),
            None,
            EXIT_INTERNAL,
        ));
    }
    let Some(retrieval) = arguments
        .get_mut("retrieval")
        .and_then(Value::as_object_mut)
    else {
        return Ok(arguments);
    };
    retrieval.insert(
        "query".to_owned(),
        json!({
            "vector": vector,
            "identity": {
                "provider_id": identity.provider_id,
                "model_id": identity.model_id,
                "model_version": identity.model_version,
                "dim": identity.dim,
            }
        }),
    );
    Ok(arguments)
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

/// Embed and store vectors for document sections, live knowledge, and live memory under the
/// injected embedder's serving identity.
pub async fn reindex_vectors(mind: &Mind) -> Result<Value, CliError> {
    match mind.reindex_vectors().await {
        SpokeResult::Ok(report) => Ok(json!({
            "document_sections": report.document_sections,
            "knowledge_entries": report.knowledge_entries,
            "memory_records": report.memory_records,
            "batches": report.batches,
        })),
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

pub async fn knowledge_list_retired(
    mind: &Mind,
    limit: u32,
    cursor: Option<&str>,
) -> Result<Value, CliError> {
    if !(1..=512).contains(&limit) {
        return Err(CliError::invalid_input("limit must be between 1 and 512"));
    }
    let page_limit = NonZeroU32::new(limit).expect("checked nonzero");
    match mind.knowledge_list_retired(page_limit, cursor).await {
        SpokeResult::Ok(page) => Ok(json!({
            "entries": page.entries.iter().map(|entry| json!({
                "entry_id": entry.entry_id,
                "revision": entry.revision,
                "superseded_by": entry.superseded_by,
                "revoked_at": entry.revoked_at,
                "entry": entry.entry,
            })).collect::<Vec<_>>(),
            "next_cursor": page.next_cursor,
        })),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn knowledge_history(mind: &Mind, entry_id: &str) -> Result<Value, CliError> {
    match mind.knowledge_history_chain(entry_id).await {
        SpokeResult::Ok(chain) => Ok(json!({
            "entry_id": chain.entry_id,
            "nodes": chain.nodes.iter().map(|node| json!({
                "entry_id": node.entry_id,
                "revision": node.revision,
                "superseded_by": node.superseded_by,
                "revoked_at": node.revoked_at,
                "entry": node.entry,
                "revisions": node.revisions,
            })).collect::<Vec<_>>(),
            "cycle": chain.cycle,
            "truncated": chain.truncated,
        })),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn memory_update(
    mind: &Mind,
    allow_admin_writes: bool,
    record_id: &str,
    expected_revision: NonZeroU64,
    idempotency_key: &str,
    content: Value,
) -> Result<Value, CliError> {
    if !allow_admin_writes {
        return Err(CliError::admin_writes_disabled("memory update"));
    }
    validate_idempotency_key(idempotency_key)?;
    if !content.is_object() {
        return Err(CliError::invalid_input(
            "memory update content must be a JSON object (e.g. {\"text\":\"...\"})",
        ));
    }
    let body = json!({
        "space_id": mind.row().id.as_str(),
        "record_id": record_id,
        "content": content,
        "expected_revision": expected_revision.get(),
        "idempotency_key": idempotency_key,
    });
    let request: MemoryRecordsUpdateRequest = serde_json::from_value(body).map_err(|err| {
        CliError::invalid_input(format!("invalid memory update parameters: {err}"))
    })?;
    match mind.update_record(&request).await {
        SpokeResult::Ok(response) => serde_json::to_value(response).map_err(|err| {
            CliError::internal(format!("failed to serialize memory update response: {err}"))
        }),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

pub async fn memory_delete(
    mind: &Mind,
    allow_admin_writes: bool,
    record_id: &str,
    expected_revision: NonZeroU64,
    idempotency_key: &str,
    reason: Option<&str>,
) -> Result<Value, CliError> {
    if !allow_admin_writes {
        return Err(CliError::admin_writes_disabled("memory delete"));
    }
    validate_idempotency_key(idempotency_key)?;
    let mut body = json!({
        "space_id": mind.row().id.as_str(),
        "record_id": record_id,
        "expected_revision": expected_revision.get(),
        "idempotency_key": idempotency_key,
    });
    if let Some(reason) = reason {
        body["reason"] = Value::String(reason.to_owned());
    }
    let request: MemoryRecordsDeleteRequest = serde_json::from_value(body).map_err(|err| {
        CliError::invalid_input(format!("invalid memory delete parameters: {err}"))
    })?;
    match mind.delete_record(&request).await {
        SpokeResult::Ok(response) => serde_json::to_value(response).map_err(|err| {
            CliError::internal(format!("failed to serialize memory delete response: {err}"))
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

fn write_lint_failed_error(report: &WriteLintReport) -> CliError {
    let violations =
        serde_json::to_value(&report.violations).unwrap_or_else(|_| Value::Array(Vec::new()));
    CliError::new(
        "WRITE_LINT_FAILED",
        "write failed lint checks",
        Some(json!({
            "code": "WRITE_LINT_FAILED",
            "violations": violations,
            "retry_class": "terminal",
        })),
        EXIT_INVALID_INPUT,
    )
}

/// Read-only Write Lint precheck: return `{ok, violations}` when clean, otherwise the structured
/// `WRITE_LINT_FAILED` refusal. Writes nothing.
pub async fn lint_write(mind: &Mind, request: WriteLintRequest) -> Result<Value, CliError> {
    match mind.lint_write(request).await {
        SpokeResult::Ok(report) => {
            if report.ok {
                serde_json::to_value(&report).map_err(|err| {
                    CliError::internal(format!("failed to serialize write lint report: {err}"))
                })
            } else {
                Err(write_lint_failed_error(&report))
            }
        }
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

/// Admin-controlled cognition append through `Mind::cognition_append`.
///
/// The runtime owns live grants, idempotency replay, provenance, Write Lint, cited-evidence
/// existence/readability and carrier revision checks; this wrapper only validates the boundary
/// idempotency key and revision and renders the `CognitionAppendOutcome`.
pub async fn cognition_append(
    mind: &Mind,
    allow_admin_writes: bool,
    record: Value,
    expected_carrier_revision: u64,
    idempotency_key: &str,
) -> Result<Value, CliError> {
    if !allow_admin_writes {
        return Err(CliError::admin_writes_disabled("cognition append"));
    }
    validate_idempotency_key(idempotency_key)?;
    if expected_carrier_revision == 0 {
        return Err(CliError::invalid_input(
            "expected_carrier_revision must be greater than 0",
        ));
    }
    let request = CognitionAppendRequest {
        record,
        expected_carrier_revision,
        idempotency_key: idempotency_key.to_owned(),
    };
    match mind.cognition_append(request).await {
        SpokeResult::Ok(outcome) => Ok(json!({
            "record_id": outcome.record_id,
            "carrier_revision": outcome.carrier_revision,
            "append_seq": outcome.append_seq,
            "receipt": receipt_to_json(&outcome.receipt),
            "replayed": outcome.replayed,
        })),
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

/// Write one admin-gated bare-Git source document (`spec.*`) through the runtime document gate.
///
/// Boxed so debug builds of the runtime document gate stay off the caller's stack.
pub fn source_write<'a>(
    mind: &'a Mind,
    allow_admin_writes: bool,
    params: SourceWriteParams<'a>,
) -> Pin<Box<dyn Future<Output = Result<Value, CliError>> + 'a>> {
    Box::pin(async move {
        if !allow_admin_writes {
            return Err(CliError::admin_writes_disabled("source write"));
        }
        validate_idempotency_key(params.request_id)?;
        let document = SourceDocument {
            entry_id: params.entry_id.to_owned(),
            bytes: params.content.to_owned(),
        };
        match mind
            .write_document_with_receipt(
                &document,
                params.expected_base_revision,
                params.request_id,
            )
            .await
        {
            SpokeResult::Ok((entry, replayed)) => Ok(json!({
                "entry": entry,
                "replayed": replayed,
            })),
            SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
        }
    })
}

/// Import one admin-gated batch of path-carrying source documents through the same gate.
///
/// Boxed so debug builds of the runtime document gate stay off the caller's stack.
pub fn source_import<'a>(
    mind: &'a Mind,
    allow_admin_writes: bool,
    batch_id: &'a str,
    documents: &'a [SourceDocumentInput],
) -> Pin<Box<dyn Future<Output = Result<Value, CliError>> + 'a>> {
    Box::pin(async move {
        if !allow_admin_writes {
            return Err(CliError::admin_writes_disabled("source import"));
        }
        validate_idempotency_key(batch_id)?;
        match mind.import_source_documents(batch_id, documents).await {
            SpokeResult::Ok(result) => serde_json::to_value(result).map_err(|err| {
                CliError::internal(format!("failed to serialize source import result: {err}"))
            }),
            SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
        }
    })
}

/// Decide and settle one capture through the injected reasoner (`Mind::absorb`), returning the
/// candidate outcomes, receipt, and replay flag.
pub async fn absorb(mind: &Mind, params: CaptureParams<'_>) -> Result<Value, CliError> {
    validate_idempotency_key(params.idempotency_key)?;
    if !params.content.is_object() {
        return Err(CliError::invalid_input(
            "absorb content must be a JSON object (e.g. {\"text\":\"...\"})",
        ));
    }
    validate_capture_extensions(&params.extensions)?;
    let request = Capture {
        subject: params.subject,
        context: params.context,
        content: &params.content,
        occurred_at: params.occurred_at,
        kind_hint: params.kind_hint,
        idempotency_key: params.idempotency_key,
        extensions: Some(&params.extensions),
    };
    match mind.absorb_with_receipt(&request).await {
        SpokeResult::Ok(outcome) => Ok(json!({
            "response": absorb_outcomes_to_json(&outcome.response),
            "receipt": receipt_to_json(&outcome.receipt),
            "replayed": outcome.replayed,
        })),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

fn absorb_outcomes_to_json(outcomes: &[AbsorbCandidateOutcome]) -> Value {
    Value::Array(outcomes.iter().map(absorb_outcome_to_json).collect())
}

fn absorb_outcome_to_json(outcome: &AbsorbCandidateOutcome) -> Value {
    match outcome {
        AbsorbCandidateOutcome::Settled {
            candidate_id,
            record_ids,
        } => json!({
            "status": "settled",
            "candidate_id": candidate_id,
            "record_ids": record_ids,
        }),
        AbsorbCandidateOutcome::Pending { candidate_id } => json!({
            "status": "pending",
            "candidate_id": candidate_id,
        }),
        AbsorbCandidateOutcome::Dropped { candidate_id } => json!({
            "status": "dropped",
            "candidate_id": candidate_id,
        }),
    }
}

/// Sweep and settle pending candidates for one subject through the injected reasoner.
pub async fn absorb_pending(
    mind: &Mind,
    params: AbsorbPendingParams<'_>,
) -> Result<Value, CliError> {
    validate_idempotency_key(params.idempotency_key)?;
    if !(1..=256).contains(&params.max_candidates) {
        return Err(CliError::invalid_input(
            "max-candidates must be between 1 and 256",
        ));
    }
    let request = AbsorbPendingRequest {
        subject_id: params.subject,
        context: params.context,
        max_candidates: params.max_candidates,
        idempotency_key: params.idempotency_key,
        cursor: params.cursor,
        skip_escalated: params.skip_escalated,
    };
    match mind.absorb_pending(&request).await {
        SpokeResult::Ok(report) => Ok(absorb_pending_report_to_json(&report)),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

fn absorb_pending_report_to_json(report: &AbsorbPendingReport) -> Value {
    let items: Vec<Value> = report
        .items
        .iter()
        .map(|item| {
            let mut value = absorb_outcome_to_json(&item.outcome);
            if let Some(escalation) = &item.escalation {
                value["escalation"] = json!({
                    "candidate_id": escalation.candidate_id,
                    "rationale": escalation.rationale,
                    "cited_record_ids": escalation.cited_record_ids,
                });
            }
            value
        })
        .collect();
    json!({
        "items": items,
        "has_more": report.has_more,
        "next_cursor": report.next_cursor,
    })
}

/// Consolidate one subject's live Memory records into Knowledge and Cognition through the
/// injected reasoner (`Mind::consolidate`), returning the report JSON.
pub async fn consolidate(mind: &Mind, params: ConsolidateParams<'_>) -> Result<Value, CliError> {
    validate_idempotency_key(params.idempotency_key)?;
    if !(1..=256).contains(&params.max_records) {
        return Err(CliError::invalid_input(
            "max-records must be between 1 and 256",
        ));
    }
    let request = ConsolidateRequest {
        subject_id: params.subject,
        context: params.context,
        max_records: params.max_records,
        target: params.target,
        idempotency_key: params.idempotency_key,
        cursor: params.cursor,
    };
    match mind.consolidate(&request).await {
        SpokeResult::Ok(report) => consolidate_report_to_json(&report),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

fn consolidate_report_to_json(report: &ConsolidateReport) -> Result<Value, CliError> {
    serde_json::to_value(report).map_err(|err| {
        CliError::internal(format!("failed to serialize consolidation report: {err}"))
    })
}

/// Deliberate one cognition target over explicit evidence through the runtime's
/// `deliberation` leg (`Mind::deliberate`).
#[cfg(feature = "deliberation")]
pub async fn deliberate(
    mind: &Mind,
    target_json: &str,
    evidence_json: &str,
    timeout_ms: u64,
    idempotency_key: Option<&str>,
) -> Result<Value, CliError> {
    let target: CognitionTarget = serde_json::from_str(target_json)
        .map_err(|err| CliError::invalid_input(format!("invalid CognitionTarget JSON: {err}")))?;
    let parsed_evidence: Value = serde_json::from_str(evidence_json)
        .map_err(|err| CliError::invalid_input(format!("invalid evidence JSON: {err}")))?;
    let items = match parsed_evidence {
        Value::Null => Vec::new(),
        Value::Array(items) => items,
        _ => {
            return Err(CliError::invalid_input(
                "evidence must be a JSON array of {\"id\": string, \"text\": string} objects",
            ));
        }
    };
    let mut owned: Vec<(String, String)> = Vec::with_capacity(items.len());
    for item in items {
        let Some(object) = item.as_object() else {
            return Err(CliError::invalid_input(
                "each evidence entry must be a JSON object with string id and text",
            ));
        };
        let Some(id) = object.get("id").and_then(Value::as_str) else {
            return Err(CliError::invalid_input(
                "each evidence entry requires a string id",
            ));
        };
        let Some(text) = object.get("text").and_then(Value::as_str) else {
            return Err(CliError::invalid_input(
                "each evidence entry requires a string text",
            ));
        };
        owned.push((id.to_owned(), text.to_owned()));
    }
    let evidence: Vec<Evidence<'_>> = owned
        .iter()
        .map(|(id, text)| Evidence {
            id: id.as_str(),
            text: text.as_str(),
        })
        .collect();
    if timeout_ms == 0 {
        return Err(CliError::invalid_input("timeout_ms must be greater than 0"));
    }
    if let Some(key) = idempotency_key {
        validate_idempotency_key(key)?;
    }
    let outcome = match mind
        .deliberate(&Deliberation {
            target: &target,
            evidence: &evidence,
            timeout: std::time::Duration::from_millis(timeout_ms),
            idempotency_key,
        })
        .await
    {
        SpokeResult::Ok(outcome) => outcome,
        SpokeResult::Reject(reject) => return Err(CliError::from_reject(reject)),
    };
    deliberate_outcome_to_json(outcome)
}

#[cfg(feature = "deliberation")]
fn deliberate_outcome_to_json(outcome: DeliberateOutcome) -> Result<Value, CliError> {
    match outcome {
        DeliberateOutcome::Settled {
            verdict,
            record,
            mind_state_version,
            judgment,
        } => Ok(json!({
            "status": "settled",
            "verdict": verdict,
            "record": serde_json::to_value(&record).map_err(|err| {
                CliError::internal(format!("failed to serialize cognition record: {err}"))
            })?,
            "mind_state_version": mind_state_version,
            "judgment": serde_json::to_value(&judgment).map_err(|err| {
                CliError::internal(format!("failed to serialize judgment: {err}"))
            })?,
        })),
        DeliberateOutcome::NeedsReview {
            verdict,
            draft,
            judgment,
        } => Ok(json!({
            "status": "needs_review",
            "verdict": verdict,
            "draft": serde_json::to_value(&draft).map_err(|err| {
                CliError::internal(format!("failed to serialize cognition draft: {err}"))
            })?,
            "judgment": serde_json::to_value(&judgment).map_err(|err| {
                CliError::internal(format!("failed to serialize judgment: {err}"))
            })?,
        })),
        DeliberateOutcome::NoChange { verdict, judgment } => Ok(json!({
            "status": "no_change",
            "verdict": verdict,
            "judgment": serde_json::to_value(&judgment).map_err(|err| {
                CliError::internal(format!("failed to serialize judgment: {err}"))
            })?,
        })),
    }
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

/// List every live escalation marker in this Mind (`Mind::list_escalations`).
pub async fn escalations_list(mind: &Mind) -> Result<Value, CliError> {
    match mind.list_escalations().await {
        SpokeResult::Ok(escalations) => Ok(json!({ "escalations": escalations })),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

/// Admin write: dismiss one escalation marker after checking a live space-wide `review` or
/// `admin` grant (`Mind::dismiss_escalation` keeps its own live `recall` admission).
pub async fn escalation_dismiss(
    mind: &Mind,
    allow_admin_writes: bool,
    principal_id: &str,
    escalation_id: &str,
) -> Result<Value, CliError> {
    if !allow_admin_writes {
        return Err(CliError::admin_writes_disabled("escalations dismiss"));
    }
    ensure_live_escalation_dismiss_grant(mind, principal_id).await?;
    match mind.dismiss_escalation(escalation_id).await {
        SpokeResult::Ok(escalation) => serde_json::to_value(escalation).map_err(|err| {
            CliError::internal(format!("failed to serialize dismissed escalation: {err}"))
        }),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

async fn ensure_live_escalation_dismiss_grant(
    mind: &Mind,
    principal_id: &str,
) -> Result<(), CliError> {
    let now = Utc::now();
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
                if !grant_covers_space(grant, principal_id, now) {
                    continue;
                }
                if let Some(caps) = grant.get("capabilities").and_then(Value::as_array) {
                    if caps
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|cap| cap == "review" || cap == "admin")
                    {
                        return Ok(());
                    }
                }
            }
        }
        match value.get("next_cursor").and_then(Value::as_str) {
            Some(next) if !next.is_empty() => cursor = Some(next.to_owned()),
            _ => break,
        }
    }
    Err(CliError::new(
        "NOT_AUTHORIZED",
        "escalations dismiss requires a live space-wide grant carrying review or admin",
        Some(json!({
            "missing_capabilities": ["review|admin"],
            "required_capabilities": ["review", "admin"],
            "pre_checked": true,
        })),
        EXIT_NOT_AUTHORIZED,
    ))
}

fn grant_covers_space(grant: &Value, principal_id: &str, now: DateTime<Utc>) -> bool {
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
    if !matches!(grant.get("subject_id"), None | Some(Value::Null)) {
        return false;
    }
    match grant.get("context_ids") {
        None | Some(Value::Null) => {}
        Some(Value::Array(contexts)) if contexts.is_empty() => {}
        Some(_) => return false,
    }
    match grant.get("shared_access") {
        None | Some(Value::Null) => {}
        Some(Value::Bool(false)) => {}
        Some(_) => return false,
    }
    true
}

/// Admin read: report retained receipt, journal, escalation, and candidate counts.
pub async fn retention_stats(mind: &Mind, allow_admin_writes: bool) -> Result<Value, CliError> {
    if !allow_admin_writes {
        return Err(CliError::admin_writes_disabled("retention stats"));
    }
    match mind.retention_stats().await {
        SpokeResult::Ok(stats) => Ok(json!({
            "pending_receipts": stats.pending_receipts,
            "settled_receipts": stats.settled_receipts,
            "settled_receipts_with_payload": stats.settled_receipts_with_payload,
            "applied_journal_rows": stats.applied_journal_rows,
            "unsettled_journal_rows": stats.unsettled_journal_rows,
            "escalation_markers": stats.escalation_markers,
            "pending_candidates": stats.pending_candidates,
            "consumed_candidates": stats.consumed_candidates,
        })),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
    }
}

/// Admin write: compact expired receipts, journal rows, and pending candidates at `now`.
pub async fn retention_compact(
    mind: &Mind,
    allow_admin_writes: bool,
    now: Option<DateTime<Utc>>,
) -> Result<Value, CliError> {
    if !allow_admin_writes {
        return Err(CliError::admin_writes_disabled("retention compact"));
    }
    match mind.compact_retention(now.unwrap_or_else(Utc::now)).await {
        SpokeResult::Ok(report) => serde_json::to_value(report).map_err(|err| {
            CliError::internal(format!("failed to serialize retention report: {err}"))
        }),
        SpokeResult::Reject(reject) => Err(CliError::from_reject(reject)),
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

const KNOWLEDGE_SHORTHAND_KEYS: &[&str] = &[
    "canonical_name",
    "title",
    "summary",
    "content",
    "text",
    "entry_type",
    "entry_id",
    "status",
    "schema_version",
    "revision",
    "tags",
    "source_id",
    "source_anchor",
];

const COGNITION_SHORTHAND_KEYS: &[&str] = &[
    "statement",
    "evidence",
    "record_id",
    "kind",
    "holder_id",
    "target_id",
    "q_value",
    "assessor_id",
    "assessed_at",
    "effective_at",
];

const REVIEW_SHORTHAND_KEYS: &[&str] = &[
    "action",
    "rationale",
    "reason",
    "content_override",
    "kind",
    "fragments",
];

fn opt_string_arg(args: &Value, field: &str) -> Result<Option<String>, CliError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(CliError::invalid_input(format!(
            "field '{field}' must be a string"
        ))),
    }
}

fn opt_u64_arg(args: &Value, field: &str) -> Result<Option<u64>, CliError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number.as_u64().map(Some).ok_or_else(|| {
            CliError::invalid_input(format!("field '{field}' must be an unsigned integer"))
        }),
        Some(_) => Err(CliError::invalid_input(format!(
            "field '{field}' must be an unsigned integer"
        ))),
    }
}

fn opt_string_array_arg(args: &Value, field: &str) -> Result<Option<Vec<String>>, CliError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let value = item.as_str().ok_or_else(|| {
                    CliError::invalid_input(format!("field '{field}[{index}]' must be a string"))
                })?;
                out.push(value.to_owned());
            }
            Ok(Some(out))
        }
        Some(_) => Err(CliError::invalid_input(format!(
            "field '{field}' must be an array of strings"
        ))),
    }
}

fn shorthand_key_present(args: &Value, keys: &[&str]) -> bool {
    keys.iter()
        .any(|key| args.get(*key).is_some_and(|value| !value.is_null()))
}

fn fnv1a64_hash(parts: &[&str]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for byte in part.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn short_hash(parts: &[&str]) -> String {
    let hex = format!("{:016x}", fnv1a64_hash(parts));
    hex[..12].to_owned()
}

fn shorthand_slug(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        let normalized = if ch.is_ascii_alphanumeric() {
            ch.to_ascii_lowercase()
        } else {
            '-'
        };
        if normalized == '-' && (out.is_empty() || out.ends_with('-')) {
            continue;
        }
        out.push(normalized);
        if out.len() >= 32 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "entry".to_owned()
    } else {
        trimmed
    }
}

fn resolve_canonical_name(args: &Value) -> Result<String, CliError> {
    let canonical = opt_string_arg(args, "canonical_name")?;
    let title = opt_string_arg(args, "title")?;
    let name = match (canonical, title) {
        (Some(a), Some(b)) if a != b => {
            return Err(CliError::invalid_input(
                "canonical_name and title must match when both are provided",
            ))
        }
        (Some(a), _) | (_, Some(a)) => a,
        (None, None) => return Err(CliError::invalid_input(
            "shorthand knowledge entry requires 'canonical_name' or 'title' (or pass raw 'entry')",
        )),
    };
    if name.trim().is_empty() {
        return Err(CliError::invalid_input("canonical_name must not be empty"));
    }
    Ok(name)
}

fn resolve_text_arg(args: &Value, first: &str, second: &str) -> Result<Option<String>, CliError> {
    let a = opt_string_arg(args, first)?;
    let b = opt_string_arg(args, second)?;
    match (a, b) {
        (Some(a), Some(b)) if a != b => Err(CliError::invalid_input(format!(
            "{first} and {second} must match when both are provided"
        ))),
        (Some(a), _) | (_, Some(a)) => Ok(Some(a)),
        (None, None) => Ok(None),
    }
}

fn build_source_anchor(
    args: &Value,
    source_id: &Option<String>,
    entry_id: &str,
) -> Result<Value, CliError> {
    let explicit = match args.get("source_anchor") {
        None | Some(Value::Null) => None,
        Some(value) if value.is_object() => Some(value.clone()),
        Some(_) => {
            return Err(CliError::invalid_input(
                "field 'source_anchor' must be a JSON object",
            ))
        }
    };
    let mut anchor = explicit.unwrap_or_else(|| json!({}));
    let resolved_source_id = match source_id {
        Some(id) if !id.trim().is_empty() => id.clone(),
        _ => anchor
            .get("source_id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("manual:{entry_id}")),
    };
    if anchor.get("schema_version").is_none() {
        anchor["schema_version"] = json!(1);
    }
    if anchor.get("source_id").is_none() {
        anchor["source_id"] = Value::String(resolved_source_id);
    }
    if !anchor.get("extensions").is_some_and(Value::is_object) {
        anchor["extensions"] = json!({ "mindcore": {} });
    } else if anchor["extensions"].get("mindcore").is_none() {
        anchor["extensions"]["mindcore"] = json!({});
    }
    Ok(anchor)
}

/// Build a valid `KnowledgeEntry` from raw `entry` or ergonomic shorthand arguments.
///
/// Raw `entry` stays unchanged when no shorthand key is present; mixing raw and shorthand fields
/// is `INVALID_INPUT`.
pub fn build_knowledge_entry_from_args(
    args: &Value,
    idempotency_key: &str,
) -> Result<KnowledgeEntry, CliError> {
    let raw = match args.get("entry") {
        None | Some(Value::Null) => None,
        Some(value) if value.is_object() => Some(value),
        Some(_) => {
            return Err(CliError::invalid_input(
                "field 'entry' must be a JSON object",
            ))
        }
    };
    let shorthand = shorthand_key_present(args, KNOWLEDGE_SHORTHAND_KEYS);
    if raw.is_some() && shorthand {
        return Err(CliError::invalid_input(
            "provide either raw 'entry' or shorthand fields, not both",
        ));
    }
    if let Some(entry) = raw {
        return serde_json::from_value(entry.clone())
            .map_err(|err| CliError::invalid_input(format!("invalid KnowledgeEntry: {err}")));
    }
    let canonical_name = resolve_canonical_name(args)?;
    let summary = opt_string_arg(args, "summary")?;
    let content = resolve_text_arg(args, "content", "text")?;
    let entry_type = opt_string_arg(args, "entry_type")?.unwrap_or_else(|| "fact".to_owned());
    let status = opt_string_arg(args, "status")?.unwrap_or_else(|| "confirmed".to_owned());
    let schema_version = opt_u64_arg(args, "schema_version")?.unwrap_or(1);
    if schema_version == 0 {
        return Err(CliError::invalid_input(
            "field 'schema_version' must be greater than 0",
        ));
    }
    let revision = opt_u64_arg(args, "revision")?.unwrap_or(1);
    let tags = opt_string_array_arg(args, "tags")?.unwrap_or_default();
    let entry_id = match opt_string_arg(args, "entry_id")? {
        Some(id) if !id.trim().is_empty() => id,
        Some(_) => return Err(CliError::invalid_input("entry_id must not be empty")),
        None => format!(
            "ke.{}-{}",
            shorthand_slug(&canonical_name),
            short_hash(&[&canonical_name, idempotency_key])
        ),
    };
    let source_id = opt_string_arg(args, "source_id")?;
    let source_anchor = build_source_anchor(args, &source_id, &entry_id)?;
    let mut body = Map::new();
    if let Some(summary) = summary {
        body.insert("summary".to_owned(), Value::String(summary));
    }
    if !tags.is_empty() {
        body.insert("tags".to_owned(), json!(tags));
    }
    if let Some(content) = content {
        body.insert("state".to_owned(), json!({ "content": content }));
    }
    let entry_json = json!({
        "entry_id": entry_id,
        "entry_type": entry_type,
        "canonical_name": canonical_name,
        "status": status,
        "schema_version": schema_version,
        "revision": revision,
        "body": Value::Object(body),
        "extensions": {},
        "modules": {},
        "source_anchor": source_anchor,
    });
    serde_json::from_value(entry_json)
        .map_err(|err| CliError::invalid_input(format!("invalid shorthand KnowledgeEntry: {err}")))
}

fn normalize_evidence(value: Option<&Value>) -> Result<Vec<Value>, CliError> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Err(CliError::invalid_input(
            "shorthand cognition append requires non-empty 'evidence' array (or pass raw 'record')",
        ));
    };
    let items = value.as_array().ok_or_else(|| {
        CliError::invalid_input(
            "field 'evidence' must be an array of id strings or {kind,id} objects",
        )
    })?;
    if items.is_empty() {
        return Err(CliError::invalid_input(
            "field 'evidence' must not be empty",
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        match item {
            Value::String(id) if !id.trim().is_empty() => {
                let kind = if id.starts_with("rec") {
                    "memory_record"
                } else {
                    "knowledge_entry"
                };
                out.push(json!({
                    "kind": kind,
                    "namespace": "mindcore",
                    "id": id,
                }));
            }
            Value::Object(object) => {
                let id = object
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.trim().is_empty())
                    .ok_or_else(|| {
                        CliError::invalid_input(format!(
                            "evidence[{index}] requires a non-empty string 'id'"
                        ))
                    })?;
                let kind = object
                    .get("kind")
                    .and_then(Value::as_str)
                    .filter(|kind| !kind.trim().is_empty())
                    .unwrap_or("knowledge_entry");
                let namespace = object
                    .get("namespace")
                    .and_then(Value::as_str)
                    .filter(|namespace| !namespace.trim().is_empty())
                    .unwrap_or("mindcore");
                out.push(json!({
                    "kind": kind,
                    "namespace": namespace,
                    "id": id,
                }));
            }
            _ => {
                return Err(CliError::invalid_input(format!(
                    "evidence[{index}] must be an id string or {{kind,id}} object"
                )))
            }
        }
    }
    Ok(out)
}

/// Build a belief cognition record from raw `record` or ergonomic shorthand arguments.
///
/// The belief shape mirrors the runtime's validated belief record: `kind`/`order`/`record_id`,
/// `holder`/`target`/`assessor`, `assessor_role`, `basis.evidence`, `assessment_context`, `view`,
/// `q`, timestamps and `extensions`. Mixing raw `record` with shorthand keys is `INVALID_INPUT`.
pub fn build_cognition_record_from_args(
    args: &Value,
    principal_id: &str,
    carrier_entry_id: &str,
    mind_id: &str,
    idempotency_key: &str,
) -> Result<Value, CliError> {
    let raw = match args.get("record") {
        None | Some(Value::Null) => None,
        Some(value) if value.is_object() => Some(value),
        Some(_) => {
            return Err(CliError::invalid_input(
                "field 'record' must be a JSON object",
            ))
        }
    };
    let shorthand = shorthand_key_present(args, COGNITION_SHORTHAND_KEYS);
    if raw.is_some() && shorthand {
        return Err(CliError::invalid_input(
            "provide either raw 'record' or shorthand fields, not both",
        ));
    }
    if let Some(record) = raw {
        return Ok(record.clone());
    }
    let statement = opt_string_arg(args, "statement")?
        .filter(|statement| !statement.trim().is_empty())
        .ok_or_else(|| {
            CliError::invalid_input(
                "shorthand cognition append requires non-empty 'statement' (or pass raw 'record')",
            )
        })?;
    let kind = opt_string_arg(args, "kind")?.unwrap_or_else(|| "belief".to_owned());
    if kind != "belief" {
        return Err(CliError::invalid_input(format!(
            "shorthand cognition append supports kind 'belief' only; pass raw 'record' for kind '{kind}'"
        )));
    }
    let record_id = match opt_string_arg(args, "record_id")? {
        Some(id) if !id.trim().is_empty() => id,
        Some(_) => return Err(CliError::invalid_input("record_id must not be empty")),
        None => format!("cog_{}", short_hash(&[&statement, idempotency_key])),
    };
    let holder_id = match opt_string_arg(args, "holder_id")? {
        Some(id) if !id.trim().is_empty() => id,
        Some(_) => return Err(CliError::invalid_input("holder_id must not be empty")),
        None => carrier_entry_id.to_owned(),
    };
    let target_id = match opt_string_arg(args, "target_id")? {
        Some(id) if !id.trim().is_empty() => id,
        Some(_) => return Err(CliError::invalid_input("target_id must not be empty")),
        None => format!("prop_{record_id}"),
    };
    let assessor_id = match opt_string_arg(args, "assessor_id")? {
        Some(id) if !id.trim().is_empty() => id,
        Some(_) => return Err(CliError::invalid_input("assessor_id must not be empty")),
        None => principal_id.to_owned(),
    };
    let q_value = match args.get("q_value") {
        None | Some(Value::Null) => 0.8,
        Some(value) => value
            .as_f64()
            .filter(|number| number.is_finite() && (0.0..=1.0).contains(number))
            .ok_or_else(|| {
                CliError::invalid_input("field 'q_value' must be a number between 0 and 1")
            })?,
    };
    let evidence = normalize_evidence(args.get("evidence"))?;
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    let assessed_at = opt_string_arg(args, "assessed_at")?.unwrap_or_else(|| now.clone());
    let effective_at = opt_string_arg(args, "effective_at")?.unwrap_or(now);
    Ok(json!({
        "kind": "belief",
        "order": 1,
        "record_id": record_id,
        "holder": {
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": holder_id,
        },
        "target": {
            "carrier": {
                "kind": "knowledge_entry",
                "namespace": "mindcore",
                "id": carrier_entry_id,
            },
            "target_id": target_id,
            "kind": "proposition",
            "text": statement,
        },
        "assessor": {
            "kind": "principal",
            "namespace": "mindcore",
            "id": assessor_id,
        },
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": evidence,
        },
        "assessment_context": { "context_id": mind_id },
        "assessed_at": assessed_at,
        "effective_at": effective_at,
        "view": "current",
        "q": {
            "value": q_value,
            "assertion": "belief_attribution",
            "method": "two_witness_reports",
            "calibration": "uncalibrated",
        },
        "extensions": {},
    }))
}

/// Build a `MemoryCandidatesReviewDecision` from raw `decision` or shorthand `action` + optional
/// decision fields. Mixing raw `decision` with shorthand keys is `INVALID_INPUT`.
pub fn build_review_decision_from_args(
    args: &Value,
) -> Result<MemoryCandidatesReviewDecision, CliError> {
    let raw = match args.get("decision") {
        None | Some(Value::Null) => None,
        Some(value) if value.is_object() => Some(value),
        Some(_) => {
            return Err(CliError::invalid_input(
                "field 'decision' must be a JSON object",
            ))
        }
    };
    let shorthand = shorthand_key_present(args, REVIEW_SHORTHAND_KEYS);
    if raw.is_some() && shorthand {
        return Err(CliError::invalid_input(
            "provide either raw 'decision' or shorthand fields, not both",
        ));
    }
    if let Some(decision) = raw {
        return serde_json::from_value(decision.clone())
            .map_err(|err| CliError::invalid_input(format!("invalid review decision: {err}")));
    }
    let action = opt_string_arg(args, "action")?.ok_or_else(|| {
        CliError::invalid_input("missing required field 'action' (or pass raw 'decision')")
    })?;
    let mut decision = Map::new();
    decision.insert("action".to_owned(), Value::String(action));
    for field in ["content_override", "kind", "fragments"] {
        if let Some(value) = args.get(field).filter(|value| !value.is_null()) {
            decision.insert(field.to_owned(), value.clone());
        }
    }
    let rationale = opt_string_arg(args, "rationale")?;
    let reason = opt_string_arg(args, "reason")?;
    let resolved = match (rationale, reason) {
        (Some(a), Some(b)) if a != b => {
            return Err(CliError::invalid_input(
                "rationale and reason must match when both are provided",
            ));
        }
        (Some(a), _) | (_, Some(a)) => Some(a),
        (None, None) => None,
    };
    if let Some(rationale) = resolved {
        decision.insert("rationale".to_owned(), Value::String(rationale));
    }
    serde_json::from_value(Value::Object(decision))
        .map_err(|err| CliError::invalid_input(format!("invalid review decision: {err}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grant_covers_space_requires_space_wide_live_grant_for_the_caller() {
        let now = Utc::now();
        let future = (now + chrono::Duration::hours(1)).to_rfc3339();
        let base = json!({
            "principal_id": "agent_a",
            "revoked_at": null,
            "expires_at": future,
            "subject_id": null,
            "context_ids": null,
            "shared_access": false,
        });
        assert!(grant_covers_space(&base, "agent_a", now));
        assert!(!grant_covers_space(&base, "agent_b", now));

        let mut absent = base.clone();
        absent.as_object_mut().unwrap().remove("context_ids");
        absent.as_object_mut().unwrap().remove("shared_access");
        assert!(grant_covers_space(&absent, "agent_a", now));

        let mut empty_contexts = base.clone();
        empty_contexts["context_ids"] = json!([]);
        assert!(grant_covers_space(&empty_contexts, "agent_a", now));

        let mut declared_shared = base.clone();
        declared_shared["shared_access"] = json!(true);
        assert!(!grant_covers_space(&declared_shared, "agent_a", now));

        let mut context_scoped = base.clone();
        context_scoped["context_ids"] = json!(["ctx-a"]);
        assert!(!grant_covers_space(&context_scoped, "agent_a", now));

        let mut wrong_context_type = base.clone();
        wrong_context_type["context_ids"] = json!("ctx-a");
        assert!(!grant_covers_space(&wrong_context_type, "agent_a", now));

        let mut subject_scoped = base.clone();
        subject_scoped["subject_id"] = json!("subj_1");
        assert!(!grant_covers_space(&subject_scoped, "agent_a", now));

        let mut revoked = base.clone();
        revoked["revoked_at"] = json!(future.clone());
        assert!(!grant_covers_space(&revoked, "agent_a", now));

        let mut expired = base.clone();
        expired["expires_at"] = json!((now - chrono::Duration::hours(1)).to_rfc3339());
        assert!(!grant_covers_space(&expired, "agent_a", now));
    }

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

    #[test]
    fn knowledge_shorthand_builds_valid_entry_with_defaults_and_deterministic_id() {
        let args = json!({
            "title": "North Gate Policy",
            "summary": "the north gate closes at dusk",
            "text": "longer explanation",
            "tags": ["policy", "gate"],
        });
        let entry = build_knowledge_entry_from_args(&args, "key-1").expect("entry");
        assert_eq!(entry.canonical_name.as_str(), "North Gate Policy");
        assert_eq!(entry.entry_type, "fact");
        assert_eq!(entry.status, "confirmed");
        assert_eq!(entry.schema_version.get(), 1);
        assert_eq!(entry.revision, Some(1));
        assert_eq!(
            entry.body.summary.as_deref(),
            Some("the north gate closes at dusk")
        );
        assert_eq!(entry.body.tags, vec!["policy", "gate"]);
        assert_eq!(
            entry.body.state.get("content"),
            Some(&json!("longer explanation"))
        );
        let expected_id = format!(
            "ke.{}-{}",
            shorthand_slug("North Gate Policy"),
            short_hash(&["North Gate Policy", "key-1"])
        );
        assert_eq!(entry.entry_id, expected_id);
        let anchor = entry.source_anchor.as_ref().expect("anchor");
        assert_eq!(anchor.source_id, format!("manual:{expected_id}"));
        assert_eq!(anchor.schema_version.get(), 1);
        assert!(anchor
            .extensions
            .0
            .keys()
            .any(|key| key.as_str() == "mindcore"));

        let again = build_knowledge_entry_from_args(&args, "key-1").expect("entry again");
        assert_eq!(again.entry_id, expected_id);
        let other_key = build_knowledge_entry_from_args(&args, "key-2").expect("other key");
        assert_ne!(other_key.entry_id, expected_id);
    }

    #[test]
    fn knowledge_shorthand_keeps_summary_and_content_in_distinct_body_fields() {
        let content_only = json!({
            "canonical_name": "Content Only Entry",
            "content": "content-only body",
        });
        let entry = build_knowledge_entry_from_args(&content_only, "key").expect("entry");
        assert_eq!(entry.body.summary, None);
        assert_eq!(
            entry.body.state.get("content"),
            Some(&json!("content-only body"))
        );

        let summary_only = json!({
            "canonical_name": "Summary Only Entry",
            "summary": "summary-only body",
        });
        let entry = build_knowledge_entry_from_args(&summary_only, "key").expect("entry");
        assert_eq!(entry.body.summary.as_deref(), Some("summary-only body"));
        assert!(entry.body.state.is_empty());
    }

    #[test]
    fn knowledge_shorthand_respects_explicit_fields_and_rejects_raw_mixing() {
        let args = json!({
            "canonical_name": "Explicit Entry",
            "summary": "explicit summary",
            "entry_id": "ke.explicit",
            "entry_type": "character",
            "status": "provisional",
            "schema_version": 2,
            "revision": 3,
            "source_anchor": {
                "source_id": "docs/source",
                "label": "Source Label"
            },
        });
        let entry = build_knowledge_entry_from_args(&args, "key").expect("entry");
        assert_eq!(entry.entry_id, "ke.explicit");
        assert_eq!(entry.entry_type, "character");
        assert_eq!(entry.status, "provisional");
        assert_eq!(entry.schema_version.get(), 2);
        assert_eq!(entry.revision, Some(3));
        let anchor = entry.source_anchor.as_ref().expect("anchor");
        assert_eq!(anchor.source_id, "docs/source");
        assert_eq!(anchor.label.as_deref(), Some("Source Label"));
        assert!(anchor
            .extensions
            .0
            .keys()
            .any(|key| key.as_str() == "mindcore"));

        let mixed = json!({
            "entry": {
                "entry_id": "ke.raw",
                "entry_type": "fact",
                "canonical_name": "Raw",
                "status": "confirmed",
                "schema_version": 1,
                "body": {},
                "extensions": {},
                "modules": {}
            },
            "summary": "mixing is refused",
        });
        let err = build_knowledge_entry_from_args(&mixed, "key").unwrap_err();
        assert_eq!(err.code, "INVALID_INPUT");
    }

    #[test]
    fn cognition_shorthand_builds_valid_belief_record_and_rejects_mixing() {
        let args = json!({
            "statement": "the gate closes at dusk",
            "evidence": ["ke.evidence", {"kind": "memory_record", "id": "rec_live"}],
            "record_id": "cog_gate",
            "q_value": 0.6,
        });
        let record = build_cognition_record_from_args(
            &args,
            "agent_pm",
            "ke_carrier",
            "mind_test",
            "cog-key",
        )
        .expect("record");
        assert_eq!(record["kind"], "belief");
        assert_eq!(record["order"], 1);
        assert_eq!(record["record_id"], "cog_gate");
        assert_eq!(record["holder"]["id"], "ke_carrier");
        assert_eq!(record["target"]["carrier"]["id"], "ke_carrier");
        assert_eq!(record["target"]["target_id"], "prop_cog_gate");
        assert_eq!(record["target"]["text"], "the gate closes at dusk");
        assert_eq!(record["assessor"]["id"], "agent_pm");
        assert_eq!(record["assessor_role"], "holder_self_report");
        assert_eq!(record["basis"]["kind"], "evidence");
        assert_eq!(
            record["basis"]["evidence"],
            json!([
                {"kind": "knowledge_entry", "namespace": "mindcore", "id": "ke.evidence"},
                {"kind": "memory_record", "namespace": "mindcore", "id": "rec_live"}
            ])
        );
        assert_eq!(record["assessment_context"]["context_id"], "mind_test");
        assert_eq!(record["view"], "current");
        assert_eq!(record["q"]["value"], 0.6);
        assert_eq!(record["q"]["assertion"], "belief_attribution");
        assert_eq!(record["extensions"], json!({}));
        assert!(record["assessed_at"]
            .as_str()
            .is_some_and(|s| s.ends_with('Z')));

        let mixed = json!({
            "record": {"kind": "belief", "record_id": "cog_raw"},
            "statement": "mixed",
        });
        let err = build_cognition_record_from_args(
            &mixed,
            "agent_pm",
            "ke_carrier",
            "mind_test",
            "cog-key",
        )
        .unwrap_err();
        assert_eq!(err.code, "INVALID_INPUT");

        let no_evidence = json!({"statement": "no evidence"});
        let err = build_cognition_record_from_args(
            &no_evidence,
            "agent_pm",
            "ke_carrier",
            "mind_test",
            "cog-key",
        )
        .unwrap_err();
        assert_eq!(err.code, "INVALID_INPUT");
    }

    #[test]
    fn review_shorthand_maps_action_fields_and_rejects_mixing() {
        let drop: MemoryCandidatesReviewDecision =
            build_review_decision_from_args(&json!({"action": "drop", "reason": "duplicate"}))
                .expect("drop decision");
        assert_eq!(
            serde_json::to_value(&drop).expect("decision json"),
            json!({"action": "drop", "rationale": "duplicate"})
        );
        let promote = build_review_decision_from_args(&json!({"action": "promote"}))
            .expect("promote decision");
        assert_eq!(
            serde_json::to_value(&promote).expect("decision json"),
            json!({"action": "promote"})
        );
        let mixed = json!({
            "decision": {"action": "drop"},
            "action": "drop",
        });
        let err = build_review_decision_from_args(&mixed).unwrap_err();
        assert_eq!(err.code, "INVALID_INPUT");
        let matching_aliases = build_review_decision_from_args(&json!({
            "action": "drop",
            "rationale": "duplicate",
            "reason": "duplicate"
        }))
        .expect("matching rationale and reason");
        assert_eq!(
            serde_json::to_value(&matching_aliases).expect("decision json"),
            json!({"action": "drop", "rationale": "duplicate"})
        );
        let conflicting_aliases = build_review_decision_from_args(&json!({
            "action": "drop",
            "rationale": "duplicate",
            "reason": "different"
        }))
        .unwrap_err();
        assert_eq!(conflicting_aliases.code, "INVALID_INPUT");
    }
}
