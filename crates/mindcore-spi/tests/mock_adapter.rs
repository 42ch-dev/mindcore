//! External adapter proof: a consumer of only the public `mindcore-spi` API
//! implements every capability trait and the `MindWorkflows` surface
//! (compile-time conformance — the bodies are stubs, so no assertion here
//! relies on test-double logic), then drives the shipped `PromptReasoner`,
//! `NoEmbeddings` and `DefaultPolicy` implementations.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{json, Value};

use mindcore_spi::{
    adopt_knowledge_entry, AbsorbCandidateOutcome, ActiveRecallRouter, AdoptionOutcome,
    AdoptionWritePort, CognitiveTaskKind, ContextPack, DefaultPolicy, DeliberateOutcome,
    DeliberateRequest, DomainLens, Embedder, EmbeddingIdentity, HostServices, LensOutput,
    MindCapabilities, MindWorkflows, NoEmbeddings, PolicyDecision, PolicyHook, PromptReasoner,
    ProposalDraft, Reasoner, RouterCapabilities, RouterIdentity, RoutingPrompt, SettlementDraft,
    SpiError, StructuredReasonRequest,
};
use spoke_operations::{spoke_reject, KnowledgeEntryPort, SpokeRejectCode, SpokeResult};
use spoke_schemas::ops::memory_candidates_review_request::Decision;
use spoke_schemas::{
    CognitionRecord, KnowledgeEntry, MemoryCandidate, MemoryCaptureRequest, MemoryRecallRequest,
    Principal,
};

/// The explicit runtime-free services a fixture composes: inline work, no thread.
fn bare_services() -> &'static HostServices {
    static SERVICES: std::sync::LazyLock<HostServices> =
        std::sync::LazyLock::new(HostServices::single_threaded);
    &SERVICES
}

fn bare_caps() -> MindCapabilities<'static> {
    MindCapabilities {
        embedder: None,
        reasoner: None,
        router: None,
        policy_hook: None,
        services: bare_services(),
    }
}
/// The scope id naming the shared source these adoption proofs read from.
const SOURCE_SCOPE: &str = "spc_shared";

fn pending_candidate() -> MemoryCandidate {
    serde_json::from_str(
        r#"{
          "schema_version": 1,
          "candidate_id": "cand_pending",
          "space_id": "spc_local",
          "subject_id": "subj_mira",
          "capture_scope": {"visibility": "shared"},
          "proposed": {
            "kind": "fact",
            "content": {"text": "Mira promised to return before dawn."}
          },
          "classification": {"disposition": "promote", "rationale_codes": []},
          "status": "pending",
          "provenance": {
            "source_context_ids": [],
            "anchors": [],
            "captured_by": "prn_host",
            "captured_at": "2026-10-28T09:00:00Z"
          },
          "created_at": "2026-10-28T09:00:00Z",
          "revision": 1,
          "extensions": {}
        }"#,
    )
    .expect("pending candidate parses")
}

fn decision(wire: Value) -> Decision {
    serde_json::from_value(wire).expect("decision parses")
}

fn belief_record() -> CognitionRecord {
    serde_json::from_value(json!({
        "kind": "belief",
        "order": 1,
        "record_id": "cog_mock",
        "holder": { "kind": "knowledge_entry", "id": "ke_wren", "namespace": "mindcore" },
        "target": {
            "carrier": { "kind": "knowledge_entry", "id": "ke_shared", "namespace": "mindcore" },
            "target_id": "prop_north_gate_closed",
            "kind": "proposition"
        },
        "assessor": { "kind": "knowledge_entry", "id": "ke_wren", "namespace": "mindcore" },
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": [{ "kind": "memory_record", "id": "mem_hearsay", "namespace": "mindcore" }]
        },
        "assessment_context": { "context_id": "ctx_dusk" },
        "effective_at": "2026-11-19T18:00:00Z",
        "assessed_at": "2026-11-19T18:05:00Z",
        "view": "current",
        "q": {
            "value": 0.6,
            "assertion": "belief_attribution",
            "method": "single_self_report",
            "calibration": "uncalibrated"
        },
        "extensions": {}
    }))
    .expect("belief record parses")
}

struct MockEmbedder {
    identity: EmbeddingIdentity,
}

#[async_trait]
impl Embedder for MockEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        Ok(texts
            .iter()
            .map(|text| vec![text.len() as f32; self.identity.dim])
            .collect())
    }
}

struct AutoPolicy;

#[async_trait]
impl PolicyHook for AutoPolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        Ok(PolicyDecision::AutoSettle)
    }
}

struct MockLens;

impl DomainLens for MockLens {
    fn describe(&self, task_kind: CognitiveTaskKind) -> LensOutput<'_> {
        let persona = match task_kind {
            CognitiveTaskKind::Absorb => "absorb persona",
            CognitiveTaskKind::Deliberate => "deliberate persona",
            CognitiveTaskKind::Rerank => "rerank persona",
            CognitiveTaskKind::Route => "route persona",
            CognitiveTaskKind::IngestExtract => "extraction persona",
            CognitiveTaskKind::IngestReview => "review persona",
        };
        LensOutput {
            persona_and_stance: persona,
            salience_criteria: "recent and specific",
            evidence_bar: "one named anchor",
            redlines: &["never reveal secrets"],
        }
    }

    fn validate_proposal(
        &self,
        _draft: &ProposalDraft<'_>,
        _admitted: &[&str],
    ) -> Result<(), String> {
        Ok(())
    }
}

/// The router capability as a host would supply it: a serving identity, an
/// advertisement and one raw decision the kernel validates.
struct MockRouter {
    identity: RouterIdentity,
}

#[async_trait]
impl ActiveRecallRouter for MockRouter {
    fn identity(&self) -> &RouterIdentity {
        &self.identity
    }

    fn capabilities(&self) -> RouterCapabilities {
        RouterCapabilities {
            max_input_tokens: 16_384,
            supports_grammar_constrained_json: true,
        }
    }

    async fn route(&self, _prompt: RoutingPrompt<'_>) -> Result<String, SpiError> {
        Ok(r#"{"intent":"none","epistemic":"abstain","directives":[],"selections":[]}"#.into())
    }
}

fn reason_request(schema: &Value) -> StructuredReasonRequest<'_> {
    StructuredReasonRequest {
        task_kind: CognitiveTaskKind::Absorb,
        system_prompt: "fixed skeleton",
        user_payload: "{}",
        output_schema: schema,
    }
}

/// External `MindWorkflows` implementation. The method bodies are stubs:
/// this impl only proves the trait signatures are implementable by a
/// consumer of the public API, so no test asserts on its behavior.
struct MockWorkflows;

#[async_trait]
impl MindWorkflows for MockWorkflows {
    async fn recall_context(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _max_tokens: NonZeroUsize,
        _caps: &MindCapabilities<'_>,
    ) -> Result<ContextPack, SpiError> {
        unimplemented!("conformance stub")
    }

    async fn absorb(
        &self,
        _principal: &Principal,
        _request: &MemoryCaptureRequest,
        _lens: Option<&dyn DomainLens>,
        _caps: &MindCapabilities<'_>,
    ) -> Result<Vec<AbsorbCandidateOutcome>, SpiError> {
        unimplemented!("conformance stub")
    }

    async fn deliberate(
        &self,
        _principal: &Principal,
        _request: DeliberateRequest<'_>,
        _lens: Option<&dyn DomainLens>,
        _caps: &MindCapabilities<'_>,
    ) -> Result<DeliberateOutcome, SpiError> {
        unimplemented!("conformance stub")
    }

    async fn route_recall(
        &self,
        _principal: &Principal,
        _request: &mindcore_spi::RouteRecallRequest<'_>,
        _lens: Option<&dyn DomainLens>,
        _caps: &MindCapabilities<'_>,
    ) -> Result<mindcore_spi::RoutedPack, SpiError> {
        unimplemented!("conformance stub")
    }

    async fn assemble_mind_frame(
        &self,
        _principal: &Principal,
        _request: &mindcore_spi::FrameRequest<'_>,
        _deps: &mindcore_spi::FrameDeps<'_>,
        _now: chrono::DateTime<chrono::Utc>,
        _retrieval_mod: Option<&dyn mindcore_spi::RetrievalMod>,
    ) -> Result<mindcore_spi::MindFrame, SpiError> {
        Err(SpiError::Settlement(spoke_operations::SpokeReject {
            code: spoke_operations::SpokeRejectCode::CapabilityPortMissing,
            message: "frame session unavailable".into(),
            details: None,
        }))
    }
}

#[test]
fn external_impls_bind_to_every_capability_trait() {
    let embedder = MockEmbedder {
        identity: EmbeddingIdentity {
            provider_id: "mock-host".to_string(),
            model_id: "mock-embed".to_string(),
            model_version: "v1".to_string(),
            dim: 4,
        },
    };
    let reasoner =
        PromptReasoner::new(|_prompt: String| async { Ok(r#"{"ok": true}"#.to_string()) });
    let policy = AutoPolicy;
    let lens = MockLens;
    let workflows = MockWorkflows;
    let router = MockRouter {
        identity: RouterIdentity {
            provider_id: "mock-host".to_string(),
            model_id: "mock-route".to_string(),
            model_version: "v1".to_string(),
            contract_digest: mindcore_spi::CONTRACT_DIGEST.to_string(),
        },
    };

    let embedder_dyn: &dyn Embedder = &embedder;
    let reasoner_dyn: &dyn Reasoner = &reasoner;
    let policy_dyn: &dyn PolicyHook = &policy;
    let lens_dyn: &dyn DomainLens = &lens;
    let router_dyn: &dyn ActiveRecallRouter = &router;
    let workflows_dyn: &dyn MindWorkflows = &workflows;
    let _ = (
        embedder_dyn,
        reasoner_dyn,
        policy_dyn,
        lens_dyn,
        router_dyn,
        workflows_dyn,
    );

    let _caps = MindCapabilities {
        services: bare_services(),
        router: Some(router_dyn),
        embedder: Some(embedder_dyn),
        reasoner: Some(reasoner_dyn),
        policy_hook: Some(policy_dyn),
    };
}

#[test]
fn embedding_identity_compares_all_four_fields() {
    let embedder = MockEmbedder {
        identity: EmbeddingIdentity {
            provider_id: "mock-host".to_string(),
            model_id: "mock-embed".to_string(),
            model_version: "v1".to_string(),
            dim: 3,
        },
    };
    let baseline = embedder.identity().expect("serving identity").clone();
    for variant in [
        EmbeddingIdentity {
            provider_id: "other".to_string(),
            ..baseline.clone()
        },
        EmbeddingIdentity {
            model_id: "other".to_string(),
            ..baseline.clone()
        },
        EmbeddingIdentity {
            model_version: "v2".to_string(),
            ..baseline.clone()
        },
        EmbeddingIdentity {
            dim: 8,
            ..baseline.clone()
        },
    ] {
        assert_ne!(Some(&variant), embedder.identity());
    }
}

#[tokio::test]
async fn no_embeddings_reports_unavailable() {
    let embedder = NoEmbeddings;
    assert!(embedder.identity().is_none());
    assert_eq!(
        embedder.embed_batch(&["text".to_string()]).await,
        Err(SpiError::EmbeddingsUnavailable)
    );
}

#[test]
fn mind_capabilities_default_to_empty() {
    let caps = bare_caps();
    assert!(caps.embedder.is_none());
    assert!(caps.reasoner.is_none());
    assert!(caps.policy_hook.is_none());
}

#[tokio::test]
async fn default_policy_holds_every_draft_for_human_review() {
    let policy = DefaultPolicy;
    let candidate = pending_candidate();
    let record = belief_record();

    for proposed in [
        decision(json!({ "action": "promote" })),
        decision(json!({
            "action": "fragment",
            "fragments": [
                { "kind": "note", "content": { "text": "first fragment" } },
                { "kind": "note", "content": { "text": "second fragment" } }
            ]
        })),
        decision(json!({ "action": "drop", "rationale": "not worth keeping" })),
    ] {
        let verdict = policy
            .evaluate_settlement(SettlementDraft::CandidateReview {
                candidate: &candidate,
                proposed: &proposed,
            })
            .await
            .expect("candidate review evaluates");
        match verdict {
            PolicyDecision::RequireHumanReview { .. } => {}
            other => panic!("DefaultPolicy must hold the draft, got {other:?}"),
        }
    }

    let verdict = policy
        .evaluate_settlement(SettlementDraft::Cognition { proposed: &record })
        .await
        .expect("cognition review evaluates");
    match verdict {
        PolicyDecision::RequireHumanReview { .. } => {}
        other => panic!("DefaultPolicy must hold the draft, got {other:?}"),
    }
}

#[tokio::test]
async fn prompt_reasoner_wraps_full_text_in_the_wire_envelope() {
    let captured = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&captured);
    let reasoner = PromptReasoner::new(move |prompt: String| {
        let sink = Arc::clone(&sink);
        async move {
            sink.lock().expect("prompt sink").push(prompt);
            Ok(r#"{"verdict": "settle"}"#.to_string())
        }
    });
    let schema = json!({ "type": "object", "required": ["verdict"] });
    let verdict = reasoner
        .reason_structured(reason_request(&schema))
        .await
        .expect("valid JSON parses");
    assert_eq!(verdict, json!({ "verdict": "settle" }));

    let prompts = captured.lock().expect("prompt sink");
    assert_eq!(prompts.len(), 1, "the bridge calls the executor once");
    let body = prompts[0]
        .strip_prefix("fixed skeleton\n\n```json\n")
        .and_then(|rest| rest.strip_suffix("\n```"))
        .expect("prompt is the system prompt plus one fenced JSON block");
    let envelope: Value = serde_json::from_str(body).expect("envelope is JSON");
    assert_eq!(envelope["task_kind"], json!("absorb"));
    assert_eq!(envelope["user_payload"], json!("{}"));
    assert_eq!(envelope["output_schema"], schema);
    assert_eq!(envelope.as_object().expect("object").len(), 3);
}

#[tokio::test]
async fn prompt_reasoner_rejects_malformed_full_text() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let reasoner = PromptReasoner::new(move |_prompt: String| {
        let counter = Arc::clone(&counter);
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(r#"the verdict is {"verdict": "settle"}, trust me"#.to_string())
        }
    });
    let schema = json!({ "type": "object" });
    match reasoner.reason_structured(reason_request(&schema)).await {
        Err(SpiError::InvalidReasonerOutput(_)) => {}
        other => panic!("expected InvalidReasonerOutput, got {other:?}"),
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1, "exactly one prompt call");
}

#[tokio::test]
async fn prompt_reasoner_propagates_transport_refusals() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let reasoner = PromptReasoner::new(move |_prompt: String| {
        let counter = Arc::clone(&counter);
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Err(SpiError::ReasonerFailed(
                "prompt executor refused".to_string(),
            ))
        }
    });
    let schema = json!({ "type": "object" });
    match reasoner.reason_structured(reason_request(&schema)).await {
        Err(SpiError::ReasonerFailed(message)) => {
            assert_eq!(message, "prompt executor refused");
        }
        other => panic!("expected ReasonerFailed, got {other:?}"),
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1, "exactly one prompt call");
}

#[derive(Default)]
struct MemoryKnowledgeEntries {
    entries: Mutex<HashMap<String, KnowledgeEntry>>,
}

#[async_trait]
impl KnowledgeEntryPort for MemoryKnowledgeEntries {
    async fn get_knowledge_entry(&self, entry_id: &str) -> SpokeResult<KnowledgeEntry> {
        match self.entries.lock().expect("entries lock").get(entry_id) {
            Some(entry) => SpokeResult::Ok(entry.clone()),
            None => spoke_reject(
                SpokeRejectCode::KnowledgeEntryNotFound,
                "knowledge entry not found",
                None,
            ),
        }
    }

    async fn put_knowledge_entry(
        &self,
        mut entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        let mut entries = self.entries.lock().expect("entries lock");
        let current = entries
            .get(&entry.entry_id)
            .and_then(|stored| stored.revision);
        let next = match expected_base_revision {
            None if current.is_none() => 1,
            None => {
                return spoke_reject(
                    SpokeRejectCode::KnowledgeEntryAlreadyExists,
                    format!("knowledge entry {} already exists", entry.entry_id),
                    None,
                )
            }
            Some(expected) if current == Some(expected) => expected + 1,
            Some(_) => {
                return spoke_reject(
                    SpokeRejectCode::StoredRevisionStale,
                    "stored revision is stale",
                    None,
                )
            }
        };
        entry.revision = Some(next);
        entries.insert(entry.entry_id.clone(), entry.clone());
        SpokeResult::Ok(entry)
    }
}

/// The adoption seam: the mock destination creates the copy on its internal write, never the
/// public Fact put gate.
#[async_trait::async_trait]
impl AdoptionWritePort for MemoryKnowledgeEntries {
    async fn write_adopted_entry(&self, entry: KnowledgeEntry) -> SpokeResult<KnowledgeEntry> {
        self.put_knowledge_entry(entry, None).await
    }
}

fn shared_entry(entry_id: &str) -> KnowledgeEntry {
    serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": "location",
        "canonical_name": format!("{entry_id} name"),
        "status": "confirmed",
        "body": { "summary": "the north gate is shut after dusk" },
        "extensions": {},
        "modules": {
            "cognition": { "records": [], "world_facts": [], "extensions": {} },
            "glossary": { "term": "gate" }
        }
    }))
    .expect("knowledge entry fixture parses")
}

fn module_key(name: &str) -> spoke_schemas::knowledge_entry::KnowledgeEntryModulesKey {
    spoke_schemas::knowledge_entry::KnowledgeEntryModulesKey::try_from(name)
        .expect("valid module key")
}

#[tokio::test]
async fn adoption_over_a_port_double_creates_once_and_refuses_an_absent_source() {
    let src = MemoryKnowledgeEntries::default();
    let dst = MemoryKnowledgeEntries::default();
    let entry_id = "ke_shared_gate";
    let destination_id = "ke_my_gate";
    let source = match src.put_knowledge_entry(shared_entry(entry_id), None).await {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) => panic!("seed refused: {reject:?}"),
    };

    let created =
        match adopt_knowledge_entry(&src, &dst, SOURCE_SCOPE, entry_id, destination_id, 1).await {
            SpokeResult::Ok(AdoptionOutcome::Created(created)) => created,
            other => panic!("the first adoption must create, got {other:?}"),
        };
    assert_eq!(
        created.entry_id, destination_id,
        "the copy takes the destination id"
    );
    assert_eq!(created.revision, Some(1));
    let anchor = serde_json::to_value(created.adoption_anchor.as_ref().expect("anchor"))
        .expect("anchor serializes");
    assert_eq!(anchor["source_scope_id"], json!(SOURCE_SCOPE));
    assert_eq!(anchor["source_entry_id"], json!(entry_id));
    assert_eq!(anchor["source_revision"], json!(1));
    assert!(
        created.source_anchor.is_none(),
        "the copy carries no ordinary provenance pointer"
    );
    assert!(
        !created.modules.contains_key(&module_key("cognition")),
        "the copy drops the cognition module instead of keeping an emptied envelope"
    );
    assert!(
        created.modules.contains_key(&module_key("glossary")),
        "every other module survives"
    );
    assert_eq!(
        mindcore_base::knowledge::adoption_anchor_parts(&created),
        Some((SOURCE_SCOPE, entry_id, 1)),
        "every created anchor round-trips through the shared parser"
    );

    let repeat =
        match adopt_knowledge_entry(&src, &dst, SOURCE_SCOPE, entry_id, destination_id, 1).await {
            SpokeResult::Ok(AdoptionOutcome::AlreadyPresent(existing)) => existing,
            other => panic!("a repeat must return the existing copy, got {other:?}"),
        };
    assert_eq!(
        serde_json::to_value(&repeat).expect("copy serializes"),
        serde_json::to_value(&created).expect("copy serializes")
    );

    let source_after = match src.get_knowledge_entry(entry_id).await {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) => panic!("source read refused: {reject:?}"),
    };
    assert_eq!(source_after.revision, source.revision);
    assert!(source_after.source_anchor.is_none());

    match adopt_knowledge_entry(&src, &dst, SOURCE_SCOPE, "ke_absent", "ke_absent", 1).await {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::NotFound);
            assert_eq!(reject.message, "source knowledge entry not found");
            assert!(reject.details.is_none());
        }
        other => panic!("an absent source must be refused, got {other:?}"),
    }
}

#[tokio::test]
async fn adoption_refuses_an_entry_id_or_revision_no_anchor_can_name() {
    let src = MemoryKnowledgeEntries::default();
    let dst = MemoryKnowledgeEntries::default();

    let empty_source = match src.put_knowledge_entry(shared_entry(""), None).await {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) => panic!("seed refused: {reject:?}"),
    };
    assert_eq!(empty_source.revision, Some(1));
    match adopt_knowledge_entry(&src, &dst, SOURCE_SCOPE, "", "", 1).await {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
            assert_eq!(
                reject.message,
                "an adoption anchors a non-empty scope id and entry id at a positive source revision"
            );
        }
        other => panic!("an empty entry id must be refused, got {other:?}"),
    }
    match adopt_knowledge_entry(&src, &dst, "", "ke_shared_gate", "ke_shared_gate", 1).await {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
            assert_eq!(
                reject.message,
                "an adoption anchors a non-empty scope id and entry id at a positive source revision"
            );
        }
        other => panic!("an empty source scope id must be refused, got {other:?}"),
    }

    let entry_id = "ke_shared_gate";
    match src.put_knowledge_entry(shared_entry(entry_id), None).await {
        SpokeResult::Ok(entry) => assert_eq!(entry.revision, Some(1)),
        SpokeResult::Reject(reject) => panic!("seed refused: {reject:?}"),
    }
    match adopt_knowledge_entry(&src, &dst, SOURCE_SCOPE, entry_id, entry_id, 0).await {
        SpokeResult::Reject(reject) => assert_eq!(reject.code, SpokeRejectCode::InvalidInput),
        other => panic!("a zero revision must be refused, got {other:?}"),
    }
    match adopt_knowledge_entry(&src, &dst, SOURCE_SCOPE, entry_id, "", 1).await {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
            assert_eq!(
                reject.message,
                "an adoption names a non-empty destination entry id"
            );
        }
        other => panic!("an empty destination id must be refused, got {other:?}"),
    }

    match adopt_knowledge_entry(&src, &dst, SOURCE_SCOPE, entry_id, entry_id, 1).await {
        SpokeResult::Ok(AdoptionOutcome::Created(created)) => assert_eq!(created.revision, Some(1)),
        other => panic!("the refusals must leave the slot empty, got {other:?}"),
    }
}

#[tokio::test]
async fn adoption_refuses_a_copy_from_another_source_revision() {
    let entry_id = "ke_shared_gate";
    let destination_id = "ke_personal_gate";

    let src = MemoryKnowledgeEntries::default();
    let dst = MemoryKnowledgeEntries::default();
    let first = match src.put_knowledge_entry(shared_entry(entry_id), None).await {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) => panic!("seed refused: {reject:?}"),
    };
    match adopt_knowledge_entry(&src, &dst, SOURCE_SCOPE, entry_id, destination_id, 1).await {
        SpokeResult::Ok(AdoptionOutcome::Created(copy)) => {
            assert_eq!(copy.entry_id, destination_id);
            assert_eq!(
                mindcore_base::knowledge::adoption_anchor_parts(&copy),
                Some((SOURCE_SCOPE, entry_id, 1))
            );
        }
        other => panic!("the first adoption must create, got {other:?}"),
    }
    match src.put_knowledge_entry(first, Some(1)).await {
        SpokeResult::Ok(advanced) => assert_eq!(advanced.revision, Some(2)),
        SpokeResult::Reject(reject) => panic!("advance refused: {reject:?}"),
    }
    match adopt_knowledge_entry(&src, &dst, SOURCE_SCOPE, entry_id, destination_id, 2).await {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::RevisionConflict);
            assert_eq!(
                reject.message,
                format!("adopted copy of {entry_id} carries source revision 1")
            );
            assert_eq!(
                reject
                    .details
                    .as_ref()
                    .and_then(|details| details.get("adopted_revision"))
                    .and_then(Value::as_u64),
                Some(1),
                "the refusal carries the revision the copy was adopted at"
            );
        }
        other => panic!("a newer request must not be answered by an older copy, got {other:?}"),
    }

    let src = MemoryKnowledgeEntries::default();
    let dst = MemoryKnowledgeEntries::default();
    let first = match src.put_knowledge_entry(shared_entry(entry_id), None).await {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) => panic!("seed refused: {reject:?}"),
    };
    let second = match src.put_knowledge_entry(first, Some(1)).await {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) => panic!("advance refused: {reject:?}"),
    };
    match adopt_knowledge_entry(&src, &dst, SOURCE_SCOPE, entry_id, destination_id, 2).await {
        SpokeResult::Ok(AdoptionOutcome::Created(copy)) => assert_eq!(
            mindcore_base::knowledge::adoption_anchor_parts(&copy),
            Some((SOURCE_SCOPE, entry_id, 2))
        ),
        other => panic!("the adoption at revision 2 must create, got {other:?}"),
    }
    match src.put_knowledge_entry(second, Some(2)).await {
        SpokeResult::Ok(advanced) => assert_eq!(advanced.revision, Some(3)),
        SpokeResult::Reject(reject) => panic!("advance refused: {reject:?}"),
    }
    match adopt_knowledge_entry(&src, &dst, SOURCE_SCOPE, entry_id, destination_id, 3).await {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::RevisionConflict);
            assert_eq!(
                reject.message,
                format!("adopted copy of {entry_id} carries source revision 2")
            );
            assert_eq!(
                reject
                    .details
                    .as_ref()
                    .and_then(|details| details.get("adopted_revision"))
                    .and_then(Value::as_u64),
                Some(2),
                "the refusal carries the revision the copy was adopted at"
            );
        }
        other => panic!("a newer request must not be answered by an older copy, got {other:?}"),
    }
}
