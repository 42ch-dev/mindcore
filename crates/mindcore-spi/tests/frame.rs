use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use mindcore_spi::frame::{self, FrameAdmission, FrameDeps, FrameRequest, RuleReader, Watermark};
use mindcore_spi::frame_binding::FrameRule;
use mindcore_spi::knowledge::memory::MemoryDocumentStore;
use mindcore_spi::retrieval::{ChannelReadiness, RetrievalCandidate, RetrievalReadiness};
use mindcore_spi::{
    DocumentStore, Embedder, EmbeddingIdentity, MindCapabilities, Reasoner, RetrievalChannel,
    RetrievalInput, RetrievalResponse, RuleHead, RuleSuppression, RuleVersionFence, SpiError,
    StructuredReasonRequest, Suppression, VisibleSet,
};
use serde_json::Value;
use spoke_operations::SpokeResult;
use spoke_schemas::Principal;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct Providers {
    embedding: AtomicUsize,
    reasoning: AtomicUsize,
    router: AtomicUsize,
}
#[async_trait]
impl Embedder for Providers {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        None
    }
    async fn embed_batch(&self, _: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        self.embedding.fetch_add(1, Ordering::SeqCst);
        Err(SpiError::EmbeddingsUnavailable)
    }
}
#[async_trait]
impl Reasoner for Providers {
    async fn reason_structured(&self, _: StructuredReasonRequest<'_>) -> Result<Value, SpiError> {
        self.reasoning.fetch_add(1, Ordering::SeqCst);
        Err(SpiError::ReasonerUnavailable)
    }
}
struct Channel;
#[async_trait]
impl RetrievalChannel for Channel {
    async fn search(
        &self,
        collection: &str,
        input: &RetrievalInput,
    ) -> SpokeResult<RetrievalResponse> {
        assert!(input.visible.contains("doc", "visible"));
        assert!(!input.visible.contains("doc", "hidden"));
        SpokeResult::Ok(RetrievalResponse {
            candidates: vec![RetrievalCandidate {
                collection: collection.into(),
                entry_id: "doc".into(),
                section_id: "visible".into(),
                score: 1.0,
            }],
            readiness: RetrievalReadiness {
                lexical: ChannelReadiness::Served,
                vector: ChannelReadiness::Unavailable,
                truncated: 0,
            },
        })
    }
}
struct Reader;
#[async_trait]
impl RuleReader for Reader {
    async fn read_rules(
        &self,
        _: &dyn DocumentStore,
        collection: &str,
        suppression: &dyn RuleSuppression,
        _: &dyn RuleVersionFence,
    ) -> SpokeResult<Vec<FrameRule>> {
        assert!(matches!(
            suppression.decide(collection, "doc", "visible").await,
            SpokeResult::Ok(Suppression::Applicable)
        ));
        assert!(matches!(
            suppression.decide(collection, "doc", "hidden").await,
            SpokeResult::Ok(Suppression::Suppressed)
        ));
        SpokeResult::Ok(Vec::new())
    }
}
struct Fence;
#[async_trait]
impl RuleVersionFence for Fence {
    async fn head(&self, _: &str, _: &str) -> SpokeResult<RuleHead> {
        SpokeResult::Ok(RuleHead {
            version: 1,
            commit: "commit".into(),
        })
    }
}

#[tokio::test]
async fn skeleton_uses_one_admission_and_no_providers() {
    let providers = Providers::default();
    let _caps = MindCapabilities {
        embedder: Some(&providers),
        reasoner: Some(&providers),
        policy_hook: None,
    };
    let mut admission = FrameAdmission::default();
    admission.sections.insert(
        ("collection".into(), "doc".into(), "visible".into()),
        Suppression::Applicable,
    );
    admission.sections.insert(
        ("collection".into(), "doc".into(), "hidden".into()),
        Suppression::Suppressed,
    );
    let store = MemoryDocumentStore::default();
    let deps = FrameDeps {
        retrieval: &Channel,
        rule_reader: &Reader,
        admission: &admission,
        freshness: &Fence,
        documents: &store,
    };
    let now = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let request = FrameRequest {
        mind_id: "mind",
        counterparty_id: "other",
        scene_ctx: "scene",
        collection: "collection",
        retrieval: RetrievalInput {
            text: "query".into(),
            query: None,
            k: 10,
            per_document_cap: 10,
            visible: VisibleSet::new(),
        },
        budget: 100,
        host_ext: Default::default(),
        watermark: Watermark {
            memory_snapshot: vec![],
            knowledge_rev: 0,
            projection: vec![],
            now,
        },
    };
    let principal: Principal =
        serde_json::from_value(serde_json::json!({"principal_id":"prn_1", "extensions":{}}))
            .unwrap();
    let frame = frame::assemble(&deps, &principal, &request, now, None)
        .await
        .unwrap();
    assert_eq!(frame.m2[0].section_id, "visible");
    assert_eq!(frame.m_delta, "scene");
    let bytes = serde_json::to_vec(&frame).unwrap();
    let decoded: mindcore_spi::MindFrame = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(decoded, frame);
    assert_eq!(providers.embedding.load(Ordering::SeqCst), 0);
    assert_eq!(providers.reasoning.load(Ordering::SeqCst), 0);
    assert_eq!(providers.router.load(Ordering::SeqCst), 0);
}

#[test]
fn workflow_signature_has_one_mod_no_capabilities_and_explicit_time() {
    let source = include_str!("../src/lib.rs");
    let signature = source
        .split("async fn assemble_mind_frame(")
        .nth(1)
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let mod_types: Vec<_> = signature
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| s.ends_with("Mod"))
        .collect();
    assert_eq!(mod_types, ["RetrievalMod"]);
    assert!(signature.contains("FrameDeps"));
    assert!(signature.contains("now:"));
    assert!(!signature.contains("MindCapabilities"));
}
