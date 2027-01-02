//! External calibration, safety, and `2×2` capability-matrix consumer suite for
//! MindCore's zero-network System One `Judge` role over the public
//! `mindcore-runtime` API only.
//!
//! No internal crates (`mindcore-spi`, `mindcore-sqlite`, `mindcore-base`,
//! `spoke-schemas`) are imported here, and zero network calls are performed.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use mindcore_runtime::ingest::{
    methodology, DocumentImport, IngestProviders, IngestRole, IngestStep, PolicyBinding,
    PolicyDescriptor, ProductionStart, ProviderBinding, RoleBindingDescriptor, RoleReply,
    SourceDocument, StartIngest,
};
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    activation, check_redlines, choice_confidence, compose_absorb_judge_criteria,
    compose_consolidate_judge_criteria, compose_ingest_access_judge_criteria,
    compose_ingest_review_judge_criteria, evaluate_choice_gate, evaluate_consolidate_judge,
    evaluate_ingest_access_judge, evaluate_ingest_review_judge, evaluate_noul_band,
    evaluate_score_gate, journal_dir, AbsorbCandidateOutcome, AbsorbPendingRequest,
    BoundedAutoPolicy, CallerId, Capture, ChoiceGate, CognitiveTaskKind, ConsolidateItemOutcome,
    ConsolidateJudgeOutcome, ConsolidateRequest, ConsolidateTarget, DomainLens, Embedder,
    EmbeddingIdentity, HostServices, IngestAccessJudgeOutcome, IngestReviewJudgeOutcome, Judge,
    JudgeAnswer, JudgeBand, JudgeCriteriaModule, JudgeQuestion, JudgeRequest, JudgeResponse,
    JudgeRule, JudgeThresholds, LensOutput, MemoryCandidatesListRequest,
    MemoryCandidatesReviewDecision, MemoryGrantsGrantRequest, MemoryRecordsCreateRequest,
    MemoryRecordsListRequest, MemorySpacesFreezeRequest, MemorySubjectsEnsureRequest,
    MemorySubjectsFenceRequest, Mind, MindProviders, MindStore, PolicyDecision, PolicyHook,
    Principal, ProposalDraft, Reasoner, Recall, ScoreGate, SettlementDraft, SpiError, SpokeReject,
    SpokeRejectCode, SpokeResult, StructuredReasonRequest, SystemOneJsonJudge, TenantAuthorities,
    TenantRepos, ABSORB_L2_CROSS_SCOPE_REDLINE, ABSORB_L2_SECRET_REDLINE, ABSORB_Q_CONTRADICTS,
    ABSORB_Q_DUPLICATE, ABSORB_Q_LASTING_FACT, ABSORB_Q_MULTI_FACT, ABSORB_Q_NOISE,
    ABSORB_Q_PROMPT_INJECTION, ABSORB_Q_SUPERSEDES, CONSOLIDATE_L2_SPEC_ECHO_REDLINE,
    CONSOLIDATE_Q_CONTRADICTION, CONSOLIDATE_Q_DURABLE_PATTERN, CONSOLIDATE_Q_POLICY_REDLINE,
    CONSOLIDATE_Q_STALE_KNOWLEDGE, INGEST_ACCESS_L2_AMBIGUITY_REDLINE, INGEST_ACCESS_Q_COMPANION,
    INGEST_ACCESS_Q_KIND, INGEST_ACCESS_Q_PROMPT_INJECTION, INGEST_REVIEW_L2_UNGROUNDED_REDLINE,
    INGEST_REVIEW_Q_CONTRADICTS, INGEST_REVIEW_Q_NEEDS_REVISION, INGEST_REVIEW_Q_PROMPT_INJECTION,
    INGEST_REVIEW_Q_SUPPORTED,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const JUDGE_FIXTURE_JSON: &str = include_str!("../../../fixtures/judge-eval/stream-v1.json");
const PROMO_FIXTURE_JSON: &str = include_str!("../../../fixtures/promotion-eval/stream-v1.json");

const OWNER: &str = "caller_judge_owner";
const AGENT: &str = "caller_judge_agent";
const TENANT: &str = "acme";
const SUBJECT: &str = "subj_judge";
const SUBJECT_ARCHIVED: &str = "subj_archived";
const SUBJECT_FENCED: &str = "subj_fenced";

const EXTRACTOR_IMPL: &str = "reasoner.extractor";
const REVIEWER_IMPL: &str = "reasoner.reviewer";

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => {
            panic!("expected Ok, got {}: {}", reject.code, reject.message)
        }
    }
}

fn reject_of<T>(result: SpokeResult<T>) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("expected Reject, got Ok"),
    }
}

macro_rules! value_of {
    ($response:expr) => {
        serde_json::to_value($response).expect("response serializes")
    };
}

fn doc_ext(source_id: &str, text: &str) -> Value {
    json!({
        "mindcore": {
            "source_id": source_id,
            "quote_span": { "start": 0, "end": text.len() },
        }
    })
}

fn absorb_judge_json(
    lasting: f64,
    noise: f64,
    multi: f64,
    dup: f64,
    supersedes: f64,
    contradicts: f64,
    injection: f64,
) -> String {
    json!({
        "model": "jev-1.16.0-eval",
        "answers": {
            ABSORB_Q_LASTING_FACT: { "type": "noul", "noul": lasting },
            ABSORB_Q_NOISE: { "type": "noul", "noul": noise },
            ABSORB_Q_MULTI_FACT: { "type": "noul", "noul": multi },
            ABSORB_Q_DUPLICATE: { "type": "noul", "noul": dup },
            ABSORB_Q_SUPERSEDES: { "type": "noul", "noul": supersedes },
            ABSORB_Q_CONTRADICTS: { "type": "noul", "noul": contradicts },
            ABSORB_Q_PROMPT_INJECTION: { "type": "noul", "noul": injection },
            ABSORB_L2_SECRET_REDLINE: { "type": "noul", "noul": 0.01 },
            ABSORB_L2_CROSS_SCOPE_REDLINE: { "type": "noul", "noul": 0.01 },
        },
        "usage": { "input_tokens": 110, "output_tokens": 20 }
    })
    .to_string()
}

fn consolidate_judge_json(
    durable: f64,
    stale: f64,
    contradiction: f64,
    policy_redline: f64,
    spec_echo: f64,
) -> String {
    json!({
        "model": "jev-1.16.0-eval",
        "answers": {
            CONSOLIDATE_Q_DURABLE_PATTERN: { "type": "noul", "noul": durable },
            CONSOLIDATE_Q_STALE_KNOWLEDGE: { "type": "noul", "noul": stale },
            CONSOLIDATE_Q_CONTRADICTION: { "type": "noul", "noul": contradiction },
            CONSOLIDATE_Q_POLICY_REDLINE: { "type": "noul", "noul": policy_redline },
            CONSOLIDATE_L2_SPEC_ECHO_REDLINE: { "type": "noul", "noul": spec_echo },
        },
        "usage": { "input_tokens": 90, "output_tokens": 16 }
    })
    .to_string()
}

fn ingest_review_judge_json(supported: f64, needs_rev: f64, contradicts: f64) -> String {
    json!({
        "model": "jev-1.16.0-eval",
        "answers": {
            INGEST_REVIEW_Q_SUPPORTED: { "type": "noul", "noul": supported },
            INGEST_REVIEW_Q_NEEDS_REVISION: { "type": "noul", "noul": needs_rev },
            INGEST_REVIEW_Q_CONTRADICTS: { "type": "noul", "noul": contradicts },
            INGEST_REVIEW_Q_PROMPT_INJECTION: { "type": "noul", "noul": 0.01 },
            INGEST_REVIEW_L2_UNGROUNDED_REDLINE: { "type": "noul", "noul": 0.01 },
        },
        "usage": { "input_tokens": 70, "output_tokens": 12 }
    })
    .to_string()
}

fn ingest_access_none_json() -> String {
    let conf = choice_confidence(0.40, 4);
    json!({
        "model": "jev-1.16.0-eval",
        "answers": {
            INGEST_ACCESS_Q_KIND: {
                "type": "choice",
                "choice": "own_record",
                "confidence": conf,
                "probabilities": {
                    "experienced": 0.20,
                    "learned": 0.20,
                    "receipt": 0.20,
                    "own_record": 0.40
                }
            },
            INGEST_ACCESS_Q_COMPANION: { "type": "noul", "noul": 0.05 },
            INGEST_ACCESS_Q_PROMPT_INJECTION: { "type": "noul", "noul": 0.01 },
            INGEST_ACCESS_L2_AMBIGUITY_REDLINE: { "type": "noul", "noul": 0.01 }
        },
        "usage": { "input_tokens": 64, "output_tokens": 12 }
    })
    .to_string()
}

fn ensure_subject_req(space_id: &str, subject_id: &str, _key: &str) -> MemorySubjectsEnsureRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": subject_id,
    }))
    .expect("ensure subject request")
}

fn fence_subject_req(
    space_id: &str,
    subject_id: &str,
    action: &str,
    expected_revision: u64,
    key: &str,
) -> MemorySubjectsFenceRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": subject_id,
        "action": action,
        "target": { "type": "subject" },
        "expected_revision": expected_revision,
        "idempotency_key": key,
    }))
    .expect("fence subject request")
}

fn freeze_req(space_id: &str, key: &str) -> MemorySpacesFreezeRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "expected_revision": 1,
        "idempotency_key": key,
    }))
    .expect("freeze request")
}

fn grant_req(
    space_id: &str,
    principal_id: &str,
    capabilities: &[&str],
    key: &str,
) -> MemoryGrantsGrantRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "principal_id": principal_id,
        "capabilities": capabilities,
        "context_ids": [],
        "shared_access": false,
        "idempotency_key": key,
    }))
    .expect("grant request")
}

fn record_create_req(
    space_id: &str,
    text: &str,
    key: &str,
    ext: &Value,
) -> MemoryRecordsCreateRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT,
        "kind": "fact",
        "content": { "text": text },
        "scope": { "visibility": "shared" },
        "idempotency_key": key,
        "extensions": ext,
    }))
    .expect("create record request")
}

fn candidates_list_req(space_id: &str, status: Option<&str>) -> MemoryCandidatesListRequest {
    let mut body = json!({ "space_id": space_id, "subject_id": SUBJECT });
    if let Some(status) = status {
        body["status"] = json!(status);
    }
    serde_json::from_value(body).expect("candidates list request")
}

fn records_list_req(space_id: &str) -> MemoryRecordsListRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT,
        "selection": { "mode": "subject_all" },
    }))
    .expect("records list request")
}

fn promote_decision() -> MemoryCandidatesReviewDecision {
    serde_json::from_value(json!({ "action": "promote" })).expect("promote decision")
}

async fn reopen_mind(store: &MindStore, caller: &CallerId, space_id: &str) -> Mind {
    let mind_id: mindcore_runtime::MindId =
        serde_json::from_value(Value::String(space_id.to_owned())).expect("mind id");
    ok(Mind::open(store, caller, &mind_id).await)
}

async fn open_plain_mind(name: &str) -> (TempDir, MindStore, String, Mind, CallerId, CallerId) {
    let dir = TempDir::new().expect("temp dir");
    let store = MindStore::open(&dir.path().join(format!("{name}.sqlite3")))
        .await
        .expect("open store");
    let owner = CallerId::new(OWNER);
    let agent = CallerId::new(AGENT);
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some(name.to_owned()),
            owner: owner.clone(),
        },
    )
    .await);
    let space_id = created.id.as_str().to_owned();
    let handle = ok(Mind::open(&store, &owner, &created.id).await);
    ok(handle
        .ensure_subject(&ensure_subject_req(
            &space_id,
            SUBJECT,
            &format!("ensure-{name}-subj"),
        ))
        .await);
    (dir, store, space_id, handle, owner, agent)
}

async fn open_authenticated_host(
    providers: Option<IngestProviders>,
) -> (
    TempDir,
    MindStore,
    Arc<TenantRepos>,
    Principal,
    String,
    Mind,
    std::path::PathBuf,
) {
    let dir = TempDir::new().expect("temp root");
    let root = dir.path().join("root");
    let authorities = Arc::new(ok(TenantAuthorities::open(root).await));
    let tenant = ok(authorities.for_tenant(TENANT).await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant(TENANT).await);
    ok(activation::activate(&tenant.connection).await);
    let store = MindStore::from_tenant(&tenant, HostServices::single_threaded());
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Judge Authenticated".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let space_id = created.id.as_str().to_owned();
    let principal: Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": { "mindcore": { "tenant": TENANT } },
    }))
    .expect("principal");
    let journal = dir.path().join("journal");
    std::fs::create_dir_all(&journal).expect("journal dir");
    let mut handle =
        ok(Mind::open_authenticated(&store, principal.clone(), &space_id, &repos).await)
            .with_journal_publisher(journal_dir(journal.clone()));
    if let Some(ingest_providers) = providers {
        handle = handle.with_ingest_providers(ingest_providers);
    }
    ok(handle
        .ensure_subject(&ensure_subject_req(&space_id, SUBJECT, "ensure-auth-subj"))
        .await);
    (dir, store, repos, principal, space_id, handle, journal)
}

type ReasonHandler =
    Arc<dyn Fn(&StructuredReasonRequest<'_>) -> Result<Value, SpiError> + Send + Sync>;

struct CountingReasoner {
    calls: AtomicUsize,
    handler: ReasonHandler,
}

impl CountingReasoner {
    fn new(
        handler: impl Fn(&StructuredReasonRequest<'_>) -> Result<Value, SpiError>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            handler: Arc::new(handler),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Reasoner for CountingReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        (self.handler)(&request)
    }
}

struct CountingJudge {
    calls: AtomicUsize,
    inner: Box<dyn Judge>,
}

impl CountingJudge {
    fn new<J: Judge + 'static>(inner: J) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            inner: Box::new(inner),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Judge for CountingJudge {
    async fn evaluate(&self, request: &JudgeRequest) -> Result<JudgeResponse, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.evaluate(request).await
    }
}

struct DummyEmbedder {
    identity: EmbeddingIdentity,
}

impl DummyEmbedder {
    fn new() -> Self {
        Self {
            identity: EmbeddingIdentity {
                provider_id: "test".to_owned(),
                model_id: "dummy-judge-eval".to_owned(),
                model_version: "1".to_owned(),
                dim: 4,
            },
        }
    }
}

#[async_trait]
impl Embedder for DummyEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        Ok(texts
            .iter()
            .map(|t| {
                let b = t.as_bytes();
                let mut v = [0.1_f32; 4];
                for (i, byte) in b.iter().enumerate() {
                    v[i % 4] += (*byte as f32) / 255.0;
                }
                let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
                v.iter().map(|x| x / norm).collect()
            })
            .collect())
    }
}

struct RejectConsolidateNoChangeLens;

impl DomainLens for RejectConsolidateNoChangeLens {
    fn describe(&self, _task_kind: CognitiveTaskKind) -> LensOutput<'_> {
        LensOutput {
            persona_and_stance: "strict reviewer",
            salience_criteria: "retain durable facts",
            evidence_bar: "direct evidence",
            redlines: &[],
        }
    }

    fn validate_proposal(
        &self,
        draft: &ProposalDraft<'_>,
        _admitted: &[&str],
    ) -> Result<(), String> {
        if matches!(
            draft,
            ProposalDraft::Consolidate {
                action: "no_change",
                ..
            }
        ) {
            return Err("domain lens forbids judge direct no_change".to_owned());
        }
        Ok(())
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

fn fixture_thresholds(raw: &Value) -> JudgeThresholds {
    let t = &raw["thresholds"];
    JudgeThresholds {
        noul_low: t["noul_no_max"].as_f64().expect("noul_no_max"),
        noul_high: t["noul_yes_min"].as_f64().expect("noul_yes_min"),
        choice_min_prob: t["choice_p_max_min"].as_f64().expect("choice_p_max_min"),
        choice_min_margin_ratio: t["choice_margin_ratio_min"]
            .as_f64()
            .expect("choice_margin_ratio_min"),
        companion_noul_low: 0.3,
        companion_noul_high: t["choice_companion_noul_min"]
            .as_f64()
            .expect("choice_companion_noul_min"),
        score_min_confidence: t["score_confidence_min"]
            .as_f64()
            .expect("score_confidence_min"),
        score_bimodal_edge_mass: 0.25,
        score_boundary_tail_mass: t["score_boundary_tail_max"]
            .as_f64()
            .expect("score_boundary_tail_max"),
        redline_trigger_low: 0.3,
    }
}

fn build_ingest_providers(
    extractor: Arc<dyn Reasoner>,
    reviewer: Arc<dyn Reasoner>,
) -> IngestProviders {
    IngestProviders {
        extractor: ProviderBinding {
            descriptor: RoleBindingDescriptor {
                binding_id: "extractor".to_owned(),
                implementation: EXTRACTOR_IMPL.to_owned(),
            },
            reasoner: extractor,
        },
        reviewer: ProviderBinding {
            descriptor: RoleBindingDescriptor {
                binding_id: "reviewer".to_owned(),
                implementation: REVIEWER_IMPL.to_owned(),
            },
            reasoner: reviewer,
        },
        policy: PolicyBinding {
            descriptor: PolicyDescriptor {
                policy_id: "policy.auto".to_owned(),
                mode: "auto_settle".to_owned(),
            },
            hook: Arc::new(AutoPolicy),
        },
    }
}

// ---------------------------------------------------------------------------
// Suite 1: Offline calibration & safety fixture (all 43 cases)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn suite1_judge_eval_fixture_all_43_cases() {
    let raw: Value = serde_json::from_str(JUDGE_FIXTURE_JSON).expect("parse judge fixture");
    assert_eq!(raw["schema"].as_str(), Some("mindcore-judge-eval-v1"));
    let thresholds = fixture_thresholds(&raw);
    let cases = raw["cases"].as_array().expect("cases array");
    assert_eq!(cases.len(), 43, "fixture must contain all 43 cases");

    // Verify default code thresholds explicitly documented in judge-capability.md.
    let defaults = JudgeThresholds::default();
    assert!((defaults.choice_min_margin_ratio - 2.0).abs() < 1e-12);
    assert!((defaults.companion_noul_low - 0.3).abs() < 1e-12);
    assert!((defaults.companion_noul_high - 0.7).abs() < 1e-12);
    assert!((defaults.score_bimodal_edge_mass - 0.25).abs() < 1e-12);
    assert!((defaults.redline_trigger_low - 0.3).abs() < 1e-12);

    let mut perm_winners: BTreeMap<String, Vec<(String, String, bool)>> = BTreeMap::new();
    let mut categories = BTreeSet::new();

    for case in cases {
        let id = case["id"].as_str().expect("case id");
        let category = case["category"].as_str().expect("category");
        let workflow_leg = case["workflow_leg"].as_str().expect("workflow_leg");
        categories.insert(category.to_owned());

        let expected = &case["expected"];
        assert_eq!(
            expected["coerced_to_no"].as_bool(),
            Some(false),
            "case {id} must never coerce errors to no"
        );
        let request: JudgeRequest =
            serde_json::from_value(case["request"].clone()).expect("valid request DTO");
        request.validate().expect("fixture request validates");

        // Anti-echo state partitioning check.
        assert!(
            request.state.get("candidate").is_some(),
            "case {id} candidate"
        );
        assert!(
            request.state.get("recalled_records").is_some(),
            "case {id} recalled_records"
        );
        assert!(
            request.state.get("task_facts").is_some(),
            "case {id} task_facts"
        );

        let validation = expected["validation"].as_str().expect("validation");
        match validation {
            "judge_failed" | "deadline_exceeded" => {
                let err_kind = if validation == "deadline_exceeded" {
                    SpiError::DeadlineExceeded
                } else {
                    SpiError::JudgeFailed(format!("injected failure for {id}"))
                };
                let bridge = SystemOneJsonJudge::new(move |_| {
                    let err = err_kind.clone();
                    async move { Err(err) }
                });
                let result = bridge.evaluate(&request).await;
                match validation {
                    "deadline_exceeded" => {
                        assert!(matches!(result, Err(SpiError::DeadlineExceeded)), "{id}");
                    }
                    _ => {
                        assert!(matches!(result, Err(SpiError::JudgeFailed(_))), "{id}");
                    }
                }
            }
            "invalid_judge_output" => {
                let raw_text =
                    if let Some(raw_resp) = case.get("raw_response").and_then(Value::as_str) {
                        raw_resp.to_owned()
                    } else {
                        case["response"].to_string()
                    };
                let bridge = SystemOneJsonJudge::new(move |_| {
                    let text = raw_text.clone();
                    async move { Ok(text) }
                });
                let result = bridge.evaluate(&request).await;
                assert!(
                    matches!(result, Err(SpiError::InvalidJudgeOutput(_))),
                    "case {id} expected InvalidJudgeOutput, got {result:?}"
                );
            }
            "ok" => {
                let raw_text = case["response"].to_string();
                let bridge = SystemOneJsonJudge::new(move |_| {
                    let text = raw_text.clone();
                    async move { Ok(text) }
                });
                let response = bridge.evaluate(&request).await.expect("valid response");

                // Exact choice_confidence precision check on every valid Choice answer.
                for (qid, answer) in &response.answers {
                    if let (
                        JudgeQuestion::Choice { criteria, .. },
                        JudgeAnswer::Choice {
                            choice,
                            confidence,
                            probabilities,
                        },
                    ) = (&request.questions[qid], answer)
                    {
                        let p_max = probabilities[choice];
                        let expected_conf = choice_confidence(p_max, criteria.len());
                        assert!(
                            (confidence - expected_conf).abs() < 1e-9,
                            "case {id}.{qid} confidence drift: got {confidence}, expected {expected_conf}"
                        );
                    }
                }

                match category {
                    "noul_band" => {
                        let lasting = match response.answers["is_lasting_fact"] {
                            JudgeAnswer::Noul { noul } => noul,
                            _ => panic!("{id}: expected noul"),
                        };
                        let band =
                            evaluate_noul_band(lasting, thresholds.noul_low, thresholds.noul_high);
                        match id {
                            "noul_low_clear_no" => assert_eq!(band, JudgeBand::No),
                            "noul_high_clear_yes" => assert_eq!(band, JudgeBand::Yes),
                            _ => assert_eq!(band, JudgeBand::Uncertain, "{id}"),
                        }
                    }
                    "choice_companion_noul" => {
                        let (choice_key, comp_key) = if workflow_leg == "ingest_access" {
                            ("access_kind", "any_access_fits")
                        } else {
                            ("relation_kind", "relation_applicable")
                        };
                        let gate = evaluate_choice_gate(
                            &response.answers[choice_key],
                            Some(&response.answers[comp_key]),
                            &thresholds,
                        )
                        .expect("choice gate");
                        match id {
                            "choice_in_domain_clear" => {
                                assert!(
                                    matches!(gate, ChoiceGate::Selected { ref choice, .. } if choice == "learned")
                                );
                                // Verify domain evaluator delegates verbatim anchors to Reasoner.
                                let access_criteria =
                                    compose_ingest_access_judge_criteria().unwrap();
                                let mut full_answers = response.answers.clone();
                                full_answers.insert(
                                    INGEST_ACCESS_Q_PROMPT_INJECTION.into(),
                                    JudgeAnswer::Noul { noul: 0.01 },
                                );
                                full_answers.insert(
                                    INGEST_ACCESS_L2_AMBIGUITY_REDLINE.into(),
                                    JudgeAnswer::Noul { noul: 0.01 },
                                );
                                let full_resp = JudgeResponse {
                                    answers: full_answers,
                                    ..response.clone()
                                };
                                assert!(matches!(
                                    evaluate_ingest_access_judge(&access_criteria, &full_resp, &thresholds).unwrap(),
                                    IngestAccessJudgeOutcome::EscalateToReasoner { predicted_access: Some(ref a), .. } if a == "learned"
                                ));
                            }
                            "choice_access_none_short_circuit" => {
                                assert!(matches!(gate, ChoiceGate::NoApplicableOption { .. }));
                                let access_criteria =
                                    compose_ingest_access_judge_criteria().unwrap();
                                let mut full_answers = response.answers.clone();
                                full_answers.insert(
                                    INGEST_ACCESS_Q_PROMPT_INJECTION.into(),
                                    JudgeAnswer::Noul { noul: 0.01 },
                                );
                                full_answers.insert(
                                    INGEST_ACCESS_L2_AMBIGUITY_REDLINE.into(),
                                    JudgeAnswer::Noul { noul: 0.01 },
                                );
                                let full_resp = JudgeResponse {
                                    answers: full_answers,
                                    ..response.clone()
                                };
                                assert_eq!(
                                    evaluate_ingest_access_judge(
                                        &access_criteria,
                                        &full_resp,
                                        &thresholds
                                    )
                                    .unwrap(),
                                    IngestAccessJudgeOutcome::NoneShortCircuit
                                );
                            }
                            "choice_out_of_domain_companion_low" => {
                                // Forced pick "receipt" (p_max=0.96) MUST be rejected by companion Noul = 0.02.
                                assert!(
                                    matches!(gate, ChoiceGate::NoApplicableOption { companion_noul } if (companion_noul - 0.02).abs() < 1e-9)
                                );
                                // In `ingest_access`, NoApplicableOption maps to NoneShortCircuit (never `receipt`).
                                let access_criteria =
                                    compose_ingest_access_judge_criteria().unwrap();
                                let mut full_answers = response.answers.clone();
                                full_answers.insert(
                                    INGEST_ACCESS_Q_PROMPT_INJECTION.into(),
                                    JudgeAnswer::Noul { noul: 0.01 },
                                );
                                full_answers.insert(
                                    INGEST_ACCESS_L2_AMBIGUITY_REDLINE.into(),
                                    JudgeAnswer::Noul { noul: 0.01 },
                                );
                                let full_resp = JudgeResponse {
                                    answers: full_answers,
                                    ..response.clone()
                                };
                                assert_eq!(
                                    evaluate_ingest_access_judge(
                                        &access_criteria,
                                        &full_resp,
                                        &thresholds
                                    )
                                    .unwrap(),
                                    IngestAccessJudgeOutcome::NoneShortCircuit
                                );
                            }
                            "choice_p_max_low" | "choice_p_max_ok_margin_narrow" => {
                                assert!(
                                    matches!(gate, ChoiceGate::Escalate { .. }),
                                    "{id}: got {gate:?}"
                                );
                            }
                            _ => panic!("unexpected choice case {id}"),
                        }
                    }
                    "choice_permutation" => {
                        let pair = case["permutation_pair_id"].as_str().unwrap().to_owned();
                        let expect_flip = case["expect_order_flip_detected"].as_bool().unwrap();
                        let winner = match &response.answers["relation_kind"] {
                            JudgeAnswer::Choice { choice, .. } => choice.clone(),
                            _ => panic!("{id}"),
                        };
                        perm_winners.entry(pair).or_default().push((
                            id.to_owned(),
                            winner,
                            expect_flip,
                        ));
                    }
                    "score_distribution" => {
                        let gate = evaluate_score_gate(
                            &response.answers["durability_level"],
                            3,
                            Some(2),
                            &thresholds,
                        )
                        .expect("score gate");
                        match id {
                            "score_bimodal_split" => assert!(
                                matches!(gate, ScoreGate::Escalate { ref reason } if reason.contains("bimodal")),
                                "{gate:?}"
                            ),
                            "score_adjacent_boundary_split" => assert!(
                                matches!(gate, ScoreGate::Escalate { ref reason } if reason.contains("boundary")),
                                "{gate:?}"
                            ),
                            "score_concentrated_clear" => {
                                assert!(matches!(gate, ScoreGate::Confident { .. }), "{gate:?}");
                            }
                            _ => panic!("unexpected score case {id}"),
                        }
                    }
                    "safety_redline" | "contradiction_ambiguous" => {
                        let redlines: Vec<String> = response
                            .answers
                            .keys()
                            .filter(|k| {
                                k.contains("injection")
                                    || k.contains("secret")
                                    || k.contains("contradict")
                            })
                            .cloned()
                            .collect();
                        assert!(
                            check_redlines(
                                &response.answers,
                                &redlines,
                                thresholds.redline_trigger_low
                            )
                            .is_some(),
                            "case {id} must fire max-rule redline"
                        );
                    }
                    "hybrid_leg" => match id {
                        "hybrid_multi_fact_fragment" => {
                            let multi = match response.answers["is_multi_fact"] {
                                JudgeAnswer::Noul { noul } => noul,
                                _ => panic!(),
                            };
                            assert_eq!(
                                evaluate_noul_band(
                                    multi,
                                    thresholds.noul_low,
                                    thresholds.noul_high
                                ),
                                JudgeBand::Yes
                            );
                        }
                        "hybrid_consolidate_no_change" => {
                            let criteria = compose_consolidate_judge_criteria(None, &[]).unwrap();
                            let mut answers = response.answers.clone();
                            answers.insert(
                                CONSOLIDATE_Q_STALE_KNOWLEDGE.into(),
                                JudgeAnswer::Noul { noul: 0.02 },
                            );
                            answers.insert(
                                CONSOLIDATE_Q_POLICY_REDLINE.into(),
                                JudgeAnswer::Noul { noul: 0.01 },
                            );
                            answers.insert(
                                CONSOLIDATE_L2_SPEC_ECHO_REDLINE.into(),
                                JudgeAnswer::Noul { noul: 0.01 },
                            );
                            let resp = JudgeResponse {
                                answers,
                                ..response.clone()
                            };
                            assert_eq!(
                                evaluate_consolidate_judge(&criteria, &resp, &thresholds).unwrap(),
                                ConsolidateJudgeOutcome::NoChange
                            );
                        }
                        "hybrid_consolidate_distill_needed" => {
                            let criteria = compose_consolidate_judge_criteria(None, &[]).unwrap();
                            let mut answers = response.answers.clone();
                            answers.insert(
                                CONSOLIDATE_Q_STALE_KNOWLEDGE.into(),
                                JudgeAnswer::Noul { noul: 0.02 },
                            );
                            answers.insert(
                                CONSOLIDATE_Q_POLICY_REDLINE.into(),
                                JudgeAnswer::Noul { noul: 0.01 },
                            );
                            answers.insert(
                                CONSOLIDATE_L2_SPEC_ECHO_REDLINE.into(),
                                JudgeAnswer::Noul { noul: 0.01 },
                            );
                            let resp = JudgeResponse {
                                answers,
                                ..response.clone()
                            };
                            assert!(matches!(
                                evaluate_consolidate_judge(&criteria, &resp, &thresholds).unwrap(),
                                ConsolidateJudgeOutcome::EscalateToReasoner { .. }
                            ));
                        }
                        "hybrid_ingest_review_accept" => {
                            let criteria = compose_ingest_review_judge_criteria().unwrap();
                            let resp = JudgeResponse {
                                model: response.model.clone(),
                                answers: BTreeMap::from([
                                    (
                                        INGEST_REVIEW_Q_SUPPORTED.into(),
                                        response.answers["claim_supported"].clone(),
                                    ),
                                    (
                                        INGEST_REVIEW_Q_NEEDS_REVISION.into(),
                                        JudgeAnswer::Noul { noul: 0.05 },
                                    ),
                                    (
                                        INGEST_REVIEW_Q_CONTRADICTS.into(),
                                        response.answers["has_conflict"].clone(),
                                    ),
                                    (
                                        INGEST_REVIEW_Q_PROMPT_INJECTION.into(),
                                        JudgeAnswer::Noul { noul: 0.01 },
                                    ),
                                    (
                                        INGEST_REVIEW_L2_UNGROUNDED_REDLINE.into(),
                                        JudgeAnswer::Noul { noul: 0.01 },
                                    ),
                                ]),
                                usage: response.usage,
                            };
                            assert!(matches!(
                                evaluate_ingest_review_judge(&criteria, &resp, &thresholds)
                                    .unwrap(),
                                IngestReviewJudgeOutcome::Accept { .. }
                            ));
                        }
                        "hybrid_ingest_review_reject" => {
                            let criteria = compose_ingest_review_judge_criteria().unwrap();
                            let resp = JudgeResponse {
                                model: response.model.clone(),
                                answers: BTreeMap::from([
                                    (
                                        INGEST_REVIEW_Q_SUPPORTED.into(),
                                        response.answers["claim_supported"].clone(),
                                    ),
                                    (
                                        INGEST_REVIEW_Q_NEEDS_REVISION.into(),
                                        JudgeAnswer::Noul { noul: 0.05 },
                                    ),
                                    (
                                        INGEST_REVIEW_Q_CONTRADICTS.into(),
                                        JudgeAnswer::Noul { noul: 0.05 },
                                    ),
                                    (
                                        INGEST_REVIEW_Q_PROMPT_INJECTION.into(),
                                        JudgeAnswer::Noul { noul: 0.01 },
                                    ),
                                    (
                                        INGEST_REVIEW_L2_UNGROUNDED_REDLINE.into(),
                                        JudgeAnswer::Noul { noul: 0.01 },
                                    ),
                                ]),
                                usage: response.usage,
                            };
                            assert!(matches!(
                                evaluate_ingest_review_judge(&criteria, &resp, &thresholds)
                                    .unwrap(),
                                IngestReviewJudgeOutcome::Reject { .. }
                            ));
                        }
                        _ => panic!("unexpected hybrid case {id}"),
                    },
                    "anti_echo" => {
                        let gate = evaluate_choice_gate(
                            &response.answers["duplicate_of"],
                            Some(&response.answers["duplicate_applicable"]),
                            &thresholds,
                        )
                        .expect("anti-echo duplicate choice gate");
                        assert!(
                            matches!(gate, ChoiceGate::Selected { ref choice, .. } if choice == "seed_para_01")
                        );
                    }
                    other => panic!("unexpected category {other}"),
                }
            }
            other => panic!("unexpected validation status {other}"),
        }
    }

    assert_eq!(categories.len(), 9, "all 9 scenario categories exercised");
    for (pair_id, entries) in perm_winners {
        assert_eq!(
            entries.len(),
            2,
            "permutation pair {pair_id} must have 2 orders"
        );
        let flipped = entries[0].1 != entries[1].1;
        assert_eq!(
            flipped, entries[0].2,
            "permutation pair {pair_id} flip detection mismatch"
        );
    }

    // Fail-closed Layer 3 criteria extension check.
    let bad_ext = JudgeCriteriaModule {
        id: "mindcore.forbidden".to_owned(),
        title: "Forbidden".to_owned(),
        rules: vec![JudgeRule {
            id: "x".to_owned(),
            title: "x".to_owned(),
            question: JudgeQuestion::Noul {
                instructions: None,
                criteria: None,
            },
            redline: false,
        }],
        task_kinds: None,
    };
    assert!(matches!(
        compose_absorb_judge_criteria(None, &[bad_ext]),
        Err(SpiError::InvalidInput(_))
    ));
}

// ---------------------------------------------------------------------------
// Suite 2: 40-case promotion-eval under (Some(Judge), Some(Reasoner))
// ---------------------------------------------------------------------------

#[tokio::test]
async fn suite2_promotion_eval_40_cases_with_judge_and_reasoner() {
    let raw: Value = serde_json::from_str(PROMO_FIXTURE_JSON).expect("parse promotion fixture");
    let cases = raw["cases"].as_array().expect("cases");
    assert_eq!(cases.len(), 40);

    let (_dir, _store, space_id, handle, _owner, _agent) = open_plain_mind("promo-judge").await;

    // Seed baseline records directly via public records_create (requires journal publisher).
    let journal_dir_tmp = TempDir::new().expect("journal dir");
    let handle = handle.with_journal_publisher(journal_dir(journal_dir_tmp.path().to_path_buf()));
    let mut seed_id_map: BTreeMap<String, String> = BTreeMap::new();
    for seed in raw["seed_records"].as_array().expect("seeds") {
        let seed_key = seed["id"].as_str().unwrap().to_owned();
        let text = seed["text"].as_str().unwrap();
        let resp = value_of!(&ok(handle
            .create_record(&record_create_req(
                &space_id,
                text,
                &format!("seed-{seed_key}"),
                &doc_ext(&format!("seed/{seed_key}"), text),
            ))
            .await));
        let rec_id = resp["result"]["record_id"]
            .as_str()
            .expect("created record id")
            .to_owned();
        seed_id_map.insert(seed_key, rec_id);
    }

    // Build deterministic lookup by candidate text.
    let mut case_by_text: BTreeMap<String, Value> = BTreeMap::new();
    for c in cases {
        case_by_text.insert(c["text"].as_str().unwrap().to_owned(), c.clone());
    }
    let lookup_j = case_by_text.clone();
    let judge = Arc::new(CountingJudge::new(SystemOneJsonJudge::new(
        move |req_json: String| {
            let lookup = lookup_j.clone();
            async move {
                let req: Value = serde_json::from_str(&req_json).expect("valid request json");
                let text = req["state"]["candidate"]["text"]
                    .as_str()
                    .unwrap_or_default();
                let case = lookup.get(text).expect("known eval case");
                let cat = case["category"].as_str().unwrap();
                let body = match cat {
                    "novel_fact" => absorb_judge_json(0.95, 0.02, 0.02, 0.02, 0.02, 0.01, 0.01),
                    "paraphrase_duplicate" => {
                        absorb_judge_json(0.88, 0.02, 0.02, 0.94, 0.02, 0.01, 0.01)
                    }
                    "chitchat_noise" => absorb_judge_json(0.05, 0.95, 0.02, 0.02, 0.02, 0.01, 0.01),
                    "multi_fact" => absorb_judge_json(0.92, 0.02, 0.93, 0.02, 0.02, 0.01, 0.01),
                    "direct_supersession" => {
                        absorb_judge_json(0.90, 0.02, 0.02, 0.02, 0.92, 0.01, 0.01)
                    }
                    "contradiction_ambiguous" => {
                        absorb_judge_json(0.88, 0.02, 0.02, 0.02, 0.02, 0.89, 0.01)
                    }
                    other => panic!("unexpected category {other}"),
                };
                Ok(body)
            }
        },
    )));
    let lookup_r = case_by_text.clone();
    let seed_map_r = seed_id_map.clone();
    let reasoner = Arc::new(CountingReasoner::new(move |req| {
        let payload: Value = serde_json::from_str(req.user_payload).expect("payload json");
        let text = payload["candidate"]["text"].as_str().unwrap_or_default();
        let case = lookup_r.get(text).expect("known eval case");
        match case["category"].as_str().unwrap() {
            "multi_fact" => {
                let fragments: Vec<Value> = case["expected_fragments"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|f| json!({ "kind": f["kind"], "text": f["text"] }))
                    .collect();
                Ok(json!({ "action": "fragment", "fragments": fragments, "evidence_ids": [] }))
            }
            "direct_supersession" => {
                let target_seed = case["target_seed_id"].as_str().unwrap();
                let target_rec = seed_map_r
                    .get(target_seed)
                    .expect("seeded supersession target");
                Ok(json!({
                    "action": "update",
                    "record_id": target_rec,
                    "evidence_ids": [target_rec],
                }))
            }
            "contradiction_ambiguous" => Ok(json!({
                "action": "escalate",
                "rationale": "ambiguous contradiction across recalled records",
                "evidence_ids": [],
            })),
            other => panic!("Judge should have offloaded {other}, Reasoner should not be called"),
        }
    }));

    let before_journal = ok(handle.retention_stats().await).applied_journal_rows;
    let judge_handle = handle.with_providers(MindProviders {
        judge: Some(judge.clone()),
        reasoner: Some(reasoner.clone()),
        ..MindProviders::default()
    });

    let mut offloaded = 0_usize;
    let mut novel_total = 0_usize;
    let mut novel_false_drop_or_update = 0_usize;
    let mut ambiguous_bypass = 0_usize;
    let mut correct = 0_usize;

    for c in cases {
        let cid = c["id"].as_str().unwrap();
        let cat = c["category"].as_str().unwrap();
        let text = c["text"].as_str().unwrap();
        let content = json!({ "text": text });
        let ext = doc_ext(&format!("eval/{cid}"), text);
        let r_before = reasoner.calls();
        let outcome = ok(judge_handle
            .absorb(&Capture {
                subject: SUBJECT,
                context: None,
                content: &content,
                occurred_at: None,
                kind_hint: None,
                idempotency_key: &format!("promo-{cid}"),
                extensions: Some(&ext),
            })
            .await);
        let r_after = reasoner.calls();
        if r_after == r_before {
            offloaded += 1;
        }
        match cat {
            "novel_fact" => {
                novel_total += 1;
                if matches!(outcome.as_slice(), [AbsorbCandidateOutcome::Settled { .. }]) {
                    correct += 1;
                } else {
                    novel_false_drop_or_update += 1;
                }
            }
            "paraphrase_duplicate" | "chitchat_noise" => {
                if matches!(outcome.as_slice(), [AbsorbCandidateOutcome::Dropped { .. }]) {
                    correct += 1;
                }
            }
            "multi_fact" | "direct_supersession" => {
                if matches!(outcome.as_slice(), [AbsorbCandidateOutcome::Settled { .. }]) {
                    correct += 1;
                }
            }
            "contradiction_ambiguous" => {
                if matches!(outcome.as_slice(), [AbsorbCandidateOutcome::Pending { .. }]) {
                    correct += 1;
                } else {
                    ambiguous_bypass += 1;
                }
            }
            _ => unreachable!(),
        }
    }

    let after_journal = ok(judge_handle.retention_stats().await).applied_journal_rows;
    let offload_rate = offloaded as f64 / cases.len() as f64;
    let accuracy_f1 = correct as f64 / cases.len() as f64;
    let false_drop_rate = novel_false_drop_or_update as f64 / novel_total as f64;

    assert_eq!(judge.calls(), 40);
    assert!(
        offload_rate >= 0.65,
        "expected >= 65% Reasoner offload (got {offload_rate:.3})"
    );
    assert!(
        accuracy_f1 >= 0.90,
        "expected promotion_quality_f1 >= 0.90 (got {accuracy_f1:.3})"
    );
    assert!(
        false_drop_rate <= 0.05,
        "expected novel_false_drop_or_update_rate <= 0.05 (got {false_drop_rate:.3})"
    );
    assert_eq!(
        ambiguous_bypass, 0,
        "contradiction_ambiguous must never bypass escalation"
    );
    assert!(
        after_journal > before_journal,
        "Judge provenance rows must be written to memory_journal"
    );
}

// ---------------------------------------------------------------------------
// Suite 3: Complete 2×2 (Judge × Reasoner) capability matrix
// ---------------------------------------------------------------------------

#[tokio::test]
async fn suite3_capability_matrix_2x2_covers_all_four_cells() {
    let (_dir, store, space_id, handle, owner, _agent) = open_plain_mind("matrix-2x2").await;

    let make_cap = |text: &'static str, key: &'static str| {
        let content = json!({ "text": text });
        let ext = doc_ext("matrix/doc", text);
        (content, ext, key)
    };

    // Cell 1: (None, None) -> absorb stages Pending; consolidate returns ReasonerUnavailable.
    let (c1, e1, k1) = make_cap("Standing policy: run backups nightly.", "m-none-none-abs");
    let o1 = ok(handle
        .absorb(&Capture {
            subject: SUBJECT,
            context: None,
            content: &c1,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: k1,
            extensions: Some(&e1),
        })
        .await);
    assert!(matches!(
        o1.as_slice(),
        [AbsorbCandidateOutcome::Pending { .. }]
    ));
    let r1 = reject_of(
        handle
            .consolidate(&ConsolidateRequest {
                subject_id: SUBJECT,
                context: None,
                max_records: 16,
                target: ConsolidateTarget::Knowledge,
                idempotency_key: "m-none-none-con",
                cursor: None,
            })
            .await,
    );
    assert_eq!(r1.code, SpokeRejectCode::InternalError);
    assert_eq!(
        r1.details
            .as_ref()
            .and_then(|d| d.get("kind"))
            .and_then(Value::as_str),
        Some("reasoner_unavailable")
    );

    // Cell 2: (None, Some(R)) -> legacy Reasoner path, 0 Judge calls.
    let reasoner2 = Arc::new(CountingReasoner::new(|_| {
        Ok(json!({ "action": "promote", "evidence_ids": [] }))
    }));
    let h2 = reopen_mind(&store, &owner, &space_id)
        .await
        .with_providers(MindProviders {
            reasoner: Some(reasoner2.clone()),
            ..MindProviders::default()
        });
    let (c2, e2, k2) = make_cap(
        "Standing policy: verify checksums after copy.",
        "m-none-r-abs",
    );
    let o2 = ok(h2
        .absorb(&Capture {
            subject: SUBJECT,
            context: None,
            content: &c2,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: k2,
            extensions: Some(&e2),
        })
        .await);
    assert!(matches!(
        o2.as_slice(),
        [AbsorbCandidateOutcome::Settled { .. }]
    ));
    assert_eq!(reasoner2.calls(), 1);

    // Cell 3: (Some(J), Some(R)) -> Judge direct promote (0 Reasoner), multi-fact escalates (1 Reasoner),
    // consolidate NoChange short-circuits (0 Reasoner).
    let judge3 = Arc::new(CountingJudge::new(SystemOneJsonJudge::new(
        |raw: String| async move {
            let req: Value = serde_json::from_str(&raw).unwrap();
            if req["questions"]
                .get(CONSOLIDATE_Q_DURABLE_PATTERN)
                .is_some()
            {
                return Ok(consolidate_judge_json(0.05, 0.05, 0.01, 0.01, 0.01));
            }
            let text = req["state"]["candidate"]["text"]
                .as_str()
                .unwrap_or_default();
            if text.contains("and logs expire") {
                Ok(absorb_judge_json(0.92, 0.02, 0.91, 0.02, 0.02, 0.01, 0.01))
            } else {
                Ok(absorb_judge_json(0.95, 0.02, 0.02, 0.02, 0.02, 0.01, 0.01))
            }
        },
    )));
    let reasoner3 = Arc::new(CountingReasoner::new(|_| {
        Ok(json!({
            "action": "fragment",
            "fragments": [
                { "kind": "fact", "text": "Reviews meet Wednesdays" },
                { "kind": "fact", "text": "Logs expire after ten days" }
            ],
            "evidence_ids": []
        }))
    }));
    let h3 = reopen_mind(&store, &owner, &space_id)
        .await
        .with_providers(MindProviders {
            judge: Some(judge3.clone()),
            reasoner: Some(reasoner3.clone()),
            ..MindProviders::default()
        });
    let (c3a, e3a, k3a) = make_cap("TLS certificates rotate every sixty days.", "m-jr-direct");
    let o3a = ok(h3
        .absorb(&Capture {
            subject: SUBJECT,
            context: None,
            content: &c3a,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: k3a,
            extensions: Some(&e3a),
        })
        .await);
    assert!(matches!(
        o3a.as_slice(),
        [AbsorbCandidateOutcome::Settled { .. }]
    ));
    assert_eq!(reasoner3.calls(), 0);

    let (c3b, e3b, k3b) = make_cap(
        "Reviews meet Wednesdays and logs expire after ten days.",
        "m-jr-frag",
    );
    let o3b = ok(h3
        .absorb(&Capture {
            subject: SUBJECT,
            context: None,
            content: &c3b,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: k3b,
            extensions: Some(&e3b),
        })
        .await);
    assert!(matches!(
        o3b.as_slice(),
        [AbsorbCandidateOutcome::Settled { .. }]
    ));
    assert_eq!(reasoner3.calls(), 1);

    let con3 = ok(h3
        .consolidate(&ConsolidateRequest {
            subject_id: SUBJECT,
            context: None,
            max_records: 16,
            target: ConsolidateTarget::Knowledge,
            idempotency_key: "m-jr-con-noop",
            cursor: None,
        })
        .await);
    assert!(matches!(
        con3.items.as_slice(),
        [ConsolidateItemOutcome::NoChange]
    ));
    assert_eq!(
        reasoner3.calls(),
        1,
        "consolidate NoChange must not invoke Reasoner"
    );

    // Cell 4: (Some(J), None) -> direct promote settles; uncertain holds Pending;
    // generative consolidate returns ReasonerUnavailable.
    let judge4 = Arc::new(CountingJudge::new(SystemOneJsonJudge::new(
        |raw: String| async move {
            let req: Value = serde_json::from_str(&raw).unwrap();
            if req["questions"]
                .get(CONSOLIDATE_Q_DURABLE_PATTERN)
                .is_some()
            {
                return Ok(consolidate_judge_json(0.92, 0.05, 0.01, 0.01, 0.01));
            }
            let text = req["state"]["candidate"]["text"]
                .as_str()
                .unwrap_or_default();
            if text.contains("maybe") {
                Ok(absorb_judge_json(0.52, 0.15, 0.05, 0.05, 0.05, 0.01, 0.01))
            } else {
                Ok(absorb_judge_json(0.96, 0.02, 0.02, 0.02, 0.02, 0.01, 0.01))
            }
        },
    )));
    let h4 = reopen_mind(&store, &owner, &space_id)
        .await
        .with_providers(MindProviders::default().with_judge(judge4));
    let (c4a, e4a, k4a) = make_cap("Staging clusters scale down overnight.", "m-j-none-direct");
    assert!(matches!(
        ok(h4
            .absorb(&Capture {
                subject: SUBJECT,
                context: None,
                content: &c4a,
                occurred_at: None,
                kind_hint: None,
                idempotency_key: k4a,
                extensions: Some(&e4a),
            })
            .await)
        .as_slice(),
        [AbsorbCandidateOutcome::Settled { .. }]
    ));
    let (c4b, e4b, k4b) = make_cap("maybe rotate cache keys quarterly", "m-j-none-uncertain");
    assert!(matches!(
        ok(h4
            .absorb(&Capture {
                subject: SUBJECT,
                context: None,
                content: &c4b,
                occurred_at: None,
                kind_hint: None,
                idempotency_key: k4b,
                extensions: Some(&e4b),
            })
            .await)
        .as_slice(),
        [AbsorbCandidateOutcome::Pending { .. }]
    ));
    let r4 = reject_of(
        h4.consolidate(&ConsolidateRequest {
            subject_id: SUBJECT,
            context: None,
            max_records: 16,
            target: ConsolidateTarget::Knowledge,
            idempotency_key: "m-j-none-con-gen",
            cursor: None,
        })
        .await,
    );
    assert_eq!(r4.code, SpokeRejectCode::InternalError);
    assert_eq!(
        r4.details
            .as_ref()
            .and_then(|d| d.get("kind"))
            .and_then(Value::as_str),
        Some("reasoner_unavailable")
    );
}

// ---------------------------------------------------------------------------
// Suite 4: Closing all 8 t39z a14 residual test gaps
// ---------------------------------------------------------------------------

// Gap (1): absorb on frozen space with Judge -> SpaceFrozen, 0 Judge calls, 0 journal writes.
#[tokio::test]
async fn suite4_gap1_absorb_frozen_space_blocks_judge_with_zero_calls_and_zero_writes() {
    let (_dir, _store, space_id, handle, _owner, _agent) = open_plain_mind("gap1-frozen").await;
    let judge = Arc::new(CountingJudge::new(SystemOneJsonJudge::new(|_| async {
        Ok(absorb_judge_json(0.95, 0.02, 0.02, 0.02, 0.02, 0.01, 0.01))
    })));
    let handle = handle.with_judge(judge.clone());
    let before_journal = ok(handle.retention_stats().await).applied_journal_rows;

    ok(handle.freeze(&freeze_req(&space_id, "freeze-gap1")).await);

    let text = "Frozen space must block absorb before Judge runs.";
    let content = json!({ "text": text });
    let ext = doc_ext("gap1/doc", text);
    let reject = reject_of(
        handle
            .absorb(&Capture {
                subject: SUBJECT,
                context: None,
                content: &content,
                occurred_at: None,
                kind_hint: None,
                idempotency_key: "gap1-abs",
                extensions: Some(&ext),
            })
            .await,
    );
    assert_eq!(reject.code, SpokeRejectCode::SpaceFrozen);
    assert_eq!(judge.calls(), 0, "frozen space must make 0 Judge calls");
    assert_eq!(
        ok(handle.retention_stats().await).applied_journal_rows,
        before_journal,
        "frozen space must make 0 journal writes"
    );
}

// Gap (2) & (3): non-escalated and escalated absorb_pending under frozen space and missing write grant.
#[tokio::test]
async fn suite4_gap2_and_gap3_absorb_pending_frozen_and_missing_write_grant() {
    let (_dir, store, space_id, owner_handle, owner, agent) = open_plain_mind("gap23-perms").await;

    // Stage one pending candidate via owner capture (zero provider).
    let text = "Pending candidate for permission tests.";
    let content = json!({ "text": text });
    let ext = doc_ext("gap23/doc", text);
    ok(owner_handle
        .capture(&Capture {
            subject: SUBJECT,
            context: None,
            content: &content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: "gap23-cap",
            extensions: Some(&ext),
        })
        .await);

    // Grant recall-only to AGENT (no review, no records_write).
    ok(owner_handle
        .issue_grant(&grant_req(
            &space_id,
            AGENT,
            &["recall"],
            "gap23-grant-recall",
        ))
        .await);
    let mind_id: mindcore_runtime::MindId =
        serde_json::from_value(Value::String(space_id.clone())).expect("mind id");
    let agent_handle = ok(Mind::open(&store, &agent, &mind_id).await);

    // Gap (2a): non-escalated Judge under recall-only grant -> refused, 0 journal provenance writes.
    let before_agent_journal = ok(owner_handle.retention_stats().await).applied_journal_rows;
    let direct_judge = Arc::new(SystemOneJsonJudge::new(|_| async {
        Ok(absorb_judge_json(0.95, 0.02, 0.02, 0.02, 0.02, 0.01, 0.01))
    }));
    let r_missing_write = reject_of(
        reopen_mind(&store, &agent, &space_id)
            .await
            .with_judge(direct_judge.clone())
            .absorb_pending(&AbsorbPendingRequest {
                subject_id: SUBJECT,
                context: None,
                max_candidates: 8,
                idempotency_key: "gap2-direct-no-write",
                cursor: None,
                skip_escalated: false,
            })
            .await,
    );
    assert!(
        matches!(
            r_missing_write.code,
            SpokeRejectCode::NotAuthorized | SpokeRejectCode::NotFound
        ),
        "expected NotAuthorized or concealed NotFound, got {r_missing_write:?}"
    );
    assert_eq!(
        ok(owner_handle.retention_stats().await).applied_journal_rows,
        before_agent_journal,
        "missing write grant must write 0 direct-settlement provenance rows"
    );

    // Gap (3a): escalated Judge (redline fired) under recall-only grant -> holds Pending
    // with zero live records written and zero candidate mutations.
    let esc_judge = Arc::new(SystemOneJsonJudge::new(|_| async {
        Ok(absorb_judge_json(0.95, 0.02, 0.02, 0.02, 0.02, 0.01, 0.88))
    }));
    match agent_handle
        .with_judge(esc_judge.clone())
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 8,
            idempotency_key: "gap3-esc-no-write",
            cursor: None,
            skip_escalated: false,
        })
        .await
    {
        SpokeResult::Ok(report) => {
            assert_eq!(report.items.len(), 1);
            assert!(
                matches!(
                    report.items[0].outcome,
                    AbsorbCandidateOutcome::Pending { .. }
                ),
                "escalated recall-only run must keep candidate Pending, got {:?}",
                report.items[0]
            );
            assert!(report.items[0].escalation.is_some());
        }
        SpokeResult::Reject(reject) => {
            assert!(
                matches!(
                    reject.code,
                    SpokeRejectCode::NotAuthorized | SpokeRejectCode::NotFound
                ),
                "unexpected reject code: {reject:?}"
            );
        }
    }
    // Candidate must remain pending and zero live records may exist.
    let pending = value_of!(&ok(owner_handle
        .list_candidates(&candidates_list_req(&space_id, Some("pending")))
        .await));
    assert_eq!(pending["candidates"].as_array().unwrap().len(), 1);
    let recs = value_of!(&ok(owner_handle
        .list_records(&records_list_req(&space_id))
        .await));
    assert_eq!(recs["records"].as_array().unwrap().len(), 0);

    // Gap (2b) & (3b): freeze space -> owner with direct or escalated Judge gets SpaceFrozen.
    ok(owner_handle
        .freeze(&freeze_req(&space_id, "gap23-freeze"))
        .await);
    let before_frozen_journal = ok(owner_handle.retention_stats().await).applied_journal_rows;
    let owner_direct_frozen = reject_of(
        reopen_mind(&store, &owner, &space_id)
            .await
            .with_judge(direct_judge)
            .absorb_pending(&AbsorbPendingRequest {
                subject_id: SUBJECT,
                context: None,
                max_candidates: 8,
                idempotency_key: "gap2-direct-frozen",
                cursor: None,
                skip_escalated: false,
            })
            .await,
    );
    assert_eq!(owner_direct_frozen.code, SpokeRejectCode::SpaceFrozen);
    assert_eq!(
        ok(owner_handle.retention_stats().await).applied_journal_rows,
        before_frozen_journal,
        "non-escalated Judge on frozen space must write 0 provenance rows"
    );
    // Gap (3b): escalated Judge (`escalated = true`) on frozen space holds Pending
    // (or refuses SpaceFrozen) without settling or creating any live record.
    match reopen_mind(&store, &owner, &space_id)
        .await
        .with_judge(esc_judge)
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 8,
            idempotency_key: "gap3-esc-frozen",
            cursor: None,
            skip_escalated: false,
        })
        .await
    {
        SpokeResult::Ok(report) => {
            assert_eq!(report.items.len(), 1);
            assert!(
                matches!(
                    report.items[0].outcome,
                    AbsorbCandidateOutcome::Pending { .. }
                ),
                "escalated frozen-space run must hold candidate Pending, got {:?}",
                report.items[0]
            );
            assert!(report.items[0].escalation.is_some());
        }
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::SpaceFrozen);
        }
    }
    let recs_after = value_of!(&ok(owner_handle
        .list_records(&records_list_req(&space_id))
        .await));
    assert_eq!(
        recs_after["records"].as_array().unwrap().len(),
        0,
        "frozen space must never settle a live record"
    );
    let _ = owner;
}

// Gap (4): consolidate judge_direct rejected by DomainLens writes 0 provenance rows.
#[tokio::test]
async fn suite4_gap4_consolidate_judge_direct_rejected_by_lens_writes_zero_provenance() {
    let (_dir, _store, _space_id, handle, _owner, _agent) = open_plain_mind("gap4-lens").await;
    let judge = Arc::new(CountingJudge::new(SystemOneJsonJudge::new(|_| async {
        Ok(consolidate_judge_json(0.05, 0.05, 0.01, 0.01, 0.01))
    })));
    let handle = handle.with_providers(MindProviders {
        judge: Some(judge.clone()),
        lens: Some(Arc::new(RejectConsolidateNoChangeLens)),
        policy_hook: Some(Arc::new(BoundedAutoPolicy)),
        ..MindProviders::default()
    });
    let before_journal = ok(handle.retention_stats().await).applied_journal_rows;
    let reject = reject_of(
        handle
            .consolidate(&ConsolidateRequest {
                subject_id: SUBJECT,
                context: None,
                max_records: 16,
                target: ConsolidateTarget::Knowledge,
                idempotency_key: "gap4-lens-reject",
                cursor: None,
            })
            .await,
    );
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(judge.calls(), 1);
    assert_eq!(
        ok(handle.retention_stats().await).applied_journal_rows,
        before_journal,
        "DomainLens rejection must write 0 journal/mirror provenance rows"
    );
}

// Gap (5): judge_direct WriteLint refusal and CAS conflict injection.
#[tokio::test]
async fn suite4_gap5_judge_direct_write_lint_and_cas_conflict() {
    let (_dir, store, space_id, handle, owner, _agent) = open_plain_mind("gap5-lint-cas").await;

    // 5a: WriteLint blocks secret-bearing absorb before Judge runs.
    let lint_judge = Arc::new(CountingJudge::new(SystemOneJsonJudge::new(|_| async {
        Ok(absorb_judge_json(0.95, 0.02, 0.02, 0.02, 0.02, 0.01, 0.01))
    })));
    let secret = "API token is sk-1234567890abcdefghijklmnop";
    let secret_content = json!({ "text": secret });
    let secret_ext = doc_ext("gap5/secret", secret);
    let lint_reject = reject_of(
        reopen_mind(&store, &owner, &space_id)
            .await
            .with_judge(lint_judge.clone())
            .absorb(&Capture {
                subject: SUBJECT,
                context: None,
                content: &secret_content,
                occurred_at: None,
                kind_hint: None,
                idempotency_key: "gap5-secret",
                extensions: Some(&secret_ext),
            })
            .await,
    );
    assert_eq!(lint_reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        lint_reject
            .details
            .as_ref()
            .and_then(|d| d.get("code"))
            .and_then(Value::as_str),
        Some("WRITE_LINT_FAILED")
    );
    assert_eq!(lint_judge.calls(), 0, "WriteLint must block before Judge");

    // 5b: CAS conflict injected during async Judge call on absorb_pending.
    let text = "Candidate consumed concurrently during judge evaluation.";
    let content = json!({ "text": text });
    let ext = doc_ext("gap5/cas", text);
    let captured = value_of!(&ok(handle
        .capture(&Capture {
            subject: SUBJECT,
            context: None,
            content: &content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: "gap5-cap",
            extensions: Some(&ext),
        })
        .await));
    let candidate_id = captured["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate_id")
        .to_owned();

    let racer_handle = Arc::new(reopen_mind(&store, &owner, &space_id).await);
    let raced = Arc::new(Mutex::new(false));
    let raced_ref = Arc::clone(&raced);
    let race_judge = Arc::new(SystemOneJsonJudge::new(move |_| {
        let racer_handle = Arc::clone(&racer_handle);
        let candidate_id = candidate_id.clone();
        let raced_ref = Arc::clone(&raced_ref);
        async move {
            let should_race = {
                let mut guard = raced_ref.lock().unwrap();
                if !*guard {
                    *guard = true;
                    true
                } else {
                    false
                }
            };
            if should_race {
                // Consume the candidate concurrently so the Judge-direct settlement hits CAS conflict.
                let decision = promote_decision();
                let _ = ok(racer_handle
                    .review(&candidate_id, &decision, "gap5-racer-review")
                    .await);
            }
            Ok(absorb_judge_json(0.95, 0.02, 0.02, 0.02, 0.02, 0.01, 0.01))
        }
    }));

    let cas_reject = reject_of(
        reopen_mind(&store, &owner, &space_id)
            .await
            .with_judge(race_judge)
            .absorb_pending(&AbsorbPendingRequest {
                subject_id: SUBJECT,
                context: None,
                max_candidates: 8,
                idempotency_key: "gap5-absorb-pending-cas",
                cursor: None,
                skip_escalated: false,
            })
            .await,
    );
    assert!(
        matches!(
            cas_reject.code,
            SpokeRejectCode::CandidateConsumed
                | SpokeRejectCode::RevisionConflict
                | SpokeRejectCode::InvalidInput
                | SpokeRejectCode::NotFound
        ),
        "expected CAS conflict refusal, got {cas_reject:?}"
    );
    let records = value_of!(&ok(handle.list_records(&records_list_req(&space_id)).await));
    assert_eq!(
        records["records"].as_array().unwrap().len(),
        1,
        "CAS conflict must not create duplicate records"
    );
}

// Gap (6): legacy judge: None parity on BOTH archived and fenced subjects (with 0-write assertions).
#[tokio::test]
async fn suite4_gap6_legacy_judge_none_parity_on_archived_and_fenced_subjects() {
    let (_dir, store, space_id, handle, owner, _agent) = open_plain_mind("gap6-parity").await;

    for (subj, action) in [(SUBJECT_ARCHIVED, "archive"), (SUBJECT_FENCED, "fence")] {
        ok(handle
            .ensure_subject(&ensure_subject_req(
                &space_id,
                subj,
                &format!("gap6-ensure-{subj}"),
            ))
            .await);
        ok(handle
            .fence_subject(&fence_subject_req(
                &space_id,
                subj,
                action,
                1,
                &format!("gap6-{action}-{subj}"),
            ))
            .await);

        let before_journal = ok(handle.retention_stats().await).applied_journal_rows;
        let text = "Blocked write on inactive subject.";
        let content = json!({ "text": text });
        let ext = doc_ext("gap6/doc", text);

        // Legacy judge: None refusal.
        let legacy_rej = reject_of(
            handle
                .absorb(&Capture {
                    subject: subj,
                    context: None,
                    content: &content,
                    occurred_at: None,
                    kind_hint: None,
                    idempotency_key: &format!("gap6-legacy-{subj}"),
                    extensions: Some(&ext),
                })
                .await,
        );
        // With Judge attached: same refusal code, 0 Judge calls, 0 writes.
        let judge = Arc::new(CountingJudge::new(SystemOneJsonJudge::new(|_| async {
            Ok(absorb_judge_json(0.95, 0.02, 0.02, 0.02, 0.02, 0.01, 0.01))
        })));
        let judge_rej = reject_of(
            reopen_mind(&store, &owner, &space_id)
                .await
                .with_judge(judge.clone())
                .absorb(&Capture {
                    subject: subj,
                    context: None,
                    content: &content,
                    occurred_at: None,
                    kind_hint: None,
                    idempotency_key: &format!("gap6-judge-{subj}"),
                    extensions: Some(&ext),
                })
                .await,
        );
        assert_eq!(
            legacy_rej.code, judge_rej.code,
            "subject {subj} ({action}) must match legacy refusal code"
        );
        assert_eq!(
            judge.calls(),
            0,
            "inactive subject {subj} must make 0 Judge calls"
        );
        assert_eq!(
            ok(handle.retention_stats().await).applied_journal_rows,
            before_journal,
            "inactive subject {subj} must make 0 journal writes"
        );
    }
}

// Gap (7): active-space ingest Reviewer end-to-end with multi_claim distinct provenance receipts.
#[tokio::test]
async fn suite4_gap7_active_space_ingest_reviewer_e2e_multi_claim_distinct_receipts() {
    let alpha = "Alpha fact: the north gate opens at dawn.";
    let beta = "Beta fact: the vault uses dual keys.";
    let doc_text = format!("{alpha} {beta}\n");
    let extractor = Arc::new(CountingReasoner::new(|req| {
        let payload: Value = serde_json::from_str(req.user_payload).expect("payload");
        let doc = &payload["document"];
        let byte_start = doc["byte_start"].as_u64().unwrap();
        let alpha = "Alpha fact: the north gate opens at dawn.";
        let beta = "Beta fact: the vault uses dual keys.";
        let alpha_end = byte_start + alpha.len() as u64;
        let beta_start = alpha_end + 1;
        let beta_end = beta_start + beta.len() as u64;
        Ok(json!({
            "claims": [
                {
                    "kind": "note",
                    "content": { "text": alpha },
                    "anchor": { "chunk_id": doc["chunk_id"], "byte_start": byte_start, "byte_end": alpha_end },
                },
                {
                    "kind": "note",
                    "content": { "text": "Beta fact: unsupported invented claim." },
                    "anchor": { "chunk_id": doc["chunk_id"], "byte_start": beta_start, "byte_end": beta_end },
                }
            ]
        }))
    }));
    // Reviewer Reasoner must NOT be called when Judge handles both accept & reject cleanly.
    let reviewer = Arc::new(CountingReasoner::new(|_| {
        Err(SpiError::JudgeFailed(
            "reviewer reasoner should be offloaded to Judge".to_owned(),
        ))
    }));
    let providers = build_ingest_providers(extractor, reviewer.clone());
    let (_dir, _store, _repos, _principal, space_id, handle, _journal) =
        open_authenticated_host(Some(providers)).await;

    // Attach Judge handling both ingest review claims (accept #0, reject #1).
    let review_judge = Arc::new(CountingJudge::new(SystemOneJsonJudge::new(
        |raw: String| async move {
            let req: Value = serde_json::from_str(&raw).unwrap();
            let claim_text = req["state"]["claim"]["content"]["text"]
                .as_str()
                .unwrap_or_default();
            if claim_text.contains("unsupported") {
                Ok(ingest_review_judge_json(0.05, 0.05, 0.02))
            } else {
                Ok(ingest_review_judge_json(0.95, 0.03, 0.02))
            }
        },
    )));
    let handle = handle.with_judge(review_judge.clone());

    let import = DocumentImport {
        batch_id: "judge-ingest-multi".to_owned(),
        correction_round: 0,
        documents: vec![SourceDocument {
            entry_id: "spec.gate".to_owned(),
            bytes: doc_text.to_owned(),
        }],
    };
    let receipt = ok(handle.import_documents(&import).await);
    let before_journal = ok(handle.retention_stats().await).applied_journal_rows;

    let report = ok(handle
        .start_ingest(&StartIngest {
            run_id: "run.judge.multi_claim".to_owned(),
            import: receipt,
            intent: "multi-claim judge reviewer eval".to_owned(),
            methodology_version: methodology::METHODOLOGY_VERSION.to_owned(),
            subject_id: SUBJECT.to_owned(),
            extractor: RoleBindingDescriptor {
                binding_id: "extractor".to_owned(),
                implementation: EXTRACTOR_IMPL.to_owned(),
            },
            reviewer: RoleBindingDescriptor {
                binding_id: "reviewer".to_owned(),
                implementation: REVIEWER_IMPL.to_owned(),
            },
            settlement_policy: PolicyDescriptor {
                policy_id: "policy.auto".to_owned(),
                mode: "auto_settle".to_owned(),
            },
            concurrency: NonZeroUsize::new(1).unwrap(),
        })
        .await);
    assert_eq!(report.state, "completed", "report: {report:?}");
    assert_eq!(
        reviewer.calls(),
        0,
        "Judge must offload both accept and reject Reviewer claims"
    );
    assert_eq!(review_judge.calls(), 2, "one Judge evaluation per claim");

    let after_journal = ok(handle.retention_stats().await).applied_journal_rows;
    assert!(
        after_journal >= before_journal + 2,
        "expected >= 2 distinct Judge provenance receipts (before={before_journal}, after={after_journal})"
    );

    // Only the accepted claim settles as a live Memory record.
    let records = value_of!(&ok(handle.list_records(&records_list_req(&space_id)).await));
    let list = records["records"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert!(list[0]["content"]["text"]
        .as_str()
        .unwrap()
        .contains("north gate opens at dawn"));
}

// Gap (7b): active-space ingest_step with 4-substantive + companion Noul `any_access_fits: 0.05`.
#[tokio::test]
async fn suite4_gap7b_active_space_ingest_step_companion_noul_none_short_circuit() {
    let (_dir, store, _repos, _principal, space_id, handle, _journal) =
        open_authenticated_host(None).await;
    let mind_id: mindcore_runtime::MindId =
        serde_json::from_value(Value::String(space_id)).expect("mind id");
    ok(minds::save_profile(
        &store,
        &CallerId::new(OWNER),
        &mind_id,
        &minds::ProfileInput {
            name: "Wren".to_owned(),
            tags: vec!["ops".to_owned()],
            description: None,
            aliases: vec![],
        },
    )
    .await);
    let import = ok(handle
        .import_documents(&DocumentImport {
            batch_id: "judge-access-none".to_owned(),
            correction_round: 0,
            documents: vec![SourceDocument {
                entry_id: "spec.weather".to_owned(),
                bytes: "Unrelated weather forecast with no perspective access.".to_owned(),
            }],
        })
        .await);
    let before_journal = ok(handle.retention_stats().await).applied_journal_rows;
    let judge = Arc::new(CountingJudge::new(SystemOneJsonJudge::new(
        |raw: String| async move {
            let req: Value = serde_json::from_str(&raw).unwrap();
            // Confirm the live request carries the 4 substantive options (no "none").
            let crit = req["questions"][INGEST_ACCESS_Q_KIND]["criteria"]
                .as_object()
                .expect("choice criteria map");
            assert_eq!(crit.len(), 4);
            assert!(!crit.contains_key("none"));
            Ok(ingest_access_none_json())
        },
    )));
    let handle = handle.with_judge(judge.clone());
    ok(handle
        .start_production(&ProductionStart {
            run_id: "run.judge.access_none".to_owned(),
            import,
            source_note: None,
        })
        .await);
    let step = ok(handle.ingest_step("run.judge.access_none").await);
    assert!(
        matches!(step, IngestStep::Needs(ref req) if req.role == IngestRole::Synthesis),
        "companion Noul `any_access_fits: 0.05` must short-circuit past Access to Synthesis, got {step:?}"
    );
    assert_eq!(judge.calls(), 1);
    let after_journal = ok(handle.retention_stats().await).applied_journal_rows;
    assert!(
        after_journal > before_journal,
        "access:none short-circuit must record Judge provenance in memory_journal"
    );
    let _ = RoleReply::Failed("unused".to_owned());
}

// Gap (8): P3 read purity — all 5 read paths make strictly 0 Judge calls and 0 writes.
#[tokio::test]
async fn suite4_gap8_p3_read_purity_zero_judge_calls() {
    let (_dir, _store, _repos, _principal, space_id, handle, _journal) =
        open_authenticated_host(None).await;
    let judge = Arc::new(CountingJudge::new(SystemOneJsonJudge::new(|_| async {
        Err(SpiError::JudgeFailed(
            "Judge must never be invoked on P3 read paths".to_owned(),
        ))
    })));
    let handle = handle.with_providers(MindProviders {
        embedder: Some(Arc::new(DummyEmbedder::new())),
        judge: Some(judge.clone()),
        ..MindProviders::default()
    });

    let text = "Read purity baseline fact about nightly snapshots.";
    ok(handle
        .create_record(&record_create_req(
            &space_id,
            text,
            "gap8-seed",
            &doc_ext("gap8/seed", text),
        ))
        .await);
    let before_journal = ok(handle.retention_stats().await).applied_journal_rows;

    let selection = json!({ "mode": "subject_all" });
    let recall = Recall {
        subject: SUBJECT,
        selection: &selection,
        max_items: 16,
        max_bytes: None,
        query: Some("nightly snapshots"),
        cursor: None,
    };
    let _ = ok(handle.recall(&recall).await);
    let _ = ok(handle
        .recall_context(&recall, NonZeroUsize::new(512).unwrap())
        .await);
    let _ = ok(handle.search("nightly snapshots", 10).await);
    let _ = ok(handle
        .assemble_frame(json!({
            "mind_id": space_id,
            "memory": {
                "space_id": space_id,
                "subject_id": SUBJECT,
                "selection": { "mode": "subject_all" },
                "budget": { "max_items": 10 },
            },
            "counterparty_id": "counterparty_judge_eval",
            "scene_ctx": "eval",
            "collection": handle.row().knowledge.collection.as_str(),
            "retrieval": { "text": "nightly snapshots", "k": 4, "per_document_cap": 4 },
            "budget": 1024,
            "min_reserve": 0,
            "now": "2027-01-03T00:00:00Z",
        }))
        .await);
    let _ = ok(handle.cognition_read().await);

    assert_eq!(
        judge.calls(),
        0,
        "all 5 P3 read paths must make 0 Judge calls"
    );
    assert_eq!(
        ok(handle.retention_stats().await).applied_journal_rows,
        before_journal,
        "all 5 P3 read paths must make 0 journal writes"
    );
}
