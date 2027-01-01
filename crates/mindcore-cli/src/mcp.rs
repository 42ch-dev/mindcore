use std::io::{BufRead, Read, Write};
use std::num::{NonZeroU64, NonZeroUsize};

use mindcore_runtime::{ConsolidateTarget, KnowledgeAdoptRequest, WriteLintRequest};
use serde_json::{json, Value};

use crate::app::MindcoreApp;
use crate::cli::{CandidateStatusArg, ConnectionArgs, ReceiptKind, SourceKindArg};
use crate::context::{block_on, open_mind_with, MindConfig};
use crate::error::CliError;
use crate::meta::{
    TOOL_ABSORB, TOOL_ABSORB_PENDING, TOOL_ADOPT, TOOL_CANDIDATES_LIST, TOOL_CAPTURE,
    TOOL_COGNITION_APPEND, TOOL_COGNITION_READ, TOOL_CONSOLIDATE, TOOL_DELIBERATE,
    TOOL_ESCALATIONS_LIST, TOOL_ESCALATION_DISMISS, TOOL_FRAME, TOOL_KNOWLEDGE_GET,
    TOOL_KNOWLEDGE_HISTORY, TOOL_KNOWLEDGE_LIST, TOOL_KNOWLEDGE_PUT, TOOL_KNOWLEDGE_RETIRED,
    TOOL_KNOWLEDGE_REVOKE, TOOL_KNOWLEDGE_SUPERSEDE, TOOL_LINT_WRITE, TOOL_MEMORY_DELETE,
    TOOL_MEMORY_UPDATE, TOOL_READ_SOURCE, TOOL_RECALL, TOOL_RECALL_CONTEXT, TOOL_REINDEX_VECTORS,
    TOOL_RETENTION_COMPACT, TOOL_RETENTION_STATS, TOOL_REVIEW, TOOL_SEARCH, TOOL_SOURCE_PASSAGE,
    TOOL_SOURCE_WRITE, TOOL_STATUS, TOOL_WRITE_RECEIPT,
};
use crate::ops::{
    self, AbsorbPendingParams, AutoPromoteContext, CaptureParams, ConsolidateParams, FrameParams,
    RecallContextParams, RecallParams, SourceWriteParams, WriteReceiptParams,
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
pub(crate) fn tool_registry_for(absorb: bool, deliberate: bool, reindex: bool) -> Vec<ToolSpec> {
    let mut specs = base_tool_registry();
    if reindex {
        specs.push(ToolSpec {
            name: TOOL_REINDEX_VECTORS,
            description: "Embed and store vectors for document sections, live knowledge entries, and live memory records under the configured embedding identity (advertised only when the embed feature is compiled and an embedder is configured).",
            admin_only: true,
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        });
    }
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
        specs.push(ToolSpec {
            name: TOOL_ABSORB_PENDING,
            description: "Sweep and settle already-pending candidates for one subject through the injected Reasoner (advertised only when a Reasoner is installed).",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "subject": { "type": "string" },
                    "context": { "type": "string" },
                    "max_candidates": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 256,
                        "default": 32
                    },
                    "idempotency_key": { "type": "string" },
                    "cursor": { "type": "string" },
                    "skip_escalated": { "type": "boolean", "default": false }
                },
                "required": ["subject", "idempotency_key"]
            }),
        });
        specs.push(ToolSpec {
            name: TOOL_CONSOLIDATE,
            description: "Consolidate stable memory records into knowledge and cognition through the injected Reasoner (advertised only when a Reasoner is installed).",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "subject": { "type": "string" },
                    "context": { "type": "string" },
                    "max_records": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 256,
                        "default": 32
                    },
                    "target": {
                        "type": "string",
                        "enum": ["knowledge", "cognition", "both"],
                        "default": "both"
                    },
                    "idempotency_key": { "type": "string" },
                    "cursor": { "type": "string" }
                },
                "required": ["subject", "idempotency_key"]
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
                    "timeout_ms": { "type": "integer", "minimum": 1, "default": 30000 },
                    "idempotency_key": { "type": "string" }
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
            name: TOOL_LINT_WRITE,
            description: "Read-only Write Lint precheck for one external write. Writes nothing. Returns {ok, violations}; non-empty violations return WRITE_LINT_FAILED with per-violation hint.",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "description": "Judge a would-be external write without writing.",
                "properties": {
                    "kind": {
                        "type": "string",
                        "enum": ["memory", "knowledge", "cognition", "document"],
                        "description": "Write target kind to lint."
                    },
                    "subject": {
                        "type": "string",
                        "description": "Subject identifier (memory kind)."
                    },
                    "context": {
                        "type": "string",
                        "description": "Context placement identifier (memory kind)."
                    },
                    "content": {
                        "description": "Memory capture content: JSON object (e.g. {\"text\":\"...\"}) or plain string."
                    },
                    "extensions": {
                        "type": "object",
                        "description": "Extension bag for memory kind; provenance lives at extensions.mindcore."
                    },
                    "entry": {
                        "type": "object",
                        "description": "Complete KnowledgeEntry object (knowledge kind). Shorthand knowledge fields are also accepted."
                    },
                    "canonical_name": {
                        "type": "string",
                        "description": "Shorthand knowledge entry name (alternative to entry)."
                    },
                    "title": {
                        "type": "string",
                        "description": "Alias for canonical_name in shorthand knowledge input."
                    },
                    "summary": {
                        "type": "string",
                        "description": "Shorthand knowledge entry body summary."
                    },
                    "text": {
                        "type": "string",
                        "description": "Source document text (document kind)."
                    },
                    "record": {
                        "type": "object",
                        "description": "Complete cognition record object (cognition kind). Shorthand cognition fields are also accepted."
                    },
                    "statement": {
                        "type": "string",
                        "description": "Shorthand belief statement (cognition kind)."
                    },
                    "evidence": {
                        "type": "array",
                        "description": "Shorthand evidence array of id strings or {kind,id} objects (cognition kind).",
                        "items": {
                            "oneOf": [
                                { "type": "string" },
                                {
                                    "type": "object",
                                    "properties": {
                                        "kind": { "type": "string", "enum": ["knowledge_entry", "memory_record", "document", "timeline_event", "memory_subject", "principal", "world", "external"] },
                                        "id": { "type": "string" }
                                    },
                                    "required": ["id"]
                                }
                            ]
                        }
                    }
                },
                "required": ["kind"]
            }),
        },
        ToolSpec {
            name: TOOL_REVIEW,
            description: "Admin write: settle a pending memory candidate (requires --allow-admin-writes). Provide either a complete `decision` object or shorthand `action` (+ optional rationale/content_override/kind/fragments).",
            admin_only: true,
            input_schema: json!({
                "type": "object",
                "description": "Settle one pending candidate with a raw decision object or shorthand action fields (never both).",
                "properties": {
                    "candidate_id": { "type": "string", "description": "Pending candidate identifier." },
                    "idempotency_key": { "type": "string", "description": "Mandatory idempotency key (1..=128 bytes, no control characters)." },
                    "decision": {
                        "type": "object",
                        "description": "Complete MemoryCandidatesReviewDecision object (raw form). Mutually exclusive with shorthand fields.",
                        "properties": {
                            "action": { "type": "string", "enum": ["promote", "fragment", "drop"] },
                            "content_override": { "type": "object", "description": "Replacement content for promote (e.g. {\"text\":\"...\"})." },
                            "kind": { "type": "string", "description": "Optional kind override for promote." },
                            "fragments": {
                                "type": "array",
                                "description": "Fragments for action=fragment.",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "kind": { "type": "string" },
                                        "content": { "type": "object" }
                                    },
                                    "required": ["kind", "content"]
                                }
                            },
                            "rationale": { "type": "string", "description": "Optional rationale for action=drop." }
                        },
                        "required": ["action"]
                    },
                    "action": {
                        "type": "string",
                        "enum": ["promote", "fragment", "drop"],
                        "description": "Shorthand decision action (mutually exclusive with raw `decision`)."
                    },
                    "rationale": {
                        "type": "string",
                        "description": "Shorthand drop rationale (alias: reason; must match reason when both are provided)."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Alias for rationale in shorthand drop decision (must match rationale when both are provided)."
                    },
                    "content_override": {
                        "type": "object",
                        "description": "Shorthand promote content override, e.g. {\"text\":\"...\"}."
                    },
                    "kind": {
                        "type": "string",
                        "description": "Shorthand promote kind override."
                    },
                    "fragments": {
                        "type": "array",
                        "description": "Shorthand fragment items for action=fragment.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "kind": { "type": "string" },
                                "content": { "type": "object" }
                            },
                            "required": ["kind", "content"]
                        }
                    }
                },
                "required": ["candidate_id", "idempotency_key"]
            }),
        },
        ToolSpec {
            name: TOOL_KNOWLEDGE_PUT,
            description: "Admin write: write a knowledge entry (requires --allow-admin-writes). Provide either a complete `entry` object or shorthand fields (canonical_name/title, summary, content/text, entry_id, entry_type, status, schema_version, revision, tags, source_id, source_anchor).",
            admin_only: true,
            input_schema: json!({
                "type": "object",
                "description": "Write one knowledge entry from a raw KnowledgeEntry or ergonomic shorthand fields (never both).",
                "properties": {
                    "idempotency_key": { "type": "string", "description": "Mandatory idempotency key (1..=128 bytes, no control characters)." },
                    "expected_base_revision": { "type": "integer", "minimum": 1, "description": "Optional optimistic concurrency base revision." },
                    "entry": {
                        "type": "object",
                        "description": "Complete KnowledgeEntry object (raw form). Mutually exclusive with shorthand fields.",
                        "properties": {
                            "entry_id": { "type": "string", "description": "Knowledge entry identifier (e.g. ke.example)." },
                            "entry_type": { "type": "string", "description": "Ontology entry type (e.g. fact, character, location)." },
                            "canonical_name": { "type": "string", "description": "Human-stable name." },
                            "status": { "type": "string", "description": "Lifecycle status (e.g. confirmed, provisional)." },
                            "schema_version": { "type": "integer", "minimum": 1, "description": "Wire schema baseline (1)." },
                            "revision": { "type": "integer", "minimum": 0, "description": "Entry revision number." },
                            "body": {
                                "type": "object",
                                "description": "Content body: summary, tags, attributes, state, computable.",
                                "properties": {
                                    "summary": { "type": "string" },
                                    "tags": { "type": "array", "items": { "type": "string" } },
                                    "attributes": { "type": "array", "items": { "type": "object" } },
                                    "state": { "type": "object" },
                                    "computable": { "type": "object" }
                                }
                            },
                            "extensions": { "type": "object", "description": "Product namespace bag." },
                            "modules": { "type": "object", "description": "Product module payloads." },
                            "source_anchor": {
                                "type": "object",
                                "description": "Typed source anchor.",
                                "properties": {
                                    "schema_version": { "type": "integer", "minimum": 1, "default": 1 },
                                    "source_id": { "type": "string" },
                                    "label": { "type": "string" },
                                    "mime_type": { "type": "string" },
                                    "extensions": { "type": "object", "default": { "mindcore": {} } }
                                },
                                "required": ["source_id"]
                            }
                        },
                        "required": ["entry_id", "entry_type", "canonical_name", "status", "schema_version", "body"]
                    },
                    "canonical_name": {
                        "type": "string",
                        "description": "Shorthand entry name (mutually exclusive with raw `entry`)."
                    },
                    "title": {
                        "type": "string",
                        "description": "Alias for canonical_name in shorthand input."
                    },
                    "summary": {
                        "type": "string",
                        "description": "Shorthand body summary."
                    },
                    "content": {
                        "type": "string",
                        "description": "Shorthand body content stored under body.state.content."
                    },
                    "text": {
                        "type": "string",
                        "description": "Alias for content in shorthand input."
                    },
                    "entry_type": {
                        "type": "string",
                        "default": "fact",
                        "description": "Shorthand entry type (default: fact)."
                    },
                    "entry_id": {
                        "type": "string",
                        "description": "Shorthand entry id; deterministic ke.<slug>-<hash> from canonical_name + idempotency_key when omitted."
                    },
                    "status": {
                        "type": "string",
                        "default": "confirmed",
                        "description": "Shorthand lifecycle status (default: confirmed)."
                    },
                    "schema_version": {
                        "type": "integer",
                        "minimum": 1,
                        "default": 1,
                        "description": "Shorthand schema version (default: 1)."
                    },
                    "revision": {
                        "type": "integer",
                        "minimum": 0,
                        "default": 1,
                        "description": "Shorthand revision (default: 1)."
                    },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Shorthand body tags."
                    },
                    "source_id": {
                        "type": "string",
                        "description": "Shorthand source anchor source_id (default: manual:<entry_id>)."
                    },
                    "source_anchor": {
                        "type": "object",
                        "description": "Shorthand source anchor object; schema_version and extensions.mindcore are filled by default."
                    }
                },
                "required": ["idempotency_key"]
            }),
        },
        ToolSpec {
            name: TOOL_COGNITION_APPEND,
            description: "Admin write: append one validated cognition record (requires --allow-admin-writes). Provide either a complete `record` object or shorthand fields (statement, evidence, record_id, kind, holder_id, target_id, q_value, assessor_id, assessed_at, effective_at).",
            admin_only: true,
            input_schema: json!({
                "type": "object",
                "description": "Append one cognition belief record from a raw record or ergonomic shorthand fields (never both).",
                "properties": {
                    "expected_carrier_revision": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Carrier revision the caller observed before this append (required)."
                    },
                    "idempotency_key": {
                        "type": "string",
                        "description": "Mandatory idempotency key (1..=128 bytes, no control characters)."
                    },
                    "record": {
                        "type": "object",
                        "description": "Complete cognition record object (raw form). Mutually exclusive with shorthand fields.",
                        "properties": {
                            "kind": { "type": "string", "enum": ["belief", "epistemic", "perception"] },
                            "order": { "type": "integer", "minimum": 0, "maximum": 3, "default": 1 },
                            "record_id": { "type": "string" },
                            "holder": {
                                "type": "object",
                                "properties": {
                                    "kind": { "type": "string" },
                                    "namespace": { "type": "string" },
                                    "id": { "type": "string" }
                                },
                                "required": ["kind", "namespace", "id"]
                            },
                            "target": {
                                "type": "object",
                                "properties": {
                                    "carrier": {
                                        "type": "object",
                                        "properties": {
                                            "kind": { "type": "string" },
                                            "namespace": { "type": "string" },
                                            "id": { "type": "string" }
                                        },
                                        "required": ["kind", "namespace", "id"]
                                    },
                                    "target_id": { "type": "string" },
                                    "kind": { "type": "string" },
                                    "text": { "type": "string" }
                                },
                                "required": ["carrier", "target_id", "kind"]
                            },
                            "assessor": {
                                "type": "object",
                                "properties": {
                                    "kind": { "type": "string" },
                                    "namespace": { "type": "string" },
                                    "id": { "type": "string" }
                                },
                                "required": ["kind", "namespace", "id"]
                            },
                            "assessor_role": {
                                "type": "string",
                                "enum": ["holder_self_report", "external_judgment", "product_assessment"],
                                "default": "holder_self_report"
                            },
                            "basis": {
                                "type": "object",
                                "properties": {
                                    "kind": { "type": "string", "enum": ["evidence", "prior"] },
                                    "evidence": {
                                        "type": "array",
                                        "items": {
                                            "type": "object",
                                            "properties": {
                                                "kind": { "type": "string" },
                                                "namespace": { "type": "string" },
                                                "id": { "type": "string" }
                                            },
                                            "required": ["kind", "namespace", "id"]
                                        }
                                    }
                                }
                            },
                            "assessment_context": {
                                "type": "object",
                                "properties": { "context_id": { "type": "string" } },
                                "required": ["context_id"]
                            },
                            "assessed_at": { "type": "string", "description": "RFC 3339 timestamp." },
                            "effective_at": { "type": "string", "description": "RFC 3339 timestamp." },
                            "view": { "type": "string", "enum": ["current", "recorded_at"], "default": "current" },
                            "q": {
                                "type": "object",
                                "properties": {
                                    "value": { "type": "number", "minimum": 0, "maximum": 1 },
                                    "assertion": { "type": "string" },
                                    "method": { "type": "string" },
                                    "calibration": { "type": "string", "enum": ["calibrated", "uncalibrated", "unknown"] }
                                },
                                "required": ["value", "assertion", "method", "calibration"]
                            },
                            "extensions": { "type": "object" }
                        },
                        "required": ["kind", "order", "record_id", "holder", "target", "assessor", "assessor_role", "basis", "assessment_context", "assessed_at", "effective_at", "view", "extensions"]
                    },
                    "statement": {
                        "type": "string",
                        "description": "Shorthand belief statement (stored as target.text)."
                    },
                    "evidence": {
                        "type": "array",
                        "description": "Shorthand evidence list: id strings (ke.* defaults to knowledge_entry, rec* to memory_record) or {kind,id} objects.",
                        "items": {
                            "oneOf": [
                                { "type": "string" },
                                {
                                    "type": "object",
                                    "properties": {
                                        "kind": {
                                            "type": "string",
                                            "enum": ["knowledge_entry", "memory_record", "document", "timeline_event", "memory_subject", "principal", "world", "external"]
                                        },
                                        "namespace": { "type": "string", "default": "mindcore" },
                                        "id": { "type": "string" }
                                    },
                                    "required": ["id"]
                                }
                            ]
                        }
                    },
                    "record_id": {
                        "type": "string",
                        "description": "Shorthand record id (default: deterministic cog_<hash> from statement + idempotency_key)."
                    },
                    "kind": {
                        "type": "string",
                        "enum": ["belief"],
                        "default": "belief",
                        "description": "Shorthand record kind (default: belief)."
                    },
                    "holder_id": {
                        "type": "string",
                        "description": "Shorthand holder entry id (default: the Mind's carrier entry id, as reported by mind_status.carrier_entry_id)."
                    },
                    "target_id": {
                        "type": "string",
                        "default": "prop_<record_id>",
                        "description": "Shorthand proposition target_id."
                    },
                    "q_value": {
                        "type": "number",
                        "minimum": 0,
                        "maximum": 1,
                        "default": 0.8,
                        "description": "Shorthand belief confidence q.value (default: 0.8)."
                    },
                    "assessor_id": {
                        "type": "string",
                        "description": "Shorthand assessor principal id (default: the current principal)."
                    },
                    "assessed_at": {
                        "type": "string",
                        "description": "Shorthand RFC 3339 assessed_at (default: now)."
                    },
                    "effective_at": {
                        "type": "string",
                        "description": "Shorthand RFC 3339 effective_at (default: now)."
                    }
                },
                "required": ["expected_carrier_revision", "idempotency_key"]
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
        ToolSpec {
            name: TOOL_ESCALATIONS_LIST,
            description: "List live escalation markers (requires a live recall grant).",
            admin_only: false,
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: TOOL_ESCALATION_DISMISS,
            description: "Admin write: dismiss one escalation marker (requires --allow-admin-writes and a live review or admin grant).",
            admin_only: true,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "escalation_id": { "type": "string" }
                },
                "required": ["escalation_id"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: TOOL_RETENTION_STATS,
            description: "Admin read: report retained receipt, journal, escalation, and candidate counts (requires --allow-admin-writes and a live admin grant).",
            admin_only: true,
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: TOOL_RETENTION_COMPACT,
            description: "Admin write: compact expired receipts, journal rows, and pending candidates (requires --allow-admin-writes and a live admin grant).",
            admin_only: true,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "now": { "type": "string", "description": "Optional RFC 3339 compaction timestamp (defaults to current UTC time)." }
                },
                "additionalProperties": false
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
    let effective = app.clone().configured_for(conn);
    let app = &effective;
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
    let runtime = app.runtime_for(conn)?;
    block_on(Box::pin(async {
        let opened = open_mind_with(&config, &runtime).await?;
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
            TOOL_REINDEX_VECTORS => ops::reindex_vectors(mind).await,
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
                ops::frame(mind, arguments, &runtime.providers).await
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
            TOOL_LINT_WRITE => {
                let kind = req_str(args, "kind")?;
                let request = match kind {
                    "memory" => {
                        let content = match args.get("content") {
                            Some(Value::String(s)) => json!({ "text": s }),
                            Some(obj) if obj.is_object() => obj.clone(),
                            _ => {
                                return Err(CliError::invalid_input(
                                    "lint_write memory requires content as a string or JSON object",
                                ));
                            }
                        };
                        let extensions = match args.get("extensions") {
                            None | Some(Value::Null) => None,
                            Some(value) if value.is_object() => Some(value.clone()),
                            Some(_) => {
                                return Err(CliError::invalid_input(
                                    "field 'extensions' must be a JSON object",
                                ));
                            }
                        };
                        WriteLintRequest::Memory {
                            subject: opt_str(args, "subject")?.unwrap_or_default().to_owned(),
                            context: opt_str(args, "context")?.map(str::to_owned),
                            content,
                            extensions,
                        }
                    }
                    "knowledge" => {
                        let entry = ops::build_knowledge_entry_from_args(args, "lint-write")?;
                        WriteLintRequest::Knowledge {
                            entry: Box::new(entry),
                        }
                    }
                    "cognition" => {
                        // `kind` names the lint target here, not the record variant.
                        let mut record_args = args.clone();
                        if let Some(object) = record_args.as_object_mut() {
                            object.remove("kind");
                        }
                        let record = ops::build_cognition_record_from_args(
                            &record_args,
                            &config.principal_id,
                            mind.carrier_entry_id(),
                            mind.row().id.as_str(),
                            "lint-write",
                        )?;
                        WriteLintRequest::Cognition {
                            record: Box::new(record),
                        }
                    }
                    "document" => {
                        let text = req_str(args, "text")?;
                        WriteLintRequest::Document {
                            text: text.to_owned(),
                        }
                    }
                    other => {
                        return Err(CliError::invalid_input(format!(
                            "invalid lint_write kind '{other}': expected memory, knowledge, cognition, or document"
                        )));
                    }
                };
                ops::lint_write(mind, request).await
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
            TOOL_ABSORB_PENDING => {
                let subject = req_str(args, "subject")?;
                let context = opt_str(args, "context")?;
                let idempotency_key = req_str(args, "idempotency_key")?;
                let max_candidates = match opt_u64(args, "max_candidates")? {
                    Some(raw) => usize::try_from(raw).map_err(|_| {
                        CliError::invalid_input(
                            "field 'max_candidates' must be between 1 and 256",
                        )
                    })?,
                    None => 32,
                };
                let cursor = opt_str(args, "cursor")?;
                let skip_escalated = opt_bool(args, "skip_escalated")?;
                ops::absorb_pending(
                    mind,
                    AbsorbPendingParams {
                        subject,
                        context,
                        max_candidates,
                        idempotency_key,
                        cursor,
                        skip_escalated,
                    },
                )
                .await
            }
            TOOL_CONSOLIDATE => {
                let subject = req_str(args, "subject")?;
                let context = opt_str(args, "context")?;
                let idempotency_key = req_str(args, "idempotency_key")?;
                let max_records = match opt_u64(args, "max_records")? {
                    Some(raw) => usize::try_from(raw).map_err(|_| {
                        CliError::invalid_input(
                            "field 'max_records' must be between 1 and 256",
                        )
                    })?,
                    None => 32,
                };
                let target = match opt_str(args, "target")? {
                    None | Some("both") => ConsolidateTarget::Both,
                    Some("knowledge") => ConsolidateTarget::Knowledge,
                    Some("cognition") => ConsolidateTarget::Cognition,
                    Some(other) => {
                        return Err(CliError::invalid_input(format!(
                            "invalid target '{other}': expected knowledge, cognition, or both"
                        )));
                    }
                };
                let cursor = opt_str(args, "cursor")?;
                ops::consolidate(
                    mind,
                    ConsolidateParams {
                        subject,
                        context,
                        max_records,
                        target,
                        idempotency_key,
                        cursor,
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
                let idempotency_key = opt_str(args, "idempotency_key")?;
                ops::deliberate(
                    mind,
                    &target.to_string(),
                    &evidence.to_string(),
                    timeout_ms,
                    idempotency_key,
                )
                .await
            }
            TOOL_REVIEW => {
                let candidate_id = req_str(args, "candidate_id")?;
                let idempotency_key = req_str(args, "idempotency_key")?;
                let decision = ops::build_review_decision_from_args(args)?;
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
                let entry = ops::build_knowledge_entry_from_args(args, idempotency_key)?;
                ops::knowledge_put(
                    mind,
                    config.allow_admin_writes,
                    entry,
                    expected_base_revision,
                    idempotency_key,
                )
                .await
            }
            TOOL_COGNITION_APPEND => {
                let expected_carrier_revision = req_u64(args, "expected_carrier_revision")?;
                let idempotency_key = req_str(args, "idempotency_key")?;
                let record = ops::build_cognition_record_from_args(
                    args,
                    &config.principal_id,
                    mind.carrier_entry_id(),
                    mind.row().id.as_str(),
                    idempotency_key,
                )?;
                ops::cognition_append(
                    mind,
                    config.allow_admin_writes,
                    record,
                    expected_carrier_revision,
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
            TOOL_ESCALATIONS_LIST => ops::escalations_list(mind).await,
            TOOL_ESCALATION_DISMISS => {
                let escalation_id = req_str(args, "escalation_id")?;
                ops::escalation_dismiss(
                    mind,
                    config.allow_admin_writes,
                    &config.principal_id,
                    escalation_id,
                )
                .await
            }
            TOOL_RETENTION_STATS => {
                ops::retention_stats(mind, config.allow_admin_writes).await
            }
            TOOL_RETENTION_COMPACT => {
                let now = match opt_str(args, "now")? {
                    Some(raw) => Some(ops::parse_rfc3339(raw, "now")?),
                    None => None,
                };
                ops::retention_compact(mind, config.allow_admin_writes, now).await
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

fn opt_bool(args: &Value, field: &str) -> Result<bool, CliError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(CliError::invalid_input(format!(
            "field '{field}' must be a boolean"
        ))),
    }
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
