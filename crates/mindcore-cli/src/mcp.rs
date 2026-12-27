use std::io::{BufRead, Read, Write};
use std::num::{NonZeroU64, NonZeroUsize};

use mindcore_runtime::{KnowledgeAdoptRequest, KnowledgeEntry, MemoryCandidatesReviewDecision};
use serde_json::{json, Value};

use crate::app::MindcoreApp;
use crate::cli::{CandidateStatusArg, ConnectionArgs, ReceiptKind, SourceKindArg};
use crate::context::{block_on, open_mind_with, MindConfig};
use crate::error::CliError;
use crate::meta::{
    TOOL_ABSORB, TOOL_ADOPT, TOOL_CANDIDATES_LIST, TOOL_CAPTURE, TOOL_COGNITION_READ,
    TOOL_DELIBERATE, TOOL_FRAME, TOOL_KNOWLEDGE_GET, TOOL_KNOWLEDGE_HISTORY, TOOL_KNOWLEDGE_LIST,
    TOOL_KNOWLEDGE_PUT, TOOL_KNOWLEDGE_RETIRED, TOOL_KNOWLEDGE_REVOKE, TOOL_KNOWLEDGE_SUPERSEDE,
    TOOL_MEMORY_DELETE, TOOL_MEMORY_UPDATE, TOOL_READ_SOURCE, TOOL_RECALL, TOOL_RECALL_CONTEXT,
    TOOL_REVIEW, TOOL_SEARCH, TOOL_SOURCE_PASSAGE, TOOL_SOURCE_WRITE, TOOL_STATUS,
    TOOL_WRITE_RECEIPT,
};
use crate::ops::{
    self, AutoPromoteContext, CaptureParams, FrameParams, RecallContextParams, RecallParams,
    SourceWriteParams, WriteReceiptParams,
};

const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_PROTOCOL_VERSION: &str = "2024-11-05";
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub admin_only: bool,
    pub input_schema: Value,
}

/// Owned tool descriptor for a composed application's advertised registry (built-in and custom).
#[derive(Clone, Debug)]
pub struct ToolDescriptor {
    pub name: String,
    pub description: String,
    pub admin_only: bool,
    pub input_schema: Value,
}

impl From<ToolSpec> for ToolDescriptor {
    fn from(spec: ToolSpec) -> Self {
        Self {
            name: spec.name.to_owned(),
            description: spec.description.to_owned(),
            admin_only: spec.admin_only,
            input_schema: spec.input_schema,
        }
    }
}

/// The regression guard registry: every built-in tool of the default provider-free binary.
///
/// Single source of truth for `tools/list`, dispatch, and drift tests. A composed binary adds
/// capability-gated tools through [`tool_registry_for`] plus consumer custom tools.
pub fn tool_registry() -> Vec<ToolSpec> {
    base_tool_registry()
}

/// Built-in tools plus the capability-gated ones installed by a composed binary.
pub(crate) fn tool_registry_for(absorb: bool, deliberate: bool) -> Vec<ToolSpec> {
    let mut specs = base_tool_registry();
    if absorb {
        specs.push(ToolSpec {
            name: TOOL_ABSORB,
            description: "Settle one capture through the injected Reasoner (advertised only when a Reasoner is installed).",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "subject": { "type": "string" },
                    "content": { "description": "JSON object (e.g. {\"text\":\"...\"}) or plain string." },
                    "context": { "type": "string" },
                    "kind_hint": { "type": "string" },
                    "occurred_at": { "type": "string" },
                    "idempotency_key": { "type": "string" },
                    "source_kind": {
                        "type": "string",
                        "enum": ["document_span", "conversation_ref", "manual_note"],
                        "default": "document_span"
                    },
                    "source_ref": {
                        "type": "string",
                        "description": "conversation_id:turn_id:message_id (or JSON object) for conversation_ref; author_id:note (or JSON object) for manual_note."
                    },
                    "extensions": {
                        "type": "object",
                        "description": "Extension bag; document_span requires mindcore.source_id and mindcore.quote_span, or a typed provenance declaration."
                    }
                },
                "required": ["subject", "content", "idempotency_key"]
            }),
        });
    }
    if deliberate {
        specs.push(ToolSpec {
            name: TOOL_DELIBERATE,
            description: "Deliberate one cognition target over explicit evidence (advertised only when a Reasoner and the deliberation feature are installed).",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "target": { "type": "object" },
                    "evidence": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "text": { "type": "string" }
                            },
                            "required": ["id", "text"]
                        }
                    },
                    "timeout_ms": { "type": "integer", "minimum": 1, "default": 30000 }
                },
                "required": ["target"]
            }),
        });
    }
    specs
}

fn base_tool_registry() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: TOOL_STATUS,
            description: "Check authority connectivity, effective access mode, Mind status, and carrier entry id.",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: TOOL_RECALL_CONTEXT,
            description: "Pack a budgeted context pack of memory records and knowledge entries for a subject.",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "subject": { "type": "string" },
                    "selection": { "type": "object", "default": { "mode": "subject_all" } },
                    "max_items": { "type": "integer", "minimum": 1, "default": 20 },
                    "max_bytes": { "type": "integer", "minimum": 1 },
                    "query": { "type": "string" },
                    "cursor": { "type": "string" },
                    "max_tokens": { "type": "integer", "minimum": 1, "default": 2048 },
                    "knowledge_reserve": { "type": "integer", "minimum": 0 }
                },
                "required": ["subject"]
            }),
        },
        ToolSpec {
            name: TOOL_RECALL,
            description: "Recall live memory records for a subject.",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "subject": { "type": "string" },
                    "selection": { "type": "object", "default": { "mode": "subject_all" } },
                    "max_items": { "type": "integer", "minimum": 1, "default": 20 },
                    "max_bytes": { "type": "integer", "minimum": 1 },
                    "query": { "type": "string" },
                    "cursor": { "type": "string" }
                },
                "required": ["subject"]
            }),
        },
        ToolSpec {
            name: TOOL_SEARCH,
            description: "Rank admitted document sections matching a query.",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "default": 10 }
                },
                "required": ["query"]
            }),
        },
        ToolSpec {
            name: TOOL_KNOWLEDGE_LIST,
            description: "List admitted knowledge entries (keyset-paginated when limit or cursor is provided).",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1 },
                    "cursor": { "type": "string" }
                }
            }),
        },
        ToolSpec {
            name: TOOL_KNOWLEDGE_GET,
            description: "Read a single knowledge entry by id (optionally at a pinned revision).",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "entry_id": { "type": "string" },
                    "revision": { "type": "integer", "minimum": 1 }
                },
                "required": ["entry_id"]
            }),
        },
        ToolSpec {
            name: TOOL_KNOWLEDGE_RETIRED,
            description: "List retired (superseded or revoked) knowledge entries.",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 512, "default": 50 },
                    "cursor": { "type": "string" }
                }
            }),
        },
        ToolSpec {
            name: TOOL_KNOWLEDGE_HISTORY,
            description: "Walk one knowledge entry's persisted supersession history chain.",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "entry_id": { "type": "string" }
                },
                "required": ["entry_id"]
            }),
        },
        ToolSpec {
            name: TOOL_COGNITION_READ,
            description: "Read the Mind's derived cognition records and MindState.",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: TOOL_FRAME,
            description: "Assemble a deterministic MindFrame via the authenticated frame composition (accepts either a complete `request` object or ergonomic fields starting with `subject`).",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "request": { "type": "object", "description": "Optional complete FrameArguments object passed directly to assemble_frame." },
                    "subject": { "type": "string" },
                    "counterparty_id": { "type": "string", "default": "" },
                    "scene_ctx": { "type": "string", "default": "" },
                    "query": { "type": "string", "default": "" },
                    "selection": { "type": "object", "default": { "mode": "subject_all" } },
                    "max_items": { "type": "integer", "minimum": 1, "default": 20 },
                    "k": { "type": "integer", "minimum": 0, "default": 10 },
                    "per_document_cap": { "type": "integer", "minimum": 0, "default": 5 },
                    "budget": { "type": "integer", "minimum": 0, "default": 2048 },
                    "min_reserve": { "type": "integer", "minimum": 0, "default": 0 },
                    "now": { "type": "string", "description": "Optional RFC 3339 assembly timestamp." },
                    "host_ext": { "type": "object" },
                    "watermark": { "type": "object" }
                }
            }),
        },
        ToolSpec {
            name: TOOL_READ_SOURCE,
            description: "Read a source document (current authorized head or pinned version).",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "entry_id": { "type": "string" },
                    "version": { "type": "integer", "minimum": 1 }
                },
                "required": ["entry_id"]
            }),
        },
        ToolSpec {
            name: TOOL_SOURCE_PASSAGE,
            description: "Cut a UTF-8 byte-range passage from a pinned source document version.",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "entry_id": { "type": "string" },
                    "version": { "type": "integer", "minimum": 1 },
                    "byte_start": { "type": "integer", "minimum": 0 },
                    "byte_end": { "type": "integer", "minimum": 1 }
                },
                "required": ["entry_id", "version", "byte_start", "byte_end"]
            }),
        },
        ToolSpec {
            name: TOOL_CAPTURE,
            description: "Capture one memory with mandatory idempotency_key and typed provenance (source_kind/source_ref or extensions.mindcore).",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "subject": { "type": "string" },
                    "content": { "description": "JSON object (e.g. {\"text\":\"...\"}) or plain string." },
                    "context": { "type": "string" },
                    "kind_hint": { "type": "string" },
                    "occurred_at": { "type": "string" },
                    "idempotency_key": { "type": "string" },
                    "source_kind": {
                        "type": "string",
                        "enum": ["document_span", "conversation_ref", "manual_note"],
                        "default": "document_span"
                    },
                    "source_ref": {
                        "type": "string",
                        "description": "conversation_id:turn_id:message_id (or JSON object) for conversation_ref; author_id:note (or JSON object) for manual_note."
                    },
                    "auto_promote": {
                        "type": "boolean",
                        "default": false,
                        "description": "Opt-in immediate promotion of captured candidate(s); requires --allow-admin-writes, live review + records_write grants, and no --journal-dir in shared_sqlite."
                    },
                    "extensions": {
                        "type": "object",
                        "description": "Extension bag; document_span requires mindcore.source_id and mindcore.quote_span, or a typed provenance declaration."
                    }
                },
                "required": ["subject", "content", "idempotency_key"]
            }),
        },
        ToolSpec {
            name: TOOL_CANDIDATES_LIST,
            description: "List memory candidates for a subject (requires live review grant).",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "subject": { "type": "string" },
                    "status": { "type": "string", "enum": ["pending", "consumed"] },
                    "limit": { "type": "integer", "minimum": 1 },
                    "cursor": { "type": "string" }
                },
                "required": ["subject"]
            }),
        },
        ToolSpec {
            name: TOOL_REVIEW,
            description: "Admin write: settle a pending memory candidate (requires --allow-admin-writes).",
            admin_only: true,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "candidate_id": { "type": "string" },
                    "decision": { "type": "object" },
                    "idempotency_key": { "type": "string" }
                },
                "required": ["candidate_id", "decision", "idempotency_key"]
            }),
        },
        ToolSpec {
            name: TOOL_KNOWLEDGE_PUT,
            description: "Admin write: write a knowledge entry (requires --allow-admin-writes).",
            admin_only: true,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "entry": { "type": "object" },
                    "expected_base_revision": { "type": "integer", "minimum": 1 },
                    "idempotency_key": { "type": "string" }
                },
                "required": ["entry", "idempotency_key"]
            }),
        },
        ToolSpec {
            name: TOOL_KNOWLEDGE_SUPERSEDE,
            description: "Admin write: supersede a live knowledge entry with another live entry (requires --allow-admin-writes).",
            admin_only: true,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "entry_id": { "type": "string" },
                    "expected_base_revision": { "type": "integer", "minimum": 1 },
                    "superseding_entry_id": { "type": "string" },
                    "idempotency_key": { "type": "string" }
                },
                "required": ["entry_id", "expected_base_revision", "superseding_entry_id", "idempotency_key"]
            }),
        },
        ToolSpec {
            name: TOOL_KNOWLEDGE_REVOKE,
            description: "Admin write: revoke a live knowledge entry without a successor (requires --allow-admin-writes).",
            admin_only: true,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "entry_id": { "type": "string" },
                    "expected_base_revision": { "type": "integer", "minimum": 1 },
                    "idempotency_key": { "type": "string" }
                },
                "required": ["entry_id", "idempotency_key"]
            }),
        },
        ToolSpec {
            name: TOOL_ADOPT,
            description: "Admin write: adopt a shared knowledge entry (requires --allow-admin-writes).",
            admin_only: true,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "request": { "type": "object" }
                },
                "required": ["request"]
            }),
        },
        ToolSpec {
            name: TOOL_WRITE_RECEIPT,
            description: "Admin write / receipt resolution: inspect a write receipt (requires --allow-admin-writes).",
            admin_only: true,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["memory", "document", "knowledge"] },
                    "operation": { "type": "string" },
                    "idempotency_key": { "type": "string" },
                    "request_id": { "type": "string" },
                    "digest": { "type": "string" }
                },
                "required": ["kind"]
            }),
        },
        ToolSpec {
            name: TOOL_SOURCE_WRITE,
            description: "Admin write: write one bare-Git source document (`spec.*`) (requires --allow-admin-writes).",
            admin_only: true,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "entry_id": { "type": "string" },
                    "content": { "type": "string", "description": "Exact UTF-8 source text." },
                    "expected_base_revision": { "type": "integer", "minimum": 1 },
                    "request_id": { "type": "string" }
                },
                "required": ["entry_id", "content", "request_id"]
            }),
        },
        ToolSpec {
            name: TOOL_MEMORY_UPDATE,
            description: "Admin write: update one live memory record's content (requires --allow-admin-writes).",
            admin_only: true,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "record_id": { "type": "string" },
                    "expected_revision": { "type": "integer", "minimum": 1 },
                    "idempotency_key": { "type": "string" },
                    "content": { "type": "object", "description": "Replacement content JSON object (e.g. {\"text\":\"...\"})." }
                },
                "required": ["record_id", "expected_revision", "idempotency_key", "content"]
            }),
        },
        ToolSpec {
            name: TOOL_MEMORY_DELETE,
            description: "Admin write: tombstone one live memory record (requires --allow-admin-writes).",
            admin_only: true,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "record_id": { "type": "string" },
                    "expected_revision": { "type": "integer", "minimum": 1 },
                    "idempotency_key": { "type": "string" },
                    "reason": { "type": "string" }
                },
                "required": ["record_id", "expected_revision", "idempotency_key"]
            }),
        },
    ]
}

/// Run the stdio JSON-RPC 2.0 MCP server until `reader` reaches EOF.
///
/// Framing is strictly line-delimited JSON with trailing `\r\n` / `\n` stripped (Windows CRLF safe).
/// Only JSON-RPC responses are written to `writer`; never emit logs there.
pub fn serve_stdio<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    conn: &ConnectionArgs,
) -> std::io::Result<()> {
    serve_app(reader, writer, conn, &MindcoreApp::default_app())
}

/// Run the stdio JSON-RPC 2.0 MCP server with an explicit maximum byte length per line.
pub fn serve_stdio_with_limit<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    conn: &ConnectionArgs,
    max_line_bytes: usize,
) -> std::io::Result<()> {
    serve_app_with_limit(
        reader,
        writer,
        conn,
        &MindcoreApp::default_app(),
        max_line_bytes,
    )
}

pub(crate) fn serve_app<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    conn: &ConnectionArgs,
    app: &MindcoreApp,
) -> std::io::Result<()> {
    serve_app_with_limit(reader, writer, conn, app, MAX_LINE_BYTES)
}

pub(crate) fn serve_app_with_limit<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    conn: &ConnectionArgs,
    app: &MindcoreApp,
    max_line_bytes: usize,
) -> std::io::Result<()> {
    let mut buf = Vec::new();
    let mut drain = Vec::new();
    // Allow up to two trailing terminator bytes (`\r\n`) beyond `max_line_bytes` so the limit
    // measures payload bytes independently of LF, CRLF, or EOF framing.
    let limit = max_line_bytes.saturating_add(2) as u64;
    let drain_chunk = max_line_bytes.max(1) as u64;
    loop {
        buf.clear();
        let read = reader.by_ref().take(limit).read_until(b'\n', &mut buf)?;
        if read == 0 {
            break;
        }
        let saw_newline = buf.last() == Some(&b'\n');
        let payload = buf
            .strip_suffix(b"\r\n")
            .or_else(|| buf.strip_suffix(b"\n"))
            .unwrap_or(&buf);
        if payload.len() > max_line_bytes {
            // Drain the remainder of the oversized line in bounded chunks before continuing.
            let mut finished = saw_newline;
            while !finished {
                drain.clear();
                let drained = reader
                    .by_ref()
                    .take(drain_chunk)
                    .read_until(b'\n', &mut drain)?;
                if drained == 0 {
                    break;
                }
                finished = drain.last() == Some(&b'\n');
            }
            let response = json_rpc_error(
                Value::Null,
                -32600,
                "Invalid Request: frame exceeds maximum line size",
            );
            write_response(writer, &response)?;
            continue;
        }
        let line = match std::str::from_utf8(payload) {
            Ok(s) => s,
            Err(err) => {
                let response = json_rpc_error(
                    Value::Null,
                    -32700,
                    format!("Parse error: invalid UTF-8: {err}"),
                );
                write_response(writer, &response)?;
                continue;
            }
        };
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.trim().is_empty() {
            continue;
        }
        if let Some(response) = handle_line(trimmed, conn, app) {
            write_response(writer, &response)?;
        }
    }
    Ok(())
}

fn write_response<W: Write>(writer: &mut W, response: &Value) -> std::io::Result<()> {
    let encoded = serde_json::to_string(response).unwrap_or_else(|_| {
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"Internal serialization error"}}"#
            .to_owned()
    });
    writer.write_all(encoded.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()
}

fn handle_line(raw: &str, conn: &ConnectionArgs, app: &MindcoreApp) -> Option<Value> {
    let parsed: Value = match serde_json::from_str(raw) {
        Ok(value) => value,
        Err(err) => {
            return Some(json_rpc_error(
                Value::Null,
                -32700,
                format!("Parse error: {err}"),
            ));
        }
    };

    let Some(obj) = parsed.as_object() else {
        return Some(json_rpc_error(
            Value::Null,
            -32600,
            "Invalid Request: expected JSON object",
        ));
    };

    let id = obj.get("id").cloned();
    let is_notification = id.is_none();

    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        if is_notification {
            return None;
        }
        return Some(json_rpc_error(
            id.unwrap_or(Value::Null),
            -32600,
            "Invalid Request: jsonrpc must be \"2.0\"",
        ));
    }

    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        if is_notification {
            return None;
        }
        return Some(json_rpc_error(
            id.unwrap_or(Value::Null),
            -32600,
            "Invalid Request: missing string method",
        ));
    };

    if is_notification {
        // Notifications (including `notifications/initialized`) receive no response.
        return None;
    }

    let req_id = id.expect("checked Some");
    let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

    let response = match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            let negotiated = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
                requested
            } else {
                DEFAULT_PROTOCOL_VERSION
            };
            json_rpc_ok(
                req_id,
                json!({
                    "protocolVersion": negotiated,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": app.server_name(),
                        "version": app.server_version()
                    }
                }),
            )
        }
        "ping" => json_rpc_ok(req_id, json!({})),
        "tools/list" => {
            let tools: Vec<Value> = app
                .tool_registry()
                .into_iter()
                .filter(|spec| !spec.admin_only || conn.allow_admin_writes)
                .map(|spec| {
                    json!({
                        "name": spec.name,
                        "description": spec.description,
                        "inputSchema": spec.input_schema,
                    })
                })
                .collect();
            json_rpc_ok(req_id, json!({ "tools": tools }))
        }
        "tools/call" => handle_tool_call(req_id, &params, conn, app),
        _ => json_rpc_error(req_id, -32601, format!("Method not found: {method}")),
    };

    Some(response)
}

fn handle_tool_call(
    req_id: Value,
    params: &Value,
    conn: &ConnectionArgs,
    app: &MindcoreApp,
) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return json_rpc_error(req_id, -32602, "Invalid params: missing tool name");
    };
    let args = match params.get("arguments") {
        None | Some(Value::Null) => json!({}),
        Some(val) if val.is_object() => val.clone(),
        Some(_) => {
            return json_rpc_error(
                req_id,
                -32602,
                "Invalid params: arguments must be a JSON object",
            );
        }
    };

    let Some(spec) = app.tool_registry().into_iter().find(|t| t.name == name) else {
        return json_rpc_error(req_id, -32602, format!("Unknown tool: {name}"));
    };

    if spec.admin_only && !conn.allow_admin_writes {
        return tool_error(req_id, &CliError::admin_writes_disabled(name));
    }

    if name == TOOL_CAPTURE
        && args
            .get("auto_promote")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        && !conn.allow_admin_writes
    {
        return tool_error(
            req_id,
            &CliError::admin_writes_disabled("mind_capture auto_promote"),
        );
    }

    if let Some(handler) = app.custom_tool_handler(name) {
        return match handler(&args) {
            Ok(value) => tool_ok(req_id, &value),
            Err(err) => tool_error(req_id, &err),
        };
    }

    match dispatch_tool(name, &args, conn, app) {
        Ok(value) => tool_ok(req_id, &value),
        Err(err) => tool_error(req_id, &err),
    }
}

const FRAME_ERGONOMIC_KEYS: &[&str] = &[
    "subject",
    "counterparty_id",
    "scene_ctx",
    "query",
    "selection",
    "max_items",
    "k",
    "per_document_cap",
    "budget",
    "min_reserve",
    "now",
    "host_ext",
    "watermark",
];

fn dispatch_tool(
    name: &str,
    args: &Value,
    conn: &ConnectionArgs,
    app: &MindcoreApp,
) -> Result<Value, CliError> {
    let config = MindConfig::from_args(conn)?;
    block_on(Box::pin(async {
        let opened = open_mind_with(&config, app.runtime()).await?;
        let mind = &opened.mind;
        let result = async {
            match name {
                TOOL_STATUS => Ok(ops::status(mind, &config)),
            TOOL_RECALL_CONTEXT => {
                let subject = req_str(args, "subject")?;
                let selection = args
                    .get("selection")
                    .cloned()
                    .unwrap_or_else(|| json!({ "mode": "subject_all" }));
                if !selection.is_object() {
                    return Err(CliError::invalid_input("selection must be a JSON object"));
                }
                let max_items = opt_u64(args, "max_items")?.unwrap_or(20);
                let max_bytes = opt_u64(args, "max_bytes")?;
                let query = opt_str(args, "query")?;
                let cursor = opt_str(args, "cursor")?;
                let max_tokens_raw = opt_u64(args, "max_tokens")?.unwrap_or(2048);
                let max_tokens_usize = usize::try_from(max_tokens_raw)
                    .map_err(|_| CliError::invalid_input("max_tokens out of range"))?;
                let max_tokens = NonZeroUsize::new(max_tokens_usize)
                    .ok_or_else(|| CliError::invalid_input("max_tokens must be greater than 0"))?;
                let knowledge_reserve =
                    match opt_u64(args, "knowledge_reserve")? {
                        Some(v) => Some(usize::try_from(v).map_err(|_| {
                            CliError::invalid_input("knowledge_reserve out of range")
                        })?),
                        None => None,
                    };
                ops::recall_context(
                    mind,
                    RecallContextParams {
                        recall: RecallParams {
                            subject,
                            selection,
                            max_items,
                            max_bytes,
                            query,
                            cursor,
                        },
                        max_tokens,
                        knowledge_reserve,
                    },
                )
                .await
            }
            TOOL_RECALL => {
                let subject = req_str(args, "subject")?;
                let selection = args
                    .get("selection")
                    .cloned()
                    .unwrap_or_else(|| json!({ "mode": "subject_all" }));
                if !selection.is_object() {
                    return Err(CliError::invalid_input("selection must be a JSON object"));
                }
                let max_items = opt_u64(args, "max_items")?.unwrap_or(20);
                let max_bytes = opt_u64(args, "max_bytes")?;
                let query = opt_str(args, "query")?;
                let cursor = opt_str(args, "cursor")?;
                ops::recall(
                    mind,
                    RecallParams {
                        subject,
                        selection,
                        max_items,
                        max_bytes,
                        query,
                        cursor,
                    },
                )
                .await
            }
            TOOL_SEARCH => {
                let query = req_str(args, "query")?;
                let limit_raw = opt_u64(args, "limit")?.unwrap_or(10);
                let limit = usize::try_from(limit_raw)
                    .map_err(|_| CliError::invalid_input("limit out of range"))?;
                ops::search(mind, query, limit).await
            }
            TOOL_KNOWLEDGE_LIST => {
                let limit = match opt_u64(args, "limit")? {
                    Some(v) => Some(
                        u32::try_from(v)
                            .map_err(|_| CliError::invalid_input("limit out of range"))?,
                    ),
                    None => None,
                };
                let cursor = opt_str(args, "cursor")?;
                ops::knowledge_list(mind, limit, cursor).await
            }
            TOOL_KNOWLEDGE_GET => {
                let entry_id = req_str(args, "entry_id")?;
                let revision = opt_u64(args, "revision")?;
                ops::knowledge_get(mind, entry_id, revision).await
            }
            TOOL_KNOWLEDGE_RETIRED => {
                let limit_raw = opt_u64(args, "limit")?.unwrap_or(50);
                let limit = u32::try_from(limit_raw)
                    .map_err(|_| CliError::invalid_input("limit out of range"))?;
                let cursor = opt_str(args, "cursor")?;
                ops::knowledge_list_retired(mind, limit, cursor).await
            }
            TOOL_KNOWLEDGE_HISTORY => {
                let entry_id = req_str(args, "entry_id")?;
                ops::knowledge_history(mind, entry_id).await
            }
            TOOL_COGNITION_READ => ops::cognition_read(mind).await,
            TOOL_FRAME => {
                let request_arg = match args.get("request") {
                    None | Some(Value::Null) => None,
                    Some(val) if val.is_object() => Some(val),
                    Some(_) => {
                        return Err(CliError::invalid_input("request must be a JSON object"));
                    }
                };
                let arguments = if let Some(req_val) = request_arg {
                    if let Some(conflict) = FRAME_ERGONOMIC_KEYS
                        .iter()
                        .find(|key| args.get(**key).is_some_and(|v| !v.is_null()))
                    {
                        return Err(CliError::invalid_input(format!(
                            "request cannot be combined with ergonomic parameter '{conflict}'"
                        )));
                    }
                    req_val.clone()
                } else {
                    let subject = req_str(args, "subject")?;
                    let counterparty_id = opt_str(args, "counterparty_id")?.unwrap_or("");
                    let scene_ctx = opt_str(args, "scene_ctx")?.unwrap_or("");
                    let query = opt_str(args, "query")?.unwrap_or("");
                    let selection = match args.get("selection") {
                        None | Some(Value::Null) => json!({ "mode": "subject_all" }),
                        Some(val) if val.is_object() => val.clone(),
                        Some(_) => {
                            return Err(CliError::invalid_input("selection must be a JSON object"));
                        }
                    };
                    let max_items = opt_u64(args, "max_items")?.unwrap_or(20);
                    let k = usize::try_from(opt_u64(args, "k")?.unwrap_or(10))
                        .map_err(|_| CliError::invalid_input("k out of range"))?;
                    let per_document_cap = usize::try_from(
                        opt_u64(args, "per_document_cap")?.unwrap_or(5),
                    )
                    .map_err(|_| CliError::invalid_input("per_document_cap out of range"))?;
                    let budget = usize::try_from(opt_u64(args, "budget")?.unwrap_or(2048))
                        .map_err(|_| CliError::invalid_input("budget out of range"))?;
                    let min_reserve =
                        usize::try_from(opt_u64(args, "min_reserve")?.unwrap_or(0))
                            .map_err(|_| CliError::invalid_input("min_reserve out of range"))?;
                    let now = match opt_str(args, "now")? {
                        Some(raw) => Some(ops::parse_rfc3339(raw, "now")?),
                        None => None,
                    };
                    let host_ext = match args.get("host_ext") {
                        None | Some(Value::Null) => None,
                        Some(val) if val.is_object() => Some(val.clone()),
                        Some(_) => {
                            return Err(CliError::invalid_input("host_ext must be a JSON object"));
                        }
                    };
                    let watermark = match args.get("watermark") {
                        None | Some(Value::Null) => None,
                        Some(val) if val.is_object() => Some(val.clone()),
                        Some(_) => {
                            return Err(CliError::invalid_input("watermark must be a JSON object"));
                        }
                    };
                    ops::build_frame_arguments(
                        mind,
                        FrameParams {
                            subject,
                            counterparty_id,
                            scene_ctx,
                            query,
                            selection,
                            max_items,
                            k,
                            per_document_cap,
                            budget,
                            min_reserve,
                            now,
                            host_ext,
                            watermark,
                        },
                    )?
                };
                ops::frame(mind, arguments, app.providers()).await
            }
            TOOL_READ_SOURCE => {
                let entry_id = req_str(args, "entry_id")?;
                let version = opt_u64(args, "version")?;
                ops::read_source(mind, entry_id, version).await
            }
            TOOL_SOURCE_PASSAGE => {
                let entry_id = req_str(args, "entry_id")?;
                let version = req_u64(args, "version")?;
                let byte_start = req_u64(args, "byte_start")?;
                let byte_end = req_u64(args, "byte_end")?;
                ops::source_passage(mind, entry_id, version, byte_start, byte_end).await
            }
            TOOL_CAPTURE => {
                let subject = req_str(args, "subject")?;
                let idempotency_key = req_str(args, "idempotency_key")?;
                let content = match args.get("content") {
                    Some(Value::String(s)) => json!({ "text": s }),
                    Some(obj) if obj.is_object() => obj.clone(),
                    _ => {
                        return Err(CliError::invalid_input(
                            "content must be a string or JSON object",
                        ));
                    }
                };
                let source_kind = opt_source_kind(args)?;
                let source_ref = opt_str(args, "source_ref")?;
                let extensions_arg = match args.get("extensions") {
                    None | Some(Value::Null) => None,
                    Some(value) if value.is_object() => Some(value.clone()),
                    Some(_) => {
                        return Err(CliError::invalid_input("extensions must be a JSON object"));
                    }
                };
                let extensions = match extensions_arg {
                    None if source_kind == SourceKindArg::DocumentSpan => {
                        return Err(CliError::invalid_input(
                            "capture requires extensions.mindcore.source_id and extensions.mindcore.quote_span",
                        ));
                    }
                    other => ops::build_capture_extensions(
                        other,
                        source_kind,
                        source_ref,
                        None,
                        None,
                    )?,
                };
                let context = opt_str(args, "context")?;
                let kind_hint = opt_str(args, "kind_hint")?;
                let occurred_at = match opt_str(args, "occurred_at")? {
                    Some(s) => Some(ops::parse_rfc3339(s, "occurred_at")?),
                    None => None,
                };
                let auto_promote = match args.get("auto_promote") {
                    None | Some(Value::Null) => false,
                    Some(Value::Bool(flag)) => *flag,
                    Some(_) => {
                        return Err(CliError::invalid_input(
                            "field 'auto_promote' must be a boolean",
                        ));
                    }
                };
                let params = CaptureParams {
                    subject,
                    content,
                    context,
                    kind_hint,
                    occurred_at,
                    idempotency_key,
                    extensions,
                };
                if auto_promote {
                    ops::capture_auto_promote(
                        mind,
                        params,
                        AutoPromoteContext {
                            allow_admin_writes: config.allow_admin_writes,
                            principal_id: &config.principal_id,
                            has_journal_dir: config.journal_dir.is_some(),
                        },
                    )
                    .await
                } else {
                    ops::capture(mind, params).await
                }
            }
            TOOL_CANDIDATES_LIST => {
                let subject = req_str(args, "subject")?;
                let status = match opt_str(args, "status")? {
                    None => None,
                    Some("pending") => Some(CandidateStatusArg::Pending),
                    Some("consumed") => Some(CandidateStatusArg::Consumed),
                    Some(other) => {
                        return Err(CliError::invalid_input(format!(
                            "invalid status '{other}': expected pending or consumed"
                        )));
                    }
                };
                let limit = match opt_u64(args, "limit")? {
                    Some(0) => {
                        return Err(CliError::invalid_input("limit must be greater than 0"));
                    }
                    Some(value) => Some(NonZeroU64::new(value).expect("checked nonzero")),
                    None => None,
                };
                let cursor = opt_str(args, "cursor")?;
                ops::candidates_list(
                    mind,
                    ops::CandidatesListParams {
                        subject,
                        status,
                        limit,
                        cursor,
                    },
                )
                .await
            }
            TOOL_SOURCE_WRITE => {
                let entry_id = req_str(args, "entry_id")?;
                let content = req_str(args, "content")?;
                let request_id = req_str(args, "request_id")?;
                let expected_base_revision = opt_u64(args, "expected_base_revision")?;
                ops::source_write(
                    mind,
                    config.allow_admin_writes,
                    SourceWriteParams {
                        entry_id,
                        content,
                        expected_base_revision,
                        request_id,
                    },
                )
                .await
            }
            TOOL_MEMORY_UPDATE => {
                let record_id = req_str(args, "record_id")?;
                let expected_revision = req_nonzero_u64(args, "expected_revision")?;
                let idempotency_key = req_str(args, "idempotency_key")?;
                let content = args
                    .get("content")
                    .cloned()
                    .ok_or_else(|| CliError::invalid_input("missing required field 'content'"))?;
                if !content.is_object() {
                    return Err(CliError::invalid_input(
                        "field 'content' must be a JSON object",
                    ));
                }
                ops::memory_update(
                    mind,
                    config.allow_admin_writes,
                    record_id,
                    expected_revision,
                    idempotency_key,
                    content,
                )
                .await
            }
            TOOL_MEMORY_DELETE => {
                let record_id = req_str(args, "record_id")?;
                let expected_revision = req_nonzero_u64(args, "expected_revision")?;
                let idempotency_key = req_str(args, "idempotency_key")?;
                let reason = opt_str(args, "reason")?;
                ops::memory_delete(
                    mind,
                    config.allow_admin_writes,
                    record_id,
                    expected_revision,
                    idempotency_key,
                    reason,
                )
                .await
            }
            TOOL_ABSORB => {
                let subject = req_str(args, "subject")?;
                let idempotency_key = req_str(args, "idempotency_key")?;
                let content = match args.get("content") {
                    Some(Value::String(s)) => json!({ "text": s }),
                    Some(obj) if obj.is_object() => obj.clone(),
                    _ => {
                        return Err(CliError::invalid_input(
                            "content must be a string or JSON object",
                        ));
                    }
                };
                let source_kind = opt_source_kind(args)?;
                let source_ref = opt_str(args, "source_ref")?;
                let extensions_arg = match args.get("extensions") {
                    None | Some(Value::Null) => None,
                    Some(value) if value.is_object() => Some(value.clone()),
                    Some(_) => {
                        return Err(CliError::invalid_input("extensions must be a JSON object"));
                    }
                };
                let extensions = match extensions_arg {
                    None if source_kind == SourceKindArg::DocumentSpan => {
                        return Err(CliError::invalid_input(
                            "absorb requires extensions.mindcore.source_id and extensions.mindcore.quote_span",
                        ));
                    }
                    other => ops::build_capture_extensions(
                        other,
                        source_kind,
                        source_ref,
                        None,
                        None,
                    )?,
                };
                let context = opt_str(args, "context")?;
                let kind_hint = opt_str(args, "kind_hint")?;
                let occurred_at = match opt_str(args, "occurred_at")? {
                    Some(s) => Some(ops::parse_rfc3339(s, "occurred_at")?),
                    None => None,
                };
                ops::absorb(
                    mind,
                    CaptureParams {
                        subject,
                        content,
                        context,
                        kind_hint,
                        occurred_at,
                        idempotency_key,
                        extensions,
                    },
                )
                .await
            }
            #[cfg(feature = "deliberation")]
            TOOL_DELIBERATE => {
                let target = args
                    .get("target")
                    .cloned()
                    .ok_or_else(|| CliError::invalid_input("missing required field 'target'"))?;
                if !target.is_object() {
                    return Err(CliError::invalid_input("target must be a JSON object"));
                }
                let evidence = match args.get("evidence") {
                    None | Some(Value::Null) => json!([]),
                    Some(value) if value.is_array() => value.clone(),
                    Some(_) => {
                        return Err(CliError::invalid_input(
                            "evidence must be an array of {\"id\", \"text\"} objects",
                        ));
                    }
                };
                let timeout_ms = opt_u64(args, "timeout_ms")?.unwrap_or(30_000);
                ops::deliberate(mind, &target.to_string(), &evidence.to_string(), timeout_ms).await
            }
            TOOL_REVIEW => {
                let candidate_id = req_str(args, "candidate_id")?;
                let idempotency_key = req_str(args, "idempotency_key")?;
                let decision_val = args
                    .get("decision")
                    .cloned()
                    .ok_or_else(|| CliError::invalid_input("missing required field 'decision'"))?;
                let decision: MemoryCandidatesReviewDecision = serde_json::from_value(decision_val)
                    .map_err(|err| {
                        CliError::invalid_input(format!("invalid review decision: {err}"))
                    })?;
                ops::review(
                    mind,
                    config.allow_admin_writes,
                    candidate_id,
                    &decision,
                    idempotency_key,
                )
                .await
            }
            TOOL_KNOWLEDGE_PUT => {
                let idempotency_key = req_str(args, "idempotency_key")?;
                let expected_base_revision = opt_u64(args, "expected_base_revision")?;
                let entry_val = args
                    .get("entry")
                    .cloned()
                    .ok_or_else(|| CliError::invalid_input("missing required field 'entry'"))?;
                let entry: KnowledgeEntry = serde_json::from_value(entry_val).map_err(|err| {
                    CliError::invalid_input(format!("invalid KnowledgeEntry: {err}"))
                })?;
                ops::knowledge_put(
                    mind,
                    config.allow_admin_writes,
                    entry,
                    expected_base_revision,
                    idempotency_key,
                )
                .await
            }
            TOOL_KNOWLEDGE_SUPERSEDE => {
                let entry_id = req_str(args, "entry_id")?;
                let expected_base_revision = req_u64(args, "expected_base_revision")?;
                let superseding_entry_id = req_str(args, "superseding_entry_id")?;
                let idempotency_key = req_str(args, "idempotency_key")?;
                ops::knowledge_supersede(
                    mind,
                    config.allow_admin_writes,
                    entry_id,
                    expected_base_revision,
                    superseding_entry_id,
                    idempotency_key,
                )
                .await
            }
            TOOL_KNOWLEDGE_REVOKE => {
                let entry_id = req_str(args, "entry_id")?;
                let expected_base_revision = opt_u64(args, "expected_base_revision")?;
                let idempotency_key = req_str(args, "idempotency_key")?;
                ops::knowledge_revoke(
                    mind,
                    config.allow_admin_writes,
                    entry_id,
                    expected_base_revision,
                    idempotency_key,
                )
                .await
            }
            TOOL_ADOPT => {
                let req_val = args
                    .get("request")
                    .cloned()
                    .ok_or_else(|| CliError::invalid_input("missing required field 'request'"))?;
                let request: KnowledgeAdoptRequest =
                    serde_json::from_value(req_val).map_err(|err| {
                        CliError::invalid_input(format!("invalid KnowledgeAdoptRequest: {err}"))
                    })?;
                ops::adopt(mind, config.allow_admin_writes, &request).await
            }
            TOOL_WRITE_RECEIPT => {
                let kind = match req_str(args, "kind")? {
                    "memory" => ReceiptKind::Memory,
                    "document" => ReceiptKind::Document,
                    "knowledge" => ReceiptKind::Knowledge,
                    other => {
                        return Err(CliError::invalid_input(format!(
                            "invalid receipt kind '{other}': expected memory, document, or knowledge"
                        )));
                    }
                };
                let operation = opt_str(args, "operation")?;
                let idempotency_key = opt_str(args, "idempotency_key")?;
                let request_id = opt_str(args, "request_id")?;
                let digest = opt_str(args, "digest")?;
                ops::write_receipt(
                    mind,
                    config.allow_admin_writes,
                    WriteReceiptParams {
                        kind,
                        operation,
                        idempotency_key,
                        request_id,
                        digest,
                    },
                )
                .await
            }
            other => Err(CliError::invalid_input(format!("unknown tool: {other}"))),
            }
        }
        .await;
        opened.close().await;
        result
    }))
}

fn req_str<'a>(args: &'a Value, field: &str) -> Result<&'a str, CliError> {
    args.get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| CliError::invalid_input(format!("missing required string field '{field}'")))
}

fn opt_str<'a>(args: &'a Value, field: &str) -> Result<Option<&'a str>, CliError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(CliError::invalid_input(format!(
            "field '{field}' must be a string"
        ))),
    }
}

fn req_u64(args: &Value, field: &str) -> Result<u64, CliError> {
    args.get(field)
        .and_then(Value::as_u64)
        .ok_or_else(|| CliError::invalid_input(format!("missing required integer field '{field}'")))
}

fn req_nonzero_u64(args: &Value, field: &str) -> Result<NonZeroU64, CliError> {
    let value = req_u64(args, field)?;
    NonZeroU64::new(value)
        .ok_or_else(|| CliError::invalid_input(format!("field '{field}' must be greater than 0")))
}

fn opt_source_kind(args: &Value) -> Result<SourceKindArg, CliError> {
    match opt_str(args, "source_kind")? {
        None => Ok(SourceKindArg::DocumentSpan),
        Some(raw) => SourceKindArg::parse(raw).ok_or_else(|| {
            CliError::invalid_input(format!(
                "invalid source_kind '{raw}': expected document_span, conversation_ref, or manual_note"
            ))
        }),
    }
}

fn opt_u64(args: &Value, field: &str) -> Result<Option<u64>, CliError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_u64().map(Some).ok_or_else(|| {
            CliError::invalid_input(format!("field '{field}' must be an unsigned integer"))
        }),
        Some(_) => Err(CliError::invalid_input(format!(
            "field '{field}' must be an unsigned integer"
        ))),
    }
}

fn json_rpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn json_rpc_error(id: Value, code: i32, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        }
    })
}

fn tool_ok(id: Value, payload: &Value) -> Value {
    let text = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_owned());
    json_rpc_ok(
        id,
        json!({
            "content": [{
                "type": "text",
                "text": text
            }],
            "isError": false
        }),
    )
}

fn tool_error(id: Value, error: &CliError) -> Value {
    json_rpc_ok(
        id,
        json!({
            "content": [{
                "type": "text",
                "text": error.render_json()
            }],
            "isError": true
        }),
    )
}
