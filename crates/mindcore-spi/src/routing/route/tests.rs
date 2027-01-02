//! The operation's tests: the substrate's parity and halt, the release
//! re-verification after the provider call, the five named degrades, trimming,
//! the deliverable selection set and the released route.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use serde_json::json;
use spoke_operations::{SpokeReject, SpokeRejectCode};
use spoke_schemas::{MemoryRecallRequest, Principal};

use super::*;
use crate::frame::{assemble_session, FrameContent, FrameSnapshot, RuleSection, RuleSet};
use crate::retrieval::{
    ChannelReadiness, RetrievalCandidate, RetrievalInput, RetrievalReadiness, RetrievalResponse,
    VisibleSet,
};
use crate::routing::{RecallSelectionBudget, CONTRACT_DIGEST};
use crate::{PageVectors, VectorQuery};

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
        judge: None,
        router: None,
        policy_hook: None,
        prompt_extensions: &[],
        services: bare_services(),
    }
}

fn content() -> FrameContent {
    FrameContent {
        collection: "collection".into(),
        grant_snapshot: "grants".into(),
        knowledge_rev: 3,
        projection: Vec::new(),
        suppressed: Vec::new(),
        suppressed_reasons: std::collections::BTreeMap::new(),
        conflicts: Vec::new(),
        unanchored: Vec::new(),
        read_set: Vec::new(),
    }
}

fn release_refused() -> SpiError {
    SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::NotAuthorized,
        message: "knowledge scope not authorized".into(),
        details: None,
    })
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
    revoke: Arc<AtomicBool>,
    host_revoked: Arc<AtomicBool>,
    host_checks: Arc<AtomicUsize>,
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

    /// The release checkpoint: a revocation recorded during the provider call
    /// refuses the release, with no caller, capability or content named.
    async fn revalidate_release(&self) -> Result<(), SpiError> {
        if self.revoke.load(Ordering::SeqCst) {
            return Err(release_refused());
        }
        Ok(())
    }

    async fn revalidate_host_selections(
        &self,
        _selections: &[HostSelection],
    ) -> Result<(), SpiError> {
        self.host_checks.fetch_add(1, Ordering::SeqCst);
        if self.host_revoked.load(Ordering::SeqCst) {
            return Err(release_refused());
        }
        Ok(())
    }
}

struct Session {
    principal: Principal,
    rules: RuleSet,
    candidates: Vec<RetrievalCandidate>,
    revoke: Arc<AtomicBool>,
    host_revoked: Arc<AtomicBool>,
    host_checks: Arc<AtomicUsize>,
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
            revoke: self.revoke.clone(),
            host_revoked: self.host_revoked.clone(),
            host_checks: self.host_checks.clone(),
        }))
    }
}

struct CountingRouter {
    identity: RouterIdentity,
    max_input_tokens: usize,
    grammar_constrained: bool,
    revoke: Option<Arc<AtomicBool>>,
    delay: Option<Duration>,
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
            grammar_constrained: true,
            revoke: None,
            delay: None,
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

    fn without_grammar(mut self) -> Self {
        self.grammar_constrained = false;
        self
    }

    fn with_digest(mut self, contract_digest: String) -> Self {
        self.identity.contract_digest = contract_digest;
        self
    }

    /// Take this long to answer, so a deadline can elapse before the reply.
    fn slow(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self
    }

    /// Revoke the session's release grant from inside the provider call.
    fn revoking_on_call(mut self, revoke: Arc<AtomicBool>) -> Self {
        self.revoke = Some(revoke);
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
            supports_grammar_constrained_json: self.grammar_constrained,
        }
    }

    async fn route(&self, prompt: RoutingPrompt<'_>) -> Result<String, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.seen.lock().expect("seen envelope") = Some(prompt.envelope.to_string());
        if let Some(revoke) = &self.revoke {
            revoke.store(true, Ordering::SeqCst);
        }
        if let Some(delay) = self.delay {
            std::thread::sleep(delay);
        }
        self.answer
            .lock()
            .expect("answer")
            .take()
            .expect("one answer per router")
    }
}

fn candidate(entry_id: &str, section_id: &str) -> RetrievalCandidate {
    RetrievalCandidate {
        collection: "collection".into(),
        entry_id: entry_id.into(),
        section_id: section_id.into(),
        score: 1.0,
        source_id: Some(format!("docs/{entry_id}.md")),
        quote_span: Some(json!({
            "byte_start": 0,
            "byte_end": 12,
            "span_digest": "0123456789abcdef0123456789abcdef",
        })),
        version: Some(1),
    }
}

fn session_with(candidates: Vec<RetrievalCandidate>) -> Session {
    Session {
        principal: serde_json::from_value(json!({
            "principal_id": "principal",
            "extensions": {}
        }))
        .expect("principal"),
        rules: empty_rules(),
        candidates,
        revoke: Arc::new(AtomicBool::new(false)),
        host_revoked: Arc::new(AtomicBool::new(false)),
        host_checks: Arc::new(AtomicUsize::new(0)),
    }
}

fn session(candidates: usize) -> Session {
    session_with(
        (0..candidates)
            .map(|index| candidate(&format!("doc.{index}"), "note"))
            .collect(),
    )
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

fn host_group() -> RecallGroup<'static> {
    RecallGroup {
        prefix: "H",
        kind: RouteGroupKind::Structured,
        records: vec![RecallRecord {
            record_id: "mem_1".into(),
            revision: 1,
            anchor: json!({ "kind": "memory_record", "id": "mem_1" }),
            summary: "an open promise".into(),
            subitems: Some(2),
        }],
    }
}

async fn unpack(
    router: &dyn ActiveRecallRouter,
    session: &Session,
    request: &RouteRecallRequest<'_>,
) -> RoutedPack {
    route_session(session, request, None, router, bare_services())
        .await
        .expect("the operation answers a pack")
}

async fn frame_of(session: &Session, request: &RouteRecallRequest<'_>) -> MindFrame {
    assemble_session(session, &request.frame, request.now, None)
        .await
        .expect("the frame assembles")
}

fn prompt_tokens() -> usize {
    (str::len)(&task_prompt(
        PROMPT_SKELETON,
        CognitiveTaskKind::Route,
        None,
    ))
}

#[tokio::test]
async fn the_default_installs_no_router_and_refuses() {
    let caps = bare_caps();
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
    let selected: Vec<_> = pack
        .frame
        .m2
        .iter()
        .map(|item| match item {
            FrameItem::Knowledge { entry_id, .. } => entry_id.clone(),
            FrameItem::Memory { record_id, .. } => record_id.clone(),
        })
        .collect();
    assert_eq!(selected, ["doc.2", "doc.0"]);
    assert_eq!(pack.delivery, [Delivered::Ranked(0), Delivered::Ranked(1)]);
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
    let full = CountingRouter::answering(decision("grounded", json!([]), json!([{ "id": "R0" }])))
        .without_grammar();
    let request = route_request(frame_request(100_000), Duration::from_secs(1));
    let pack = unpack(&full, &session, &request).await;
    assert!(pack.route.is_some());
    let full_tokens = prompt_tokens() + (str::len)(&full.seen().expect("envelope"));

    // One unit under the full input: exactly the lowest-ranked candidate goes.
    let router =
        CountingRouter::answering(decision("grounded", json!([]), json!([{ "id": "R1" }])))
            .without_grammar()
            .with_budget(full_tokens - 1);
    let pack = unpack(&router, &session, &request).await;
    assert!(pack.route_degrade.is_none());
    let seen = router.seen().expect("envelope");
    assert_eq!(
        seen.matches("an admitted knowledge section").count(),
        2,
        "the lowest rank went: {seen}"
    );
    assert_eq!(pack.frame.m2.len(), 1);
    let FrameItem::Knowledge { entry_id, .. } = &pack.frame.m2[0] else {
        panic!("the ranked item is a knowledge candidate");
    };
    assert_eq!(entry_id, "doc.1");
}

#[tokio::test]
async fn the_input_limit_counts_the_instantiated_schema() {
    let session = session(3);
    let request = route_request(frame_request(100_000), Duration::from_secs(1));
    let answer = || decision("grounded", json!([]), json!([{ "id": "R0" }]));

    // A router that takes no schema is sent the prompt and the envelope only.
    let plain = CountingRouter::answering(answer()).without_grammar();
    let pack = unpack(&plain, &session, &request).await;
    assert!(pack.route.is_some());
    let budget = prompt_tokens() + (str::len)(&plain.seen().expect("envelope"));

    // At exactly that budget the unconstrained router still takes the whole
    // envelope: the limit is inclusive.
    let exact = CountingRouter::answering(answer())
        .without_grammar()
        .with_budget(budget);
    let pack = unpack(&exact, &session, &request).await;
    assert!(pack.route.is_some());
    assert_eq!(
        exact
            .seen()
            .expect("envelope")
            .matches("an admitted knowledge section")
            .count(),
        3,
        "the boundary itself is accepted"
    );

    // The same budget with a schema sent: its bytes are part of the provider
    // input, so this envelope cannot be served at all. A schema-blind check
    // would have accepted the whole envelope at this limit.
    let constrained = CountingRouter::answering(answer()).with_budget(budget);
    let pack = unpack(&constrained, &session, &request).await;
    assert_eq!(pack.route_degrade, Some(RouteDegrade::EnvelopeOverBudget));
    assert_eq!(
        constrained.calls(),
        0,
        "the route is dropped before the call"
    );
    assert_eq!(pack.frame.m2.len(), 3, "the un-routed pack is whole");
}

#[tokio::test]
async fn an_envelope_that_cannot_be_trimmed_drops_the_route_before_the_call() {
    let mut request = route_request(frame_request(100_000), Duration::from_secs(1));
    request.routing.groups.push(host_group());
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
async fn a_revocation_during_the_router_call_refuses_the_release() {
    let revoke = Arc::new(AtomicBool::new(false));
    let mut session = session(2);
    session.revoke = revoke.clone();
    let router =
        CountingRouter::answering(decision("grounded", json!([]), json!([{ "id": "R0" }])))
            .revoking_on_call(revoke);
    let error = route_session(
        &session,
        &route_request(frame_request(100_000), Duration::from_secs(1)),
        None,
        &router,
        bare_services(),
    )
    .await
    .expect_err("the revoked release refuses");

    assert_eq!(router.calls(), 1);
    let SpiError::Settlement(reject) = error else {
        panic!("a settlement refusal, not {error:?}");
    };
    assert_eq!(reject.code, SpokeRejectCode::NotAuthorized);
    assert_eq!(reject.message, "knowledge scope not authorized");
    assert!(reject.details.is_none());
}

#[tokio::test]
async fn a_revocation_during_a_failed_router_call_refuses_the_release() {
    let revoke = Arc::new(AtomicBool::new(false));
    let mut session = session(2);
    session.revoke = revoke.clone();
    let router =
        CountingRouter::failing(SpiError::ReasonerFailed("down".into())).revoking_on_call(revoke);
    let error = route_session(
        &session,
        &route_request(frame_request(100_000), Duration::from_secs(1)),
        None,
        &router,
        bare_services(),
    )
    .await
    .expect_err("a degraded route is still a release, and it was revoked");

    let SpiError::Settlement(reject) = error else {
        panic!("a settlement refusal, not {error:?}");
    };
    assert_eq!(reject.code, SpokeRejectCode::NotAuthorized);
}

#[tokio::test]
async fn a_host_only_route_delivers_the_admitted_record() {
    let mut request = route_request(frame_request(100_000), Duration::from_secs(1));
    request.routing.groups.push(host_group());
    let router =
        CountingRouter::answering(decision("grounded", json!([]), json!([{ "id": "H0" }])));
    let pack = unpack(&router, &session(3), &request).await;

    assert!(pack.route_degrade.is_none());
    assert!(pack.route.is_some());
    assert!(pack.frame.m2.is_empty(), "no ranked item was selected");
    assert_eq!(pack.delivery, [Delivered::Host(0)]);
    assert_eq!(
        pack.host_selections,
        [HostSelection {
            prefix: "H".into(),
            record_id: "mem_1".into(),
            revision: 1,
            anchor: json!({ "kind": "memory_record", "id": "mem_1" }),
            summary: "an open promise".into(),
            subitems: Vec::new(),
        }]
    );
}

#[tokio::test]
async fn a_mixed_route_delivers_ranked_items_and_host_records() {
    let mut request = route_request(frame_request(100_000), Duration::from_secs(1));
    request.routing.groups.push(host_group());
    let router = CountingRouter::answering(decision(
        "grounded",
        json!([]),
        json!([{ "id": "R1" }, { "id": "H0", "items": [1] }]),
    ));
    let pack = unpack(&router, &session(3), &request).await;

    assert!(pack.route_degrade.is_none());
    assert_eq!(pack.delivery, [Delivered::Ranked(0), Delivered::Host(0)]);
    assert_eq!(pack.frame.m2.len(), 1, "the ranked selection only");
    let FrameItem::Knowledge { entry_id, .. } = &pack.frame.m2[0] else {
        panic!("the ranked item is a knowledge candidate");
    };
    assert_eq!(entry_id, "doc.1");
    assert_eq!(
        pack.host_selections,
        [HostSelection {
            prefix: "H".into(),
            record_id: "mem_1".into(),
            revision: 1,
            anchor: json!({ "kind": "memory_record", "id": "mem_1" }),
            summary: "an open promise".into(),
            subitems: vec![1],
        }]
    );
}

#[tokio::test]
async fn host_subitems_keep_the_selection_order_and_a_repeated_handle_is_delivered_once() {
    let mut request = route_request(frame_request(100_000), Duration::from_secs(1));
    request.routing.groups.push(host_group());
    let router = CountingRouter::answering(decision(
        "grounded",
        json!([]),
        json!([{ "id": "H0", "items": [1] }, { "id": "H0", "items": [0, 1] }]),
    ));
    let pack = unpack(&router, &session(2), &request).await;

    assert!(pack.route_degrade.is_none());
    assert_eq!(pack.host_selections.len(), 1);
    assert_eq!(pack.host_selections[0].subitems, [1, 0]);
    assert_eq!(pack.delivery, [Delivered::Host(0)]);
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
    assert!(pack.host_selections.is_empty());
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

#[tokio::test]
async fn trimming_never_empties_the_ranked_group() {
    // The budget fits an empty ranked group but not the one candidate, so
    // trimming would have to empty the group to fit.
    let empty =
        CountingRouter::answering(decision("abstain", json!([]), json!([]))).without_grammar();
    let request = route_request(frame_request(100_000), Duration::from_secs(1));
    let pack = unpack(&empty, &session(0), &request).await;
    assert!(pack.route.is_some());
    let budget = prompt_tokens() + (str::len)(&empty.seen().expect("envelope"));

    let router =
        CountingRouter::answering(decision("grounded", json!([]), json!([{ "id": "R0" }])))
            .without_grammar()
            .with_budget(budget);
    let pack = unpack(&router, &session(1), &request).await;

    assert_eq!(router.calls(), 0, "the route is dropped before the call");
    assert_eq!(pack.route_degrade, Some(RouteDegrade::EnvelopeOverBudget));
    assert!(pack.route.is_none());
    assert_eq!(pack.frame.m2.len(), 1, "the un-routed frame is whole");
}

#[tokio::test]
async fn the_operation_envelope_carries_no_stable_identifier() {
    let router =
        CountingRouter::answering(decision("grounded", json!([]), json!([{ "id": "R0" }])));
    let session = session_with(vec![
        candidate("ENTRY_MARKER_7f3", "SECTION_MARKER_9a1"),
        candidate("ENTRY_MARKER_7f4", "SECTION_MARKER_9a2"),
    ]);
    let pack = unpack(
        &router,
        &session,
        &route_request(frame_request(100_000), Duration::from_secs(1)),
    )
    .await;
    assert!(pack.route.is_some());
    let FrameItem::Knowledge { entry_id, .. } = &pack.frame.m2[0] else {
        panic!("the ranked item is a knowledge candidate");
    };
    assert_eq!(entry_id, "ENTRY_MARKER_7f3");

    let seen = router.seen().expect("envelope");
    for marker in [
        "ENTRY_MARKER_7f3",
        "ENTRY_MARKER_7f4",
        "SECTION_MARKER_9a1",
        "SECTION_MARKER_9a2",
        "collection",
        "note",
    ] {
        assert!(
            !seen.contains(marker),
            "{marker} leaked into the envelope: {seen}"
        );
    }
}

#[tokio::test]
async fn the_delivery_preserves_cross_group_selection_order() {
    let build = || {
        let mut request = route_request(frame_request(100_000), Duration::from_secs(1));
        request.routing.groups.push(host_group());
        request
    };
    let session = session(3);

    let host_first = CountingRouter::answering(decision(
        "grounded",
        json!([]),
        json!([
            { "id": "H0" },
            { "id": "R1" }
        ]),
    ));
    let pack = unpack(&host_first, &session, &build()).await;
    assert!(pack.route_degrade.is_none());
    assert_eq!(pack.delivery, [Delivered::Host(0), Delivered::Ranked(0)]);

    let ranked_first = CountingRouter::answering(decision(
        "grounded",
        json!([]),
        json!([
            { "id": "R1" },
            { "id": "H0" }
        ]),
    ));
    let pack = unpack(&ranked_first, &session, &build()).await;
    assert!(pack.route_degrade.is_none());
    assert_eq!(pack.delivery, [Delivered::Ranked(0), Delivered::Host(0)]);
}

#[tokio::test]
async fn a_zero_deadline_cannot_return_success() {
    let router =
        CountingRouter::answering(decision("grounded", json!([]), json!([{ "id": "R0" }])));
    let pack = unpack(
        &router,
        &session(2),
        &route_request(frame_request(100_000), Duration::ZERO),
    )
    .await;

    assert_eq!(pack.route_degrade, Some(RouteDegrade::DeadlineExceeded));
    assert!(pack.route.is_none());
    assert_eq!(router.calls(), 0, "an expired route calls no provider");
}

#[tokio::test]
async fn a_ready_result_after_the_deadline_is_not_accepted() {
    let router =
        CountingRouter::answering(decision("grounded", json!([]), json!([{ "id": "R0" }])))
            .slow(Duration::from_millis(5));
    let pack = unpack(
        &router,
        &session(2),
        &route_request(frame_request(100_000), Duration::from_millis(1)),
    )
    .await;

    assert_eq!(router.calls(), 1);
    assert_eq!(pack.route_degrade, Some(RouteDegrade::DeadlineExceeded));
    assert!(pack.route.is_none());
}

#[tokio::test]
async fn host_subitems_are_deduped_within_one_selection() {
    let mut request = route_request(frame_request(100_000), Duration::from_secs(1));
    request.routing.groups.push(host_group());
    let router = CountingRouter::answering(decision(
        "grounded",
        json!([]),
        json!([{ "id": "H0", "items": [1, 1, 0, 1] }]),
    ));
    let pack = unpack(&router, &session(2), &request).await;

    assert!(pack.route_degrade.is_none());
    assert_eq!(pack.host_selections[0].subitems, [1, 0]);
}

#[tokio::test]
async fn a_host_record_revoked_during_the_router_call_refuses_release() {
    let mut request = route_request(frame_request(100_000), Duration::from_secs(1));
    request.routing.groups.push(host_group());
    let session = session(2);
    let host_revoked = session.host_revoked.clone();
    let router =
        CountingRouter::answering(decision("grounded", json!([]), json!([{ "id": "H0" }])))
            .revoking_on_call(host_revoked);

    let error = route_session(&session, &request, None, &router, bare_services())
        .await
        .expect_err("a host record revoked during routing must refuse release");

    let SpiError::Settlement(reject) = error else {
        panic!("expected settlement refusal, got {error:?}");
    };
    assert_eq!(reject.code, SpokeRejectCode::NotAuthorized);
    assert_eq!(session.host_checks.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn empty_host_selections_skip_per_item_revalidation() {
    let request = route_request(frame_request(100_000), Duration::from_secs(1));
    let session = session(2);
    session.host_revoked.store(true, Ordering::SeqCst);
    let router =
        CountingRouter::answering(decision("grounded", json!([]), json!([{ "id": "R0" }])));

    let pack = unpack(&router, &session, &request).await;
    assert!(pack.route.is_some());
    assert!(pack.host_selections.is_empty());
    assert_eq!(session.host_checks.load(Ordering::SeqCst), 0);
}
