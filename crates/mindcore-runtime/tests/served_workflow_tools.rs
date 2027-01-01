#![cfg(feature = "serving")]
//! Track 3A CP-1: served WorkflowTools parity for the self-loop tools (AC-3).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use ed25519_dalek::SigningKey;
use serde_json::{json, Value};
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::spoke::entry::{activation, TenantRepos};
use mindcore_runtime::tools::{
    ABSORB, ABSORB_PENDING, CONSOLIDATE, DELIBERATE, READ_COGNITION, RECALL_CONTEXT,
};
use mindcore_runtime::{
    Capture, HostServices, MemoryCandidatesReviewDecision, MemorySubjectsEnsureRequest, Mind,
    MindProviders, MindStore, MindcoreServe, MindcoreSurface, ServeFaces, TenantAuthorities,
};
use mindcore_spi::{
    CognitiveTaskKind, PolicyDecision, PolicyHook, Reasoner, SettlementDraft, SpiError,
    StructuredReasonRequest,
};
use spoke_connect::core::derive_peer_id_from_ed25519_pubkey;
use spoke_connect::remote::{
    connect_remote_adapter, connect_responder, loopback_transport_pair, ConnectResponder,
    ConnectResponderOptions, MemoryAdmission, RemoteAdapter, RemoteAdapterOptions,
    RemoteAdapterState, RemoteIdentity,
};
use spoke_operations::{spoke_ok, spoke_reject, SpokeRejectCode, SpokeResult};
use spoke_schemas::{HostCapabilityManifest, Principal};

const TENANT: &str = "acme";
const OWNER: &str = "prn_served_owner";
const SUBJECT: &str = "subj_served";
const SPACE: &str = "mind_served_tools";
const DIALER_SEED: [u8; 32] = [0x42u8; 32];
const RESPONDER_SEED: [u8; 32] = [0xA7u8; 32];

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected Ok, got {reject:?}"),
    }
}

fn expect_reject_code<T: std::fmt::Debug>(
    result: SpokeResult<T>,
    code: SpokeRejectCode,
    context: &str,
) {
    match result {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, code, "{context}: {reject:?}");
        }
        SpokeResult::Ok(value) => panic!("{context}: expected Reject, got {value:?}"),
    }
}

fn principal() -> Principal {
    serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": { "mindcore": { "tenant": TENANT } },
    }))
    .expect("principal JSON matches the schema")
}

fn hello(host_id: &str, capabilities: &[&str]) -> HostCapabilityManifest {
    serde_json::from_value(json!({
        "schema_version": 1,
        "host_id": host_id,
        "roles": ["data-store"],
        "capabilities": capabilities,
        "namespaces": ["toy_world"],
        "extensions": {},
    }))
    .expect("manifest JSON matches the schema")
}

fn peer_id(seed: &[u8; 32]) -> String {
    derive_peer_id_from_ed25519_pubkey(&SigningKey::from_bytes(seed).verifying_key().to_bytes())
}

fn principal_admission() -> MemoryAdmission {
    let peer = peer_id(&DIALER_SEED);
    Arc::new(move |peered: &str| match peered == peer {
        true => spoke_ok(principal()),
        false => spoke_reject(
            SpokeRejectCode::NotAuthorized,
            format!("peer {peered} holds no workflow admission"),
            None,
        ),
    })
}

fn faces(manifest: HostCapabilityManifest, providers: MindProviders) -> ServeFaces {
    ServeFaces {
        manifest,
        memory: None,
        knowledge: false,
        history: false,
        adoption: None,
        principals: principal_admission(),
        principal_tenants: Arc::new(BTreeMap::from([(OWNER.to_string(), TENANT.to_string())])),
        providers,
        tools: Vec::new(),
    }
}

async fn surface(serve: &MindcoreServe, providers: MindProviders) -> MindcoreSurface {
    ok(serve.surface(faces(hello("runtime", &[]), providers)).await)
}

struct Session {
    adapter: Arc<RemoteAdapter>,
    responder: Arc<ConnectResponder>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.adapter.close();
        self.responder.close();
    }
}

async fn connect(surface: &MindcoreSurface, dialer_capabilities: &[&str]) -> Session {
    let pair = loopback_transport_pair();
    let dialer = peer_id(&DIALER_SEED);
    let responder_pubkey = SigningKey::from_bytes(&RESPONDER_SEED)
        .verifying_key()
        .to_bytes();
    let responder_peer_id = derive_peer_id_from_ed25519_pubkey(&responder_pubkey);
    let ports = surface.ports_for_session("1733020800000000000-1").await;
    let negotiation = Arc::clone(ports.negotiation());
    let responder = connect_responder(ConnectResponderOptions {
        transport: Arc::new(pair.server),
        identity: RemoteIdentity {
            seed: RESPONDER_SEED,
        },
        manifest: surface.manifest.clone(),
        allowlist: vec![dialer.clone()],
        peer_keys: HashMap::from([(
            dialer.clone(),
            SigningKey::from_bytes(&DIALER_SEED)
                .verifying_key()
                .to_bytes(),
        )]),
        ports: Some(Arc::new(ports)),
        assemble_view_policy: Some(mindcore_runtime::assemble_view_policy()),
        invoke_timeout_ms: Some(10_000),
    })
    .await;
    negotiation.bind(&responder);
    ok(surface.register(&responder));
    let adapter = connect_remote_adapter(RemoteAdapterOptions {
        transport: Arc::new(pair.client),
        local_identity: RemoteIdentity { seed: DIALER_SEED },
        local_manifest: hello("loopback-dialer", dialer_capabilities),
        remote_pubkey: responder_pubkey,
        allowlist: vec![responder_peer_id],
        invoke_timeout_ms: Some(10_000),
        capability_token: None,
    })
    .await
    .expect("signed loopback handshake must succeed");
    assert_eq!(adapter.state(), RemoteAdapterState::Established);
    Session { adapter, responder }
}

/// The host's reasoner: escalates absorb candidates whose text carries `ESCALATE`, promotes the
/// rest, distills knowledge from consolidation clusters, and answers `no_change` for cognition.
struct ScriptedReasoner {
    calls: AtomicUsize,
}

impl ScriptedReasoner {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Reasoner for ScriptedReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let payload: Value = serde_json::from_str(request.user_payload)
            .map_err(|error| SpiError::InvalidReasonerOutput(error.to_string()))?;
        match request.task_kind {
            CognitiveTaskKind::Absorb => {
                let text = payload["candidate"]["text"].as_str().unwrap_or_default();
                if text.contains("ESCALATE") {
                    Ok(json!({
                        "action": "escalate",
                        "rationale": "the candidate needs human review",
                        "evidence_ids": [],
                    }))
                } else {
                    Ok(json!({ "action": "promote", "evidence_ids": [] }))
                }
            }
            CognitiveTaskKind::Consolidate => {
                if payload["target"].as_str() == Some("cognition") {
                    return Ok(json!({ "items": [{ "action": "no_change" }] }));
                }
                let mut items = Vec::new();
                for cluster in payload["clusters"].as_array().into_iter().flatten() {
                    let record_ids: Vec<String> = cluster["record_ids"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                    if record_ids.is_empty() {
                        continue;
                    }
                    items.push(json!({
                        "action": "distill_knowledge",
                        "canonical_name": format!("Distilled {}", record_ids[0]),
                        "summary": format!("Stable distilled summary citing {} record(s).", record_ids.len()),
                        "entry_type": "fact",
                        "cited_record_ids": record_ids,
                    }));
                }
                if items.is_empty() {
                    items.push(json!({ "action": "no_change" }));
                }
                Ok(json!({ "items": items }))
            }
            other => Err(SpiError::ReasonerFailed(format!(
                "no scripted reply for {other:?}"
            ))),
        }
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

fn providers(reasoner: Option<Arc<dyn Reasoner>>) -> MindProviders {
    MindProviders {
        reasoner,
        policy_hook: Some(Arc::new(AutoPolicy)),
        ..MindProviders::default()
    }
}

fn capture_extensions(key: &str, text: &str) -> Value {
    json!({
        "mindcore": {
            "provenance_kind": "document_span",
            "source_id": format!("docs/{key}.md"),
            "quote_span": { "start": 0, "end": text.len() },
        }
    })
}

async fn capture_pending(handle: &Mind, text: &str, key: &str) -> String {
    let content = json!({ "text": text });
    let extensions = capture_extensions(key, text);
    let capture = Capture {
        subject: SUBJECT,
        context: None,
        content: &content,
        occurred_at: None,
        kind_hint: None,
        idempotency_key: key,
        extensions: Some(&extensions),
    };
    let captured = ok(handle.capture(&capture).await);
    let value = serde_json::to_value(&captured).expect("capture response serializes");
    value["result"]["candidate_ids"][0]
        .as_str()
        .expect("capture returned a candidate id")
        .to_owned()
}

async fn promote_candidate(handle: &Mind, candidate_id: &str, key: &str) -> String {
    let decision: MemoryCandidatesReviewDecision =
        serde_json::from_value(json!({ "action": "promote" })).expect("promote decision");
    let reviewed = ok(handle.review(candidate_id, &decision, key).await);
    let value = serde_json::to_value(&reviewed).expect("review response serializes");
    value["result"]["record_ids"][0]
        .as_str()
        .expect("review promoted a record")
        .to_owned()
}

struct Fixture {
    dir: TempDir,
    store: MindStore,
    tenants: Arc<TenantAuthorities>,
    repos: Arc<TenantRepos>,
    space_id: String,
}

impl Fixture {
    async fn open() -> Self {
        let dir = TempDir::new().expect("temp dir");
        let authorities = Arc::new(ok(
            TenantAuthorities::open(dir.path().join("authority")).await
        ));
        let tenant = ok(authorities.for_tenant(TENANT).await);
        ok(activation::activate(&tenant.connection).await);
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        ok(repos.for_tenant(TENANT).await);
        let store = MindStore::from_tenant(&tenant, HostServices::single_threaded());
        let created = ok(minds::create(
            &store,
            &CreateMind {
                mind_id: Some(MindId::new(SPACE)),
                display_name: Some("Served Workflow Tools".to_owned()),
                owner: CallerId::new(OWNER),
            },
        )
        .await);
        let space_id = created.id.as_str().to_owned();
        let handle = ok(Mind::open_authenticated(&store, principal(), &space_id, &repos).await);
        let ensure: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
            "space_id": space_id,
            "subject_id": SUBJECT,
        }))
        .expect("subject ensure request");
        ok(handle.ensure_subject(&ensure).await);
        Self {
            dir,
            store,
            tenants: authorities,
            repos,
            space_id,
        }
    }

    async fn open_owner(&self) -> Mind {
        ok(Mind::open_authenticated(&self.store, principal(), &self.space_id, &self.repos).await)
    }

    async fn seed_pending(&self, text: &str, key: &str) -> String {
        let handle = self.open_owner().await;
        capture_pending(&handle, text, key).await
    }

    async fn seed_record(&self, text: &str, key: &str) -> String {
        let handle = self.open_owner().await;
        let candidate = capture_pending(&handle, text, &format!("{key}-capture")).await;
        promote_candidate(&handle, &candidate, &format!("{key}-review")).await
    }

    fn serve(self) -> (TempDir, MindcoreServe) {
        let Self {
            dir,
            store,
            tenants,
            repos,
            ..
        } = self;
        (
            dir,
            ok(MindcoreServe::new(
                store,
                tenants,
                repos,
                false,
                |_targets| Ok(()),
            )),
        )
    }
}

fn tool_ids(surface: &MindcoreSurface) -> Vec<&str> {
    surface
        .manifest
        .tools
        .iter()
        .map(|tool| tool.capability_id.as_str())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reasoner_free_surface_omits_the_self_loop_tools() {
    let fixture = Fixture::open().await;
    let (_dir, serve) = fixture.serve();
    let surface = surface(&serve, providers(None)).await;
    assert_eq!(
        tool_ids(&surface),
        [RECALL_CONTEXT, ABSORB, READ_COGNITION],
        "a reasoner-free surface advertises exactly the base workflow tools"
    );
    assert!(!tool_ids(&surface).contains(&ABSORB_PENDING));
    assert!(!tool_ids(&surface).contains(&CONSOLIDATE));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reasoner_installed_surface_runs_absorb_pending_with_cursor_and_skip_escalated() {
    let fixture = Fixture::open().await;
    let space_id = fixture.space_id.clone();
    let escalated = fixture
        .seed_pending("ESCALATE first pending candidate", "pending-esc")
        .await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    fixture
        .seed_pending("SETTLE second pending candidate", "pending-set")
        .await;
    let reasoner = Arc::new(ScriptedReasoner::new());
    let provider: Arc<dyn Reasoner> = Arc::<ScriptedReasoner>::clone(&reasoner);
    let (_dir, serve) = fixture.serve();
    let surface = surface(&serve, providers(Some(provider))).await;
    let installed = tool_ids(&surface);
    assert!(
        installed.contains(&ABSORB_PENDING),
        "installed reasoner advertises absorb_pending: {installed:?}"
    );
    assert!(
        installed.contains(&CONSOLIDATE),
        "installed reasoner advertises consolidate: {installed:?}"
    );
    assert_eq!(
        installed.iter().copied().collect::<BTreeSet<_>>(),
        BTreeSet::from([
            RECALL_CONTEXT,
            ABSORB,
            ABSORB_PENDING,
            CONSOLIDATE,
            DELIBERATE,
            READ_COGNITION,
        ])
    );

    let session = connect(&surface, &[ABSORB_PENDING, CONSOLIDATE]).await;
    let first = ok(session
        .adapter
        .invoke_tool(
            ABSORB_PENDING,
            json!({
                "space_id": space_id,
                "subject_id": SUBJECT,
                "idempotency_key": "k1",
                "max_candidates": 1,
            }),
        )
        .await);
    assert_eq!(
        first["has_more"], true,
        "a second pending candidate remains"
    );
    let first_items = first["items"].as_array().expect("items array");
    assert_eq!(first_items.len(), 1);
    assert_eq!(first_items[0]["status"], "pending");
    assert_eq!(
        first_items[0]["escalation"]["candidate_id"],
        escalated.as_str(),
        "the scripted reasoner escalated the oldest candidate: {first}"
    );
    let cursor = first["next_cursor"]
        .as_str()
        .expect("has_more returns a next_cursor")
        .to_owned();

    let second = ok(session
        .adapter
        .invoke_tool(
            ABSORB_PENDING,
            json!({
                "space_id": space_id,
                "subject_id": SUBJECT,
                "idempotency_key": "k2",
                "max_candidates": 10,
                "cursor": cursor,
                "skip_escalated": true,
            }),
        )
        .await);
    assert_eq!(second["has_more"], false, "{second}");
    assert!(
        second.get("next_cursor").is_some(),
        "the output carries next_cursor"
    );
    assert!(second["next_cursor"].is_null());
    let second_items = second["items"].as_array().expect("items array");
    assert_eq!(second_items.len(), 1, "{second}");
    assert_eq!(
        second_items[0]["status"], "settled",
        "the second candidate settled: {second}"
    );
    assert!(
        second_items
            .iter()
            .all(|item| item["candidate_id"] != escalated.as_str()),
        "skip_escalated and the cursor skip the already-escalated head: {second}"
    );
    let calls_after_settle = reasoner.calls();

    let third = ok(session
        .adapter
        .invoke_tool(
            ABSORB_PENDING,
            json!({
                "space_id": space_id,
                "subject_id": SUBJECT,
                "idempotency_key": "k3",
                "max_candidates": 10,
                "skip_escalated": true,
            }),
        )
        .await);
    assert_eq!(
        third["items"].as_array().map(Vec::len),
        Some(0),
        "skip_escalated skips the durable escalation marker: {third}"
    );
    assert_eq!(third["has_more"], false);
    assert_eq!(
        reasoner.calls(),
        calls_after_settle,
        "a skipped escalation marker must not invoke the reasoner"
    );

    for (tool, args) in [
        (ABSORB_PENDING, json!({})),
        (
            ABSORB_PENDING,
            json!({ "subject_id": SUBJECT, "idempotency_key": "missing-space" }),
        ),
        (
            ABSORB_PENDING,
            json!({ "space_id": space_id, "idempotency_key": "missing-subject" }),
        ),
        (
            ABSORB_PENDING,
            json!({ "space_id": space_id, "subject_id": SUBJECT }),
        ),
        (CONSOLIDATE, json!({})),
        (
            CONSOLIDATE,
            json!({ "subject_id": SUBJECT, "idempotency_key": "missing-space" }),
        ),
        (
            CONSOLIDATE,
            json!({ "space_id": space_id, "idempotency_key": "missing-subject" }),
        ),
        (
            CONSOLIDATE,
            json!({ "space_id": space_id, "subject_id": SUBJECT }),
        ),
    ] {
        expect_reject_code(
            session.adapter.invoke_tool(tool, args).await,
            SpokeRejectCode::InvalidInput,
            &format!("{tool} malformed arguments"),
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reasoner_installed_surface_runs_consolidate_with_target_cursor_and_idempotency() {
    let fixture = Fixture::open().await;
    let space_id = fixture.space_id.clone();
    let record_a = fixture
        .seed_record("Shared fact alpha for consolidation.", "cons-a")
        .await;
    let record_b = fixture
        .seed_record("Shared fact beta for consolidation.", "cons-b")
        .await;
    let reasoner = Arc::new(ScriptedReasoner::new());
    let provider: Arc<dyn Reasoner> = Arc::<ScriptedReasoner>::clone(&reasoner);
    let (_dir, serve) = fixture.serve();
    let surface = surface(&serve, providers(Some(provider))).await;
    let session = connect(&surface, &[CONSOLIDATE]).await;

    let first = ok(session
        .adapter
        .invoke_tool(
            CONSOLIDATE,
            json!({
                "space_id": space_id,
                "subject_id": SUBJECT,
                "idempotency_key": "c1",
                "max_records": 1,
                "target": "knowledge",
            }),
        )
        .await);
    for field in [
        "items",
        "settled_knowledge_ids",
        "superseded_knowledge_ids",
        "settled_cognition_ids",
        "escalations",
        "has_more",
        "replayed",
        "next_cursor",
    ] {
        assert!(
            first.get(field).is_some(),
            "consolidate report carries {field}: {first}"
        );
    }
    assert_eq!(first["replayed"], false);
    assert_eq!(
        first["has_more"], true,
        "a second live record remains: {first}"
    );
    assert_eq!(
        first["settled_knowledge_ids"].as_array().map(Vec::len),
        Some(1),
        "{first}"
    );
    let cursor = first["next_cursor"]
        .as_str()
        .expect("has_more returns a next_cursor")
        .to_owned();

    let second_args = json!({
        "space_id": space_id,
        "subject_id": SUBJECT,
        "idempotency_key": "c2",
        "max_records": 32,
        "target": "cognition",
        "cursor": cursor,
    });
    let second = ok(session
        .adapter
        .invoke_tool(CONSOLIDATE, second_args.clone())
        .await);
    assert_eq!(second["replayed"], false, "{second}");
    assert_eq!(second["has_more"], false, "{second}");
    assert!(
        second["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["kind"] == "no_change")),
        "a cognition target reaches the scripted no_change reply: {second}"
    );
    let calls_after_cognition = reasoner.calls();

    let replay = ok(session.adapter.invoke_tool(CONSOLIDATE, second_args).await);
    assert_eq!(replay["replayed"], true, "{replay}");
    assert_eq!(
        reasoner.calls(),
        calls_after_cognition,
        "same-key replay must not invoke the reasoner"
    );
    assert_eq!(
        replay["settled_knowledge_ids"],
        second["settled_knowledge_ids"]
    );

    let both = ok(session
        .adapter
        .invoke_tool(
            CONSOLIDATE,
            json!({
                "space_id": space_id,
                "subject_id": SUBJECT,
                "idempotency_key": "c3",
                "max_records": 32,
                "target": "both",
            }),
        )
        .await);
    assert_eq!(both["replayed"], false, "{both}");
    assert!(
        both["items"].as_array().is_some_and(|items| items
            .iter()
            .any(|item| item["kind"] == "knowledge_distilled")),
        "target both distills knowledge: {both}"
    );
    let cited: Vec<&str> = both["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["cited_record_ids"].as_array())
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        cited.contains(&record_a.as_str()) && cited.contains(&record_b.as_str()),
        "both live records are cited across the distillation: {both}"
    );
}
