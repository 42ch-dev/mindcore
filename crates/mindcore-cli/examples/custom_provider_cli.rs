//! A runnable example of composing your own Mindcore CLI + stdio MCP binary.
//!
//! Build and run with the opt-in `deliberation` feature enabled:
//!
//! ```sh
//! cargo run -p mindcore-cli --features deliberation --example custom_provider_cli -- --help
//! cargo run -p mindcore-cli --features deliberation --example custom_provider_cli -- --skill
//! ```
//!
//! The example injects a deterministic, in-process embedder and a small heuristic reasoner, so it
//! needs no network. In a real consumer these are your own provider implementations behind
//! `mindcore_runtime::{Embedder, Reasoner}`. The custom `acme_ping` MCP tool and the skill
//! addendum show the remaining builder seams.

use std::sync::Arc;

use async_trait::async_trait;
use mindcore_cli::{CustomTool, MindcoreCliBuilder};
use mindcore_runtime::{
    CognitiveTaskKind, Embedder, EmbeddingIdentity, PromptModule, Reasoner, SpiError,
    StructuredReasonRequest,
};
use serde_json::{json, Value};

/// Deterministic 4-dimensional bag-of-bytes embedding (no network, no model).
struct HashEmbedder {
    identity: EmbeddingIdentity,
}

impl HashEmbedder {
    fn new() -> Self {
        Self {
            identity: EmbeddingIdentity {
                provider_id: "example".to_owned(),
                model_id: "hash-embedder".to_owned(),
                model_version: "1".to_owned(),
                dim: 4,
            },
        }
    }
}

#[async_trait]
impl Embedder for HashEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        Ok(texts
            .iter()
            .map(|text| {
                let mut vector = [0.0f32; 4];
                for (index, byte) in text.bytes().enumerate() {
                    vector[index % 4] += f32::from(byte) / 255.0;
                }
                if vector.iter().all(|value| *value == 0.0) {
                    vector[0] = 1.0;
                }
                vector.to_vec()
            })
            .collect())
    }
}

/// Small deterministic reasoner for the absorb and deliberate workflow legs.
struct DemoReasoner;

#[async_trait]
impl Reasoner for DemoReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        let payload: Value = serde_json::from_str(request.user_payload)
            .map_err(|error| SpiError::InvalidReasonerOutput(error.to_string()))?;
        match request.task_kind {
            CognitiveTaskKind::Absorb => {
                if let Some(record_id) = payload
                    .pointer("/records/0/record_id")
                    .and_then(Value::as_str)
                {
                    Ok(json!({ "action": "promote", "evidence_ids": [record_id] }))
                } else {
                    Ok(
                        json!({ "action": "dismiss", "rationale": "no evidence record", "evidence_ids": [] }),
                    )
                }
            }
            CognitiveTaskKind::Deliberate => Ok(json!({
                "recommendation": { "kind": "promote", "target_kind": "belief" },
                "rationale": "demo reasoner accepts the supplied evidence",
                "evidence_ids": ["ev_demo"],
                "record_ids": [],
                "record": {
                    "kind": "belief",
                    "order": 1,
                    "q": {
                        "value": 0.8,
                        "assertion": "belief_attribution",
                        "method": "two_witness_reports",
                        "calibration": "uncalibrated"
                    },
                    "assessor_role": "holder_self_report",
                    "basis": {
                        "kind": "prior",
                        "description": "demo evidence"
                    }
                }
            })),
            other => Err(SpiError::ReasonerFailed(format!(
                "demo reasoner has no answer for {other:?}"
            ))),
        }
    }
}

fn demo_app() -> mindcore_cli::MindcoreApp {
    MindcoreCliBuilder::new()
        .server_name("acme-mind")
        .server_version("acme-cli")
        .embedder(Arc::new(HashEmbedder::new()))
        .reasoner(Arc::new(DemoReasoner))
        // Zero-boilerplate settlement: `BoundedAutoPolicy` is the default whenever a
        // `Reasoner` is installed. Call `.human_review_policy()` to hold drafts for review.
        .bounded_auto_policy()
        // Layer 3 extension appended after the built-in absorb methodology modules.
        .prompt_extension(PromptModule {
            id: "acme.gate_policy".to_owned(),
            title: "Acme gate policy".to_owned(),
            content: "Prefer promote for concrete gate-state facts backed by a cited record."
                .to_owned(),
            task_kinds: Some(vec![CognitiveTaskKind::Absorb]),
        })
        .skill_addendum(
            "## Host addendum\n\nThis composed binary injects a deterministic demo Embedder and Reasoner with a Layer 3 `acme.gate_policy` prompt extension, so `recall-context` and `frame` use hybrid retrieval and `absorb` / `absorb-pending` / `deliberate` are installed.",
        )
        .custom_tool(CustomTool::new(
            "acme_ping",
            "Reply with pong (example custom MCP tool).",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            |_| Ok(json!({ "pong": true })),
        ))
        .build()
}

fn main() {
    std::process::exit(demo_app().run());
}

#[cfg(test)]
mod tests {
    #[test]
    fn skill_text_advertises_reasoner_and_layer3_extension() {
        let app = super::demo_app();
        assert!(app.installed_absorb());
        assert_eq!(app.providers().prompt_extensions.len(), 1);
        assert_eq!(app.providers().prompt_extensions[0].id, "acme.gate_policy");
        let skill = app.skill_text();
        assert!(skill.contains("Installed Capability: Reasoner-Backed Settlement"));
        assert!(skill.contains("mind_absorb_pending"));
        assert!(skill.contains("acme.gate_policy"));
    }
}
