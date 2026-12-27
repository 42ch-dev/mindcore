//! The SPOKE frame tool: the deterministic assembly as one complete replay request.
//!
//! The tool adds no decision logic: it decodes the in-process inputs, builds the one
//! authenticated frame session the runtime composes, and calls the pinned
//! `MindWorkflows::assemble_mind_frame`. The `host_ext` audit, admission, snapshot checks and
//! release revalidation are the kernel's and run exactly as they do in-process.
//!
//! Two in-process inputs have no wire shape, and neither changes a decision: the tokenizer is the
//! canonical byte-length function every in-process caller supplies, and the pure `RetrievalMod`
//! slot is absent, so the tool assembles zero-Mod frames. The peer supplies `visible` for replay
//! completeness; the authenticated snapshot replaces it with its own admitted visible set, so the
//! wire value can neither widen nor narrow what the frame discloses.

use std::collections::BTreeMap;
use std::sync::Arc;

use mindcore_sqlite::ConnectionHandle;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::spoke::entry::TenantRepos;
use crate::spoke::MemoryWorkflowBinding;
use mindcore_spi::frame::{
    FrameAdmission, FrameDeps, FrameRequest, FrameSession, SystemFrameClock, Watermark,
};
use mindcore_spi::frame_binding::HostExt;
use mindcore_spi::{MindWorkflows, RetrievalInput, SpiError, SpiMindWorkflows, VisibleSet};
use spoke_operations::{spoke_reject, SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::{MemoryRecallRequest, Principal};

use crate::frame::FrameComposition;

/// The stable capability id of the frame carrier.
pub const ASSEMBLE_MIND_FRAME: &str = "tools.mindcore.assemble_mind_frame";

/// The complete replay request, as the tool decodes it.
///
/// Every member names an input the in-process call takes. `tokenizer` and `retrieval_mod` are the
/// two exceptions stated at the module: the first is fixed to the canonical byte-length function,
/// the second is always absent.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FrameArguments {
    mind_id: String,
    memory: Value,
    counterparty_id: String,
    scene_ctx: String,
    collection: String,
    retrieval: RetrievalArguments,
    budget: usize,
    #[serde(default)]
    min_reserve: usize,
    now: String,
    #[serde(default)]
    host_ext: HostExt,
    #[serde(default)]
    watermark: Option<Watermark>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetrievalArguments {
    text: String,
    #[serde(default)]
    query: Option<VectorArguments>,
    k: usize,
    per_document_cap: usize,
    #[serde(default)]
    visible: BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VectorArguments {
    vector: Vec<f32>,
    identity: IdentityArguments,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityArguments {
    provider_id: String,
    model_id: String,
    model_version: String,
    dim: usize,
}

/// The decoded complete replay request: everything the one assembly body reads.
struct FrameInput {
    mind_id: String,
    memory: MemoryRecallRequest,
    counterparty_id: String,
    scene_ctx: String,
    collection: String,
    retrieval: RetrievalInput,
    budget: usize,
    min_reserve: usize,
    now: chrono::DateTime<chrono::Utc>,
    host_ext: HostExt,
    watermark: Option<Watermark>,
}

/// Decode the request, assemble through the authenticated session, and answer the frame.
pub async fn assemble(
    principal: &Principal,
    repos: &Arc<TenantRepos>,
    connection: &ConnectionHandle,
    reflections: bool,
    arguments: Value,
) -> SpokeResult<Value> {
    let input = match decode(arguments) {
        SpokeResult::Ok(input) => input,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let composition = match FrameComposition::for_authenticated_principal_with_clock(
        principal.clone(),
        repos,
        Arc::new(SystemFrameClock),
    )
    .await
    {
        SpokeResult::Ok(composition) => Arc::new(composition),
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    assemble_decoded(composition, connection, reflections, input).await
}

/// Decode the request and assemble through the authenticated composition the handle opened with.
/// The facade keeps the host's trusted clock; the SPOKE tool above keeps its system-clock one.
pub(crate) async fn assemble_in_composition(
    composition: &Arc<FrameComposition>,
    connection: &ConnectionHandle,
    reflections: bool,
    arguments: Value,
) -> SpokeResult<Value> {
    let input = match decode(arguments) {
        SpokeResult::Ok(input) => input,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    assemble_decoded(Arc::clone(composition), connection, reflections, input).await
}

/// The one request decode: every wire member becomes the in-process input it names.
fn decode(arguments: Value) -> SpokeResult<FrameInput> {
    let arguments: FrameArguments = match serde_json::from_value(arguments) {
        Ok(arguments) => arguments,
        Err(error) => return invalid(error.to_string()),
    };
    let memory: MemoryRecallRequest = match serde_json::from_value(arguments.memory) {
        Ok(memory) => memory,
        Err(error) => return invalid(format!("the memory request does not decode: {error}")),
    };
    let now = match chrono::DateTime::parse_from_rfc3339(&arguments.now) {
        Ok(now) => now.with_timezone(&chrono::Utc),
        Err(error) => return invalid(format!("the assembly time does not decode: {error}")),
    };
    let mut visible = VisibleSet::new();
    for (entry_id, sections) in arguments.retrieval.visible {
        for section_id in sections {
            visible.admit(entry_id.clone(), section_id);
        }
    }
    let retrieval = RetrievalInput {
        text: arguments.retrieval.text,
        query: arguments
            .retrieval
            .query
            .map(|query| mindcore_spi::VectorQuery {
                vector: query.vector,
                identity: mindcore_spi::EmbeddingIdentity {
                    provider_id: query.identity.provider_id,
                    model_id: query.identity.model_id,
                    model_version: query.identity.model_version,
                    dim: query.identity.dim,
                },
            }),
        k: arguments.retrieval.k,
        per_document_cap: arguments.retrieval.per_document_cap,
        visible,
    };
    SpokeResult::Ok(FrameInput {
        mind_id: arguments.mind_id,
        memory,
        counterparty_id: arguments.counterparty_id,
        scene_ctx: arguments.scene_ctx,
        collection: arguments.collection,
        retrieval,
        budget: arguments.budget,
        min_reserve: arguments.min_reserve,
        now,
        host_ext: arguments.host_ext,
        watermark: arguments.watermark,
    })
}

/// The one assembly body: the decoded request over the authenticated composition.
async fn assemble_decoded(
    composition: Arc<FrameComposition>,
    connection: &ConnectionHandle,
    reflections: bool,
    input: FrameInput,
) -> SpokeResult<Value> {
    let request = FrameRequest {
        mind_id: &input.mind_id,
        memory: input.memory,
        counterparty_id: &input.counterparty_id,
        scene_ctx: &input.scene_ctx,
        collection: &input.collection,
        retrieval: input.retrieval,
        budget: input.budget,
        min_reserve: input.min_reserve,
        tokenizer: str::len,
        host_ext: input.host_ext,
        watermark: input.watermark,
    };
    let principal = composition.principal();
    let admission = FrameAdmission::default();
    let session: Arc<dyn FrameSession> = composition.clone();
    let freshness = composition.rule_version_fence();
    // The handles are retained for source compatibility and are not read by a session-backed
    // assembly; the composition's own are passed so no fabricated provider can stand in.
    let deps = FrameDeps {
        retrieval: composition.retrieval(),
        rule_reader: &*composition,
        admission: &admission,
        freshness: &freshness,
        documents: composition.documents(),
    };
    let workflows =
        SpiMindWorkflows::new(MemoryWorkflowBinding::new(connection.clone(), reflections))
            .with_frame_session(session);
    match workflows
        .assemble_mind_frame(principal, &request, &deps, input.now, None)
        .await
    {
        Ok(frame) => match serde_json::to_value(&frame) {
            Ok(value) => SpokeResult::Ok(value),
            Err(error) => SpokeResult::Reject(SpokeReject {
                code: SpokeRejectCode::InternalError,
                message: format!("the assembled frame could not encode: {error}"),
                details: None,
            }),
        },
        Err(error) => SpokeResult::Reject(frame_refusal(error)),
    }
}

/// The frame's refusal as the seam states it: a settlement keeps its reject, and every other
/// variant maps to the same stable kind the other tools use.
fn frame_refusal(error: SpiError) -> SpokeReject {
    crate::providers::workflow_reject(error)
}

fn invalid<T>(message: String) -> SpokeResult<T> {
    spoke_reject(SpokeRejectCode::InvalidInput, message, None)
}

/// The advertised input: the complete replay request.
pub fn input() -> Value {
    json!({
        "$id": "https://mindcore.invalid/schemas/tools/assemble-mind-frame.input.schema.json",
        "type": "object",
        "additionalProperties": false,
        "required": [
            "mind_id", "memory", "counterparty_id", "scene_ctx", "collection", "retrieval",
            "budget", "now"
        ],
        "properties": {
            "mind_id": {
                "type": "string",
                "minLength": 1,
                "description": "The frame's Mind; the memory request must name it too."
            },
            "memory": {
                "type": "object",
                "description": "The SPOKE MemoryRecallRequest the frame recalls under.",
                "additionalProperties": true
            },
            "counterparty_id": { "type": "string" },
            "scene_ctx": {
                "type": "string",
                "description": "The scene context the frame meters into m_delta."
            },
            "collection": {
                "type": "string",
                "minLength": 1,
                "description": "The Mind's registered collection; assembly refuses another."
            },
            "retrieval": {
                "type": "object",
                "additionalProperties": false,
                "required": ["text", "k", "per_document_cap"],
                "properties": {
                    "text": { "type": "string" },
                    "query": {
                        "type": ["object", "null"],
                        "additionalProperties": false,
                        "required": ["vector", "identity"],
                        "properties": {
                            "vector": {
                                "type": "array",
                                "items": { "type": "number" }
                            },
                            "identity": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": [
                                    "provider_id", "model_id", "model_version", "dim"
                                ],
                                "properties": {
                                    "provider_id": { "type": "string" },
                                    "model_id": { "type": "string" },
                                    "model_version": { "type": "string" },
                                    "dim": { "type": "integer", "minimum": 0 }
                                }
                            }
                        }
                    },
                    "k": { "type": "integer", "minimum": 0 },
                    "per_document_cap": { "type": "integer", "minimum": 0 },
                    "visible": {
                        "type": "object",
                        "description": "Replay completeness only: the authenticated session \
                                        replaces it with its own admitted visible set.",
                        "additionalProperties": {
                            "type": "array",
                            "items": { "type": "string" }
                        }
                    }
                }
            },
            "budget": { "type": "integer", "minimum": 0 },
            "min_reserve": { "type": "integer", "minimum": 0 },
            "now": {
                "type": "string",
                "description": "The explicit assembly time, RFC 3339."
            },
            "host_ext": {
                "type": "object",
                "description": "Host inputs. The in-process audit admits correlation_id and \
                                timestamp only; any other key refuses HOST_EXT_DECISION_BEARING.",
                "additionalProperties": true
            },
            "watermark": {
                "type": ["object", "null"],
                "description": "The watermark a re-presented frame carries; a moved one refuses.",
                "additionalProperties": true
            }
        }
    })
}

/// The advertised output: the frame the in-process call returns.
pub fn output() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "m0", "m1", "m2", "m_delta", "mod_hints", "completeness_flags", "watermark",
            "host_ext_keys"
        ],
        "properties": {
            "m0": { "type": "string" },
            "m1": { "type": "array", "items": { "type": "object" } },
            "m1_proc": {
                "type": "array",
                "items": { "type": "object" },
                "description": "The soft-procedure part; absent in a Phase 1A frame."
            },
            "m2": { "type": "array", "items": { "type": "object" } },
            "m_delta": { "type": "string" },
            "mod_hints": { "type": "array", "items": { "type": "string" } },
            "completeness_flags": {
                "type": "object",
                "properties": {
                    "retrieval_readiness": {
                        "type": "object",
                        "description": "Retrieval channel readiness; absent when the frame halted before search."
                    }
                },
                "additionalProperties": true
            },
            "watermark": { "type": "object" },
            "host_ext_keys": { "type": "array", "items": { "type": "string" } },
            "cognition": {
                "description": "Derived MindState JSON for the registered cognition carrier; absent when no judgment exists."
            },
            "fact_knowledge": {
                "type": "array",
                "items": { "type": "object" },
                "description": "Admitted non-carrier, non-spec Knowledge entries; absent when empty."
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accepts(schema: &Value, value: &Value) -> bool {
        match schema.get("type").and_then(Value::as_str) {
            Some("object") => {
                let Some(object) = value.as_object() else {
                    return false;
                };
                let properties = schema.get("properties").and_then(Value::as_object);
                for name in schema
                    .get("required")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    if !object.contains_key(name) {
                        return false;
                    }
                }
                object.iter().all(|(name, member)| {
                    match properties.and_then(|properties| properties.get(name)) {
                        Some(property) => accepts(property, member),
                        None => schema.get("additionalProperties") != Some(&Value::Bool(false)),
                    }
                })
            }
            Some("array") => value
                .as_array()
                .is_some_and(|items| items.iter().all(|item| accepts(&schema["items"], item))),
            Some("string") => value.is_string(),
            Some(_) => false,
            None => true,
        }
    }

    fn legacy_frame() -> Value {
        json!({
            "m0": "mind",
            "m1": [],
            "m1_proc": [],
            "m2": [],
            "m_delta": "",
            "mod_hints": [],
            "completeness_flags": {
                "rule_overflow": false,
                "overflow_halt": false,
                "overflowed_rule_ids": [],
                "overflow_needed_tokens": 0,
                "overflow_budget": 0,
                "conflict_pending": false,
                "conflict_ids": [],
                "suppressed": [],
                "unanchored": [],
                "truncated": [],
                "token_meter": {
                    "total": 0, "min_reserve": 0, "m0": 0, "m1_hard": 0, "m1_proc": 0,
                    "m2": 0, "m_delta": 0, "m2_remain": 0
                }
            },
            "watermark": {
                "memory_snapshot": [], "memory_vectors": [], "grant_snapshot": "g",
                "knowledge_rev": 0, "projection": [], "document_heads": [],
                "now": "2026-01-01T00:00:00Z"
            },
            "host_ext_keys": []
        })
    }

    #[test]
    fn frame_output_schema_accepts_optional_unified_fields() {
        let schema = output();
        assert_eq!(schema["additionalProperties"], json!(false));
        assert_eq!(
            schema["required"],
            json!([
                "m0",
                "m1",
                "m2",
                "m_delta",
                "mod_hints",
                "completeness_flags",
                "watermark",
                "host_ext_keys"
            ])
        );
        assert!(accepts(&schema, &legacy_frame()), "an old frame validates");
        let mut unified = legacy_frame();
        unified["cognition"] = json!({"mind_state_id": "mind"});
        unified["fact_knowledge"] = json!([{"source": "knowledge", "entry_id": "fact.a"}]);
        unified["completeness_flags"]["retrieval_readiness"] =
            json!({"lexical": "served", "vector": "unavailable", "truncated": 0});
        assert!(
            accepts(&schema, &unified),
            "a frame with the optional unified fields validates"
        );
    }
}
