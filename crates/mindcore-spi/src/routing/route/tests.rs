//! The operation's tests: the substrate's parity and halt, the five named
//! degrades, trimming and the released route.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use chrono::Utc;
use serde_json::json;
use spoke_schemas::{MemoryRecallRequest, Principal};

use super::*;
use crate::frame::{assemble_session, FrameContent, FrameSnapshot, RuleSection, RuleSet};
use crate::retrieval::{
    ChannelReadiness, RetrievalCandidate, RetrievalInput, RetrievalReadiness, RetrievalResponse,
    VisibleSet,
};
use crate::routing::{RecallSelectionBudget, CONTRACT_DIGEST};
use crate::{PageVectors, VectorQuery};

fn content() -> FrameContent {
    FrameContent {
        collection: "collection".into(),
        grant_snapshot: "grants".into(),
        knowledge_rev: 3,
        projection: Vec::new(),
        suppressed: Vec::new(),
        conflicts: Vec::new(),
        unanchored: Vec::new(),
        read_set: Vec::new(),
    }
}

fn empty_rules() -> RuleSet {
    RuleSet {
        rules: Vec::new(),
        procedures: Vec::new(),
        facts: Vec::new(),
        conflicts: Vec::new(),
        unanchored: Vec::new(),
    }
}

struct Snapshot {
    content: FrameContent,
    rules: RuleSet,
    candidates: Vec<RetrievalCandidate>,
}

#[async_trait]
impl FrameSnapshot for Snapshot {
    fn content(&self) -> &FrameContent {
        &self.content
    }

    async fn read_rules(&self) -> Result<RuleSet, SpiError> {
        Ok(self.rules.clone())
    }

    async fn document_heads(&self) -> Result<Vec<(String, String)>, SpiError> {
        Ok(Vec::new())
    }

    async fn search(&self, _: &RetrievalInput) -> Result<RetrievalResponse, SpiError> {
        Ok(RetrievalResponse {
            candidates: self.candidates.clone(),
            readiness: RetrievalReadiness {
                lexical: ChannelReadiness::Served,
                vector: ChannelReadiness::Unavailable,
                truncated: 0,
            },
        })
    }

    async fn recall(
        &self,
        _: &MemoryRecallRequest,
        _: Option<&VectorQuery>,
    ) -> Result<PageVectors, SpiError> {
        Ok(Vec::new())
    }

    async fn revalidate_release(&self) -> Result<(), SpiError> {
        Ok(())
    }
}

struct Session {
    principal: Principal,
    rules: RuleSet,
    candidates: Vec<RetrievalCandidate>,
}

#[async_trait]
impl FrameSession for Session {
    fn principal(&self) -> &Principal {
        &self.principal
    }

    async fn admit(&self, _: &str) -> Result<Box<dyn FrameSnapshot + '_>, SpiError> {
        Ok(Box::new(Snapshot {
            content: content(),
            rules: self.rules.clone(),
            candidates: self.candidates.clone(),
        }))
    }
}

struct CountingRouter {
    identity: RouterIdentity,
    max_input_tokens: usize,
    answer: Mutex<Option<Result<String, SpiError>>>,
    calls: AtomicUsize,
    seen: Mutex<Option<String>>,
}

impl CountingRouter {
    fn new(answer: Result<String, SpiError>) -> Self {
        Self {
            identity: RouterIdentity {
                provider_id: "provider".into(),
                model_id: "model".into(),
                model_version: "v1".into(),
                contract_digest: CONTRACT_DIGEST.to_string(),
            },
            max_input_tokens: usize::MAX,
            answer: Mutex::new(Some(answer)),
            calls: AtomicUsize::new(0),
            seen: Mutex::new(None),
        }
    }

    fn answering(answer: impl Into<String>) -> Self {
        Self::new(Ok(answer.into()))
    }

    fn failing(error: SpiError) -> Self {
        Self::new(Err(error))
    }

    fn with_budget(mut self, max_input_tokens: usize) -> Self {
        self.max_input_tokens = max_input_tokens;
        self
    }

    fn with_digest(mut self, contract_digest: String) -> Self {
        self.identity.contract_digest = contract_digest;
        self
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn seen(&self) -> Option<String> {
        self.seen.lock().expect("seen envelope").clone()
    }
}

#[async_trait]
impl ActiveRecallRouter for CountingRouter {
    fn identity(&self) -> &RouterIdentity {
        &self.identity
    }

    fn capabilities(&self) -> RouterCapabilities {
        RouterCapabilities {
            max_input_tokens: self.max_input_tokens,
            supports_grammar_constrained_json: true,
        }
    }

    async fn route(&self, prompt: RoutingPrompt<'_>) -> Result<String, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.seen.lock().expect("seen envelope") = Some(prompt.envelope.to_string());
        self.answer
            .lock()
            .expect("answer")
            .take()
            .expect("one answer per router")
    }
}

fn session(candidates: usize) -> Session {
    Session {
        principal: serde_json::from_value(json!({
            "principal_id": "principal",
            "extensions": {}
        }))
        .expect("principal"),
        rules: empty_rules(),
        candidates: (0..candidates)
            .map(|index| RetrievalCandidate {
                collection: "collection".into(),
                entry_id: format!("doc.{index}"),
                section_id: "note".into(),
                score: 1.0,
            })
            .collect(),
    }
}

fn frame_request(budget: usize) -> FrameRequest<'static> {
    FrameRequest {
        mind_id: "mind",
        memory: serde_json::from_value(json!({
            "space_id": "mind",
            "subject_id": "subject",
            "selection": { "mode": "shared_only" },
            "budget": { "max_items": 8 }
        }))
        .expect("recall request"),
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
        budget,
        min_reserve: 0,
        tokenizer: str::len,
        host_ext: Default::default(),
        watermark: None,
    }
}

fn route_request<'a>(frame: FrameRequest<'a>, timeout: Duration) -> RouteRecallRequest<'a> {
    RouteRecallRequest {
        frame,
        now: chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 1, 1, 0, 0, 0)
            .single()
            .expect("instant"),
        timeout,
        routing: RecallEnvelopeRequest {
            active_holder_label: "the holder",
            addressed_to_label: None,
            mind_vitals: Vec::new(),
            already_injected: Vec::new(),
            groups: Vec::new(),
            recent_turns: Vec::new(),
            current_input: "what did we agree?",
            budget: RecallSelectionBudget {
                max_total_items: 12,
                max_subitems_per_group: 6,
                max_directives: 3,
            },
            ranked_prefix: "R",
        },
    }
}

fn decision(epistemic: &str, directives: Value, selections: Value) -> String {
    json!({
        "intent": "answer from the ranked candidates",
        "epistemic": epistemic,
        "directives": directives,
        "selections": selections,
    })
    .to_string()
}

async fn unpack(
    router: &dyn ActiveRecallRouter,
    session: &Session,
    request: &RouteRecallRequest<'_>,
) -> RoutedPack {
    route_session(session, request, None, router)
        .await
        .expect("the operation answers a pack")
}

async fn frame_of(session: &Session, request: &RouteRecallRequest<'_>) -> MindFrame {
    assemble_session(session, &request.frame, request.now, None)
        .await
        .expect("the frame assembles")
}

#[tokio::test]
async fn the_default_installs_no_router_and_refuses() {
    let caps = MindCapabilities::default();
    assert!(caps.router.is_none(), "the default installs no router");
    assert_eq!(
        required_router(&caps).err(),
        Some(SpiError::RouterUnavailable)
    );
}

#[tokio::test]
async fn a_successful_route_carries_the_selected_items_in_selection_order() {
    let router = CountingRouter::answering(decision(
        "grounded",
        json!(["CHECK: confirm the gate"]),
        json!([{ "id": "R2" }, { "id": "R0" }]),
    ));
    let session = session(3);
    let pack = unpack(
        &router,
        &session,
        &route_request(frame_request(100_000), Duration::from_secs(1)),
    )
    .await;

    assert_eq!(router.calls(), 1);
    assert!(pack.route_degrade.is_none());
    let route = pack.route.expect("the route was released");
    assert_eq!(route.intent, "answer from the ranked candidates");
    assert_eq!(route.epistemic, Epistemic::Grounded);
    assert_eq!(route.directives, ["CHECK: confirm the gate"]);
    assert_eq!(route.router.contract_digest, CONTRACT_DIGEST);
    let summaries: Vec<_> = pack
        .frame
        .m2
        .iter()
        .map(|item| match item {
            FrameItem::Knowledge {
                entry_id,
                section_id,
                ..
            } => format!("{entry_id}: {section_id}"),
            FrameItem::Memory { record_id, .. } => record_id.clone(),
        })
        .collect();
    assert_eq!(summaries, ["doc.2: note", "doc.0: note"]);
}

#[tokio::test]
async fn the_hard_part_is_the_frames_and_the_envelope_carries_no_hard_rule() {
    let router =
        CountingRouter::answering(decision("grounded", json!([]), json!([{ "id": "R0" }])));
    let mut session = session(2);
    session.rules.rules.push(RuleSection {
        collection: "collection".into(),
        entry_id: "rule".into(),
        section_id: "keep".into(),
        kind: "rule".into(),
        version: 1,
        bytes: b"never cross the north gate".to_vec(),
    });
    let request = route_request(frame_request(100_000), Duration::from_secs(1));
    let pack = unpack(&router, &session, &request).await;
    let frame = frame_of(&session, &request).await;

    assert_eq!(pack.frame.m1, frame.m1);
    assert_eq!(pack.frame.m1_proc, frame.m1_proc);
    assert!(!pack.frame.completeness_flags.overflow_halt);
    let seen = router.seen().expect("the router was shown an envelope");
    assert!(!seen.contains("never cross the north gate"));
    assert!(!seen.contains("rule"));
}

#[tokio::test]
async fn a_hard_rule_overflow_halts_with_zero_router_calls() {
    let router = CountingRouter::answering(decision("abstain", json!([]), json!([])));
    let mut session = session(2);
    session.rules.rules.push(RuleSection {
        collection: "collection".into(),
        entry_id: "rule".into(),
        section_id: "keep".into(),
        kind: "rule".into(),
        version: 1,
        bytes: b"a rule that cannot fit".to_vec(),
    });
    let request = route_request(frame_request(1), Duration::from_secs(1));
    let pack = unpack(&router, &session, &request).await;
    let frame = frame_of(&session, &request).await;

    assert_eq!(router.calls(), 0);
    assert!(pack.route.is_none());
    assert!(pack.route_degrade.is_none());
    assert!(pack.frame.completeness_flags.overflow_halt);
    assert!(pack.frame.m2.is_empty());
    assert_eq!(pack.frame.completeness_flags, frame.completeness_flags);
    assert_eq!(pack.frame.watermark, frame.watermark);
}

#[tokio::test]
async fn trimming_drops_the_lowest_ranked_candidates_first() {
    let session = session(3);
    let full = CountingRouter::answering(decision("grounded", json!([]), json!([{ "id": "R0" }])));
    let request = route_request(frame_request(100_000), Duration::from_secs(1));
    let pack = unpack(&full, &session, &request).await;
    assert!(pack.route.is_some());
    let system_prompt = task_prompt(PROMPT_SKELETON, CognitiveTaskKind::Route, None);
    let full_tokens = (str::len)(&system_prompt) + (str::len)(&full.seen().expect("envelope"));

    // One unit under the full envelope: exactly the lowest-ranked candidate goes.
    let router =
        CountingRouter::answering(decision("grounded", json!([]), json!([{ "id": "R1" }])))
            .with_budget(full_tokens - 1);
    let pack = unpack(&router, &session, &request).await;
    assert!(pack.route_degrade.is_none());
    let seen = router.seen().expect("envelope");
    assert!(seen.contains("doc.0: note"), "{seen}");
    assert!(seen.contains("doc.1: note"), "{seen}");
    assert!(
        !seen.contains("doc.2: note"),
        "the lowest rank went: {seen}"
    );
    assert_eq!(pack.frame.m2.len(), 1);
}

#[tokio::test]
async fn an_envelope_that_cannot_be_trimmed_drops_the_route_before_the_call() {
    let mut request = route_request(frame_request(100_000), Duration::from_secs(1));
    request.routing.groups.push(RecallGroup {
        prefix: "H",
        kind: RouteGroupKind::Text,
        records: vec![RecallRecord {
            record_id: "mem_1".into(),
            revision: 1,
            anchor: json!({ "kind": "memory_record", "id": "mem_1" }),
            summary: "a host-named group the trim never touches".into(),
            subitems: None,
        }],
    });
    let router =
        CountingRouter::answering(decision("grounded", json!([]), json!([{ "id": "R0" }])))
            .with_budget(1);
    let session = session(3);
    let pack = unpack(&router, &session, &request).await;

    assert_eq!(router.calls(), 0);
    assert!(pack.route.is_none());
    assert_eq!(pack.route_degrade, Some(RouteDegrade::EnvelopeOverBudget));
    assert_eq!(
        pack.frame.m2.len(),
        3,
        "the un-routed pack keeps every item"
    );
}

#[tokio::test]
async fn a_provider_failure_is_a_named_degrade_with_the_unrouted_pack() {
    let router = CountingRouter::failing(SpiError::ReasonerFailed("down".into()));
    let session = session(2);
    let request = route_request(frame_request(100_000), Duration::from_secs(1));
    let pack = unpack(&router, &session, &request).await;
    let frame = frame_of(&session, &request).await;

    assert_eq!(pack.route_degrade, Some(RouteDegrade::ProviderFailed));
    assert!(pack.route.is_none());
    assert_eq!(pack.frame.m2, frame.m2);
    assert_eq!(pack.frame.m1, frame.m1);
}

#[tokio::test]
async fn an_overdue_call_is_a_deadline_degrade() {
    let router = CountingRouter::failing(SpiError::DeadlineExceeded);
    let pack = unpack(
        &router,
        &session(1),
        &route_request(frame_request(100_000), Duration::from_secs(1)),
    )
    .await;
    assert_eq!(pack.route_degrade, Some(RouteDegrade::DeadlineExceeded));
    assert!(pack.route.is_none());
}

#[tokio::test]
async fn an_unparseable_reply_is_an_invalid_output_degrade() {
    let router = CountingRouter::answering("not a decision");
    let pack = unpack(
        &router,
        &session(1),
        &route_request(frame_request(100_000), Duration::from_secs(1)),
    )
    .await;
    assert_eq!(pack.route_degrade, Some(RouteDegrade::InvalidOutput));
    assert!(pack.route.is_none());
}

#[tokio::test]
async fn a_refused_decision_is_a_decision_refused_degrade() {
    let router =
        CountingRouter::answering(decision("grounded", json!([]), json!([{ "id": "Z9" }])));
    let pack = unpack(
        &router,
        &session(1),
        &route_request(frame_request(100_000), Duration::from_secs(1)),
    )
    .await;
    assert_eq!(pack.route_degrade, Some(RouteDegrade::DecisionRefused));
    assert!(pack.route.is_none());
}

#[tokio::test]
async fn a_router_under_another_contract_has_its_decision_refused() {
    let router =
        CountingRouter::answering(decision("grounded", json!([]), json!([{ "id": "R0" }])))
            .with_digest("0".repeat(64));
    let pack = unpack(
        &router,
        &session(1),
        &route_request(frame_request(100_000), Duration::from_secs(1)),
    )
    .await;
    assert_eq!(pack.route_degrade, Some(RouteDegrade::DecisionRefused));
    assert!(pack.route.is_none());
}

#[tokio::test]
async fn an_abstaining_route_leaves_no_soft_part() {
    let router = CountingRouter::answering(decision("abstain", json!([]), json!([])));
    let pack = unpack(
        &router,
        &session(2),
        &route_request(frame_request(100_000), Duration::from_secs(1)),
    )
    .await;
    let route = pack.route.expect("abstention is a released route");
    assert_eq!(route.epistemic, Epistemic::Abstain);
    assert!(pack.frame.m2.is_empty());
}
