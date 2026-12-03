use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use mindcore_spi::frame::{
    self, FrameAdmission, FrameDeps, FrameRequest, RuleReader, RuleSet, Watermark,
};
use mindcore_spi::knowledge::memory::MemoryDocumentStore;
use mindcore_spi::retrieval::{ChannelReadiness, RetrievalCandidate, RetrievalReadiness};
use mindcore_spi::{
    CognitiveTaskKind, DocumentStore, Embedder, EmbeddingIdentity, MindWorkflows, Reasoner,
    RetrievalChannel, RetrievalInput, RetrievalResponse, RuleHead, RuleVersionFence, SpiError,
    StructuredReasonRequest, Suppression, VisibleSet,
};
use serde_json::{json, Value};
use spoke_operations::{SpokeRejectCode, SpokeResult};
use spoke_schemas::Principal;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct Probes {
    channel: AtomicUsize,
    reader: AtomicUsize,
    embedder: AtomicUsize,
    reasoner: AtomicUsize,
}

#[async_trait]
impl Embedder for Probes {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        None
    }
    async fn embed_batch(&self, _: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        self.embedder.fetch_add(1, Ordering::SeqCst);
        Err(SpiError::EmbeddingsUnavailable)
    }
}

#[async_trait]
impl Reasoner for Probes {
    async fn reason_structured(&self, _: StructuredReasonRequest<'_>) -> Result<Value, SpiError> {
        self.reasoner.fetch_add(1, Ordering::SeqCst);
        Err(SpiError::ReasonerUnavailable)
    }
}

#[async_trait]
impl RetrievalChannel for Probes {
    async fn search(&self, collection: &str, _: &RetrievalInput) -> SpokeResult<RetrievalResponse> {
        self.channel.fetch_add(1, Ordering::SeqCst);
        let _ = self.embed_batch(&["query".to_owned()]).await;
        let schema = json!({});
        let _ = self
            .reason_structured(StructuredReasonRequest {
                task_kind: CognitiveTaskKind::Rerank,
                system_prompt: "",
                user_payload: "",
                output_schema: &schema,
            })
            .await;
        SpokeResult::Ok(RetrievalResponse {
            candidates: vec![RetrievalCandidate {
                collection: collection.into(),
                entry_id: "secret".into(),
                section_id: "section".into(),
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

#[async_trait]
impl RuleReader for Probes {
    async fn read_rules(
        &self,
        _: &dyn DocumentStore,
        collection: &str,
        _: &FrameAdmission,
        _: &dyn RuleVersionFence,
    ) -> SpokeResult<RuleSet> {
        self.reader.fetch_add(1, Ordering::SeqCst);
        SpokeResult::Ok(RuleSet {
            rules: vec![frame::RuleSection {
                collection: collection.into(),
                entry_id: "secret".into(),
                section_id: "rule".into(),
                kind: "rule".into(),
                version: 1,
                bytes: b"private rule".to_vec(),
            }],
            facts: vec![],
            conflicts: vec![],
        })
    }
}

#[async_trait]
impl RuleVersionFence for Probes {
    async fn head(&self, _: &str, _: &str) -> SpokeResult<RuleHead> {
        SpokeResult::Ok(RuleHead {
            version: 1,
            commit: "commit".into(),
        })
    }
}

pub async fn assert_refusal(workflow: Option<&dyn MindWorkflows>) {
    let probes = Probes::default();
    let store = MemoryDocumentStore::default();
    let mut admission = FrameAdmission::default();
    admission.sections.insert(
        ("collection".into(), "secret".into(), "section".into()),
        Suppression::Applicable,
    );
    let deps = FrameDeps {
        retrieval: &probes,
        rule_reader: &probes,
        admission: &admission,
        freshness: &probes,
        documents: &store,
    };
    let now = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let request = FrameRequest {
        mind_id: "mind",
        memory: serde_json::from_value(json!({
            "space_id": "mind",
            "subject_id": "subject",
            "selection": { "mode": "shared_only" },
            "budget": { "max_items": 10 }
        }))
        .unwrap(),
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
        min_reserve: 0,
        tokenizer: str::len,
        host_ext: Default::default(),
        watermark: Watermark {
            memory_snapshot: vec![],
            knowledge_rev: 0,
            projection: vec![],
            now,
        },
    };
    let principal: Principal =
        serde_json::from_value(json!({"principal_id":"prn_unadmitted", "extensions":{}})).unwrap();
    let result = if let Some(workflow) = workflow {
        workflow
            .assemble_mind_frame(&principal, &request, &deps, now, None)
            .await
    } else {
        frame::assemble(&deps, &principal, &request, now, None).await
    };
    assert!(
        matches!(&result, Err(SpiError::Settlement(error)) if error.code == SpokeRejectCode::CapabilityPortMissing)
    );
    assert_eq!(probes.reader.load(Ordering::SeqCst), 0);
    assert_eq!(probes.channel.load(Ordering::SeqCst), 0);
    assert_eq!(probes.embedder.load(Ordering::SeqCst), 0);
    assert_eq!(probes.reasoner.load(Ordering::SeqCst), 0);

    assert!(
        matches!(probes.read_rules(&store, "collection", &admission, &probes).await, SpokeResult::Ok(rules) if !rules.rules.is_empty())
    );
    assert!(
        matches!(probes.search("collection", &request.retrieval).await, SpokeResult::Ok(response) if !response.candidates.is_empty())
    );
    assert_eq!(probes.reader.load(Ordering::SeqCst), 1);
    assert_eq!(probes.channel.load(Ordering::SeqCst), 1);
    assert_eq!(probes.embedder.load(Ordering::SeqCst), 1);
    assert_eq!(probes.reasoner.load(Ordering::SeqCst), 1);
}
