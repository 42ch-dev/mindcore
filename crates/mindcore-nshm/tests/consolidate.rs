//! Explicit consolidation, cursor/escalation parity and the optional backwards-compatible
//! extensions, driven through the Native Shell handle over real temporary authority roots.

use std::collections::VecDeque;
use std::future::Future;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mindcore_nshm::{
    AbsorbPendingInput, AccessModeKind, CaptureWriteRequest, CognitiveTaskKind,
    ConsolidateAnswerInput, ConsolidateInput, ConsolidateTargetKind, CreateMindOptions,
    EnsureSubjectInput, GrantIssueInput, MindHandle, MindcoreClient, OpenClientOptions,
    OpenModeKind, PromptExtensionInput, ReasonerStepKind, ReviewWriteRequest,
};
#[cfg(feature = "deliberation")]
use mindcore_nshm::{DeliberateEvidenceInput, DeliberateInput, DeliberateOutcomeKind};
use mindcore_runtime::{
    CognitiveTaskKind as RuntimeCognitiveTaskKind, PolicyDecision, PolicyHook, Reasoner,
    SettlementDraft, SpiError, StructuredReasonRequest,
};
use nsh_core::JsonValue;
use nsh_core::element::{Instance, JsError};
use serde_json::{Value, json};
use tempfile::TempDir;

const TENANT: &str = "tenant_one";
const OWNER: &str = "caller_one";
const MIND: &str = "mn_consolidate";
const SUBJECT: &str = "subject_one";
const ROLE_ENV: &str = "MINDCORE_NSHM_CONSOLIDATE_ROLE";
const ROOT_ENV: &str = "MINDCORE_NSHM_CONSOLIDATE_ROOT";

struct Host {
    _dir: TempDir,
    client: Instance<MindcoreClient>,
    handle: Instance<MindHandle>,
    carrier: String,
}

impl Host {
    async fn shutdown(self) {
        MindcoreClient::close(self.client.clone())
            .await
            .expect("fixture close releases its process claim");
    }
}

async fn open_with(
    root: &Path,
    mode: Option<OpenModeKind>,
    prompt_extensions: Option<Vec<PromptExtensionInput>>,
) -> Instance<MindcoreClient> {
    Instance::new(
        MindcoreClient::open(OpenClientOptions {
            authority_root: root.display().to_string(),
            tenant: TENANT.to_owned(),
            principal_id: OWNER.to_owned(),
            journal_dir: None,
            adoption_route: None,
            mode,
            settlement_policy: None,
            prompt_extensions,
        })
        .await
        .expect("the client opens"),
    )
}

async fn open_handle(client: &Instance<MindcoreClient>) -> Instance<MindHandle> {
    Instance::new(
        MindcoreClient::open_mind(client.clone(), MIND.to_owned())
            .await
            .expect("the handle opens"),
    )
}

async fn open_principal_with_mode(
    root: &Path,
    principal: &str,
    mode: Option<OpenModeKind>,
) -> (Instance<MindcoreClient>, Instance<MindHandle>) {
    let client = Instance::new(
        MindcoreClient::open(OpenClientOptions {
            authority_root: root.display().to_string(),
            tenant: TENANT.to_owned(),
            principal_id: principal.to_owned(),
            journal_dir: None,
            adoption_route: None,
            mode,
            settlement_policy: None,
            prompt_extensions: None,
        })
        .await
        .expect("the principal client opens"),
    );
    let handle = open_handle(&client).await;
    (client, handle)
}

async fn issue_grant_for(
    handle: &Instance<MindHandle>,
    principal: &str,
    capabilities: &[&str],
    context_ids: Option<Vec<String>>,
    key: &str,
) -> String {
    let shared_access = context_ids.as_ref().map(|_| false);
    MindHandle::issue_grant(
        handle.clone(),
        GrantIssueInput {
            principal_id: principal.to_owned(),
            capabilities: capabilities.iter().map(|cap| (*cap).to_owned()).collect(),
            context_ids,
            shared_access,
            subject_id: None,
            expires_at: None,
            idempotency_key: key.to_owned(),
        },
    )
    .await
    .expect("the grant issues")
    .grant_id
}

async fn owner_lists_escalation(root: &Path, escalation_id: &str) -> bool {
    let (client, handle) = open_principal_with_mode(root, OWNER, None).await;
    let listed = MindHandle::list_escalations(handle.clone())
        .await
        .expect("owner escalations list")
        .into_iter()
        .any(|view| view.escalation_id == escalation_id);
    handle.with_mut(|handle| handle.close());
    MindcoreClient::close(client)
        .await
        .expect("owner client closes");
    listed
}

fn install_providers(
    client: &Instance<MindcoreClient>,
    reasoner: Option<Arc<dyn Reasoner>>,
    policy: Option<Arc<dyn PolicyHook>>,
) {
    client.with_mut(|client| client.set_providers(reasoner, policy, None));
}

async fn host_with(prompt_extensions: Option<Vec<PromptExtensionInput>>) -> Host {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open_with(&root, None, prompt_extensions).await;
    let created = MindcoreClient::create_mind(
        client.clone(),
        Some(CreateMindOptions {
            mind_id: Some(MIND.to_owned()),
            display_name: None,
        }),
    )
    .await
    .expect("the Mind is created");
    let handle = open_handle(&client).await;
    MindHandle::ensure_subject(
        handle.clone(),
        EnsureSubjectInput {
            subject_id: SUBJECT.to_owned(),
        },
    )
    .await
    .expect("the subject registers");
    Host {
        _dir: dir,
        client,
        handle,
        carrier: created.carrier_entry_id,
    }
}

async fn host() -> Host {
    host_with(None).await
}

struct AutoPolicy;

impl PolicyHook for AutoPolicy {
    fn evaluate_settlement<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _draft: SettlementDraft<'life1>,
    ) -> Pin<Box<dyn Future<Output = Result<PolicyDecision, SpiError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { Ok(PolicyDecision::AutoSettle) })
    }
}

struct HoldingPolicy;

impl PolicyHook for HoldingPolicy {
    fn evaluate_settlement<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _draft: SettlementDraft<'life1>,
    ) -> Pin<Box<dyn Future<Output = Result<PolicyDecision, SpiError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            Ok(PolicyDecision::RequireHumanReview {
                reason: "a human must read this one".to_owned(),
            })
        })
    }
}

/// A reasoner that asserts its task kind and answers the queued replies in order.
struct ScriptedReasoner {
    task_kind: RuntimeCognitiveTaskKind,
    replies: Mutex<VecDeque<Value>>,
    calls: AtomicUsize,
}

impl ScriptedReasoner {
    fn new(task_kind: RuntimeCognitiveTaskKind, replies: Vec<Value>) -> Self {
        Self {
            task_kind,
            replies: Mutex::new(replies.into()),
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Reasoner for ScriptedReasoner {
    fn reason_structured<'life0, 'life1, 'async_trait>(
        &'life0 self,
        request: StructuredReasonRequest<'life1>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, SpiError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        assert_eq!(
            request.task_kind, self.task_kind,
            "the workflow dispatches its own cognitive task kind"
        );
        self.calls.fetch_add(1, Ordering::SeqCst);
        let reply = self
            .replies
            .lock()
            .expect("scripted reply queue")
            .pop_front()
            .expect("a scripted reply is queued for every provider call");
        Box::pin(async move { Ok(reply) })
    }
}

fn capture_input(key: &str, text: &str) -> CaptureWriteRequest {
    CaptureWriteRequest {
        idempotency_key: key.to_owned(),
        subject: SUBJECT.to_owned(),
        text: text.to_owned(),
        context: None,
        kind_hint: None,
        extensions: Some(json!({
            "mindcore": {
                "source_id": format!("docs/{key}"),
                "quote_span": { "start": 0, "end": text.len() },
            }
        })),
    }
}

async fn seed_record(handle: &Instance<MindHandle>, key: &str, text: &str) -> String {
    let captured = MindHandle::capture(handle.clone(), capture_input(key, text))
        .await
        .expect("the capture settles");
    let candidate_id = captured.candidate_ids[0].clone();
    let reviewed = MindHandle::review(
        handle.clone(),
        ReviewWriteRequest {
            idempotency_key: format!("review-{key}"),
            candidate_id,
            decision: json!({ "action": "promote" }),
        },
    )
    .await
    .expect("the candidate promotes");
    assert_eq!(reviewed.outcome, "promoted");
    reviewed.record_ids[0].clone()
}

async fn seed_pending(handle: &Instance<MindHandle>, key: &str, text: &str) -> String {
    let captured = MindHandle::capture(handle.clone(), capture_input(key, text))
        .await
        .expect("the capture leaves a pending candidate");
    captured.candidate_ids[0].clone()
}

fn belief_record(
    carrier: &str,
    context: &str,
    record_id: &str,
    evidence_id: &str,
    statement: &str,
) -> Value {
    json!({
        "kind": "belief",
        "order": 1,
        "record_id": record_id,
        "holder": {
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": carrier,
        },
        "target": {
            "carrier": {
                "kind": "knowledge_entry",
                "namespace": "mindcore",
                "id": carrier,
            },
            "target_id": "prop_consolidated",
            "kind": "proposition",
            "text": statement,
        },
        "assessor": {
            "kind": "principal",
            "namespace": "mindcore",
            "id": OWNER,
        },
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": [{
                "kind": "memory_record",
                "namespace": "mindcore",
                "id": evidence_id,
            }],
        },
        "assessment_context": { "context_id": context },
        "assessed_at": "2026-12-31T00:00:00Z",
        "effective_at": "2026-12-31T00:00:00Z",
        "view": "current",
        "q": {
            "value": 0.8,
            "assertion": "belief_attribution",
            "method": "two_witness_reports",
            "calibration": "uncalibrated",
        },
        "extensions": {},
    })
}

fn distill_item(record_id: &str) -> Value {
    json!({
        "action": "distill_knowledge",
        "canonical_name": "Silver birch",
        "summary": "silver birch bark is medicinal",
        "entry_type": "fact",
        "cited_record_ids": [record_id],
    })
}

fn consolidate_input(key: &str, target: ConsolidateTargetKind) -> ConsolidateInput {
    ConsolidateInput {
        idempotency_key: key.to_owned(),
        subject: SUBJECT.to_owned(),
        context: None,
        max_records: Some(32),
        target: Some(target),
        cursor: None,
    }
}

fn refused(error: JsError) -> (String, JsonValue) {
    let JsError::Fields(fields) = error else {
        panic!("expected a structured refusal, got {error:?}");
    };
    let mut code = None;
    let mut details = JsonValue::Null;
    for (name, value) in &fields.fields {
        match *name {
            "code" => code = value.as_str().map(str::to_owned),
            "details" => details = value.clone(),
            _ => {}
        }
    }
    (code.expect("a refusal code"), details)
}

fn assert_reason(error: JsError, expected_code: &str, reason: &str, retry_class: &str) {
    let (code, details) = refused(error);
    assert_eq!(code, expected_code, "details={details}");
    assert_eq!(details["reason"], reason, "details={details}");
    assert_eq!(details["retry_class"], retry_class, "details={details}");
}

#[tokio::test]
async fn consolidate_maps_the_report_and_replays_with_zero_provider_calls() {
    let host = host().await;
    let first_record = seed_record(&host.handle, "consolidate-seed-1", "silver birch bark").await;
    let second_record = seed_record(&host.handle, "consolidate-seed-2", "granite under moss").await;
    let reply = json!({
        "items": [
            distill_item(&first_record),
            {
                "action": "append_cognition",
                "cited_ids": [first_record],
                "record": belief_record(
                    &host.carrier,
                    MIND,
                    "cog_consolidate_1",
                    &first_record,
                    "silver birch is a tonic",
                ),
            },
            {
                "action": "escalate",
                "rationale": "the second record needs a human decision",
                "cited_ids": [&second_record],
            },
        ],
    });
    let reasoner = Arc::new(ScriptedReasoner::new(
        RuntimeCognitiveTaskKind::Consolidate,
        vec![reply],
    ));
    install_providers(
        &host.client,
        Some(reasoner.clone()),
        Some(Arc::new(AutoPolicy)),
    );
    let handle = open_handle(&host.client).await;
    let input = consolidate_input("consolidate-1", ConsolidateTargetKind::Both);

    let report = MindHandle::consolidate(handle.clone(), input.clone())
        .await
        .expect("consolidate settles the scripted verdict");
    assert!(!report.replayed);
    assert!(!report.has_more);
    assert!(report.next_cursor.is_none());
    assert_eq!(report.items.len(), 3);
    assert_eq!(report.settled_knowledge_ids.len(), 1);
    assert!(report.superseded_knowledge_ids.is_empty());
    assert_eq!(
        report.settled_cognition_ids,
        vec!["cog_consolidate_1".to_owned()]
    );
    assert_eq!(report.escalations.len(), 1);

    let distilled = report
        .items
        .iter()
        .find(|item| item.kind == "knowledge_distilled")
        .expect("a knowledge_distilled item");
    assert_eq!(
        distilled.entry_id.as_deref(),
        Some(report.settled_knowledge_ids[0].as_str())
    );
    assert_eq!(distilled.cited_record_ids, vec![first_record.clone()]);

    let appended = report
        .items
        .iter()
        .find(|item| item.kind == "cognition_appended")
        .expect("a cognition_appended item");
    assert_eq!(appended.record_id.as_deref(), Some("cog_consolidate_1"));
    assert_eq!(appended.cited_ids, vec![first_record]);

    let escalated = &report.escalations[0];
    assert_eq!(
        escalated.rationale,
        "the second record needs a human decision"
    );
    assert_eq!(escalated.cited_ids, vec![second_record]);
    assert_eq!(reasoner.calls(), 1);

    let replay = MindHandle::consolidate(handle.clone(), input)
        .await
        .expect("the same key replays the recorded report");
    assert!(replay.replayed);
    assert_eq!(replay.items.len(), report.items.len());
    assert_eq!(replay.settled_knowledge_ids, report.settled_knowledge_ids);
    assert_eq!(
        reasoner.calls(),
        1,
        "a replayed key calls the reasoner zero additional times"
    );
    drop(handle);
    host.shutdown().await;
}

#[tokio::test]
async fn consolidate_step_answers_a_verdict_and_carries_the_consolidate_prompt_extension() {
    let host = host_with(Some(vec![PromptExtensionInput {
        id: "acme.consolidate".to_owned(),
        title: "Acme consolidate".to_owned(),
        content: "CONSOLIDATE_EXTENSION_MARKER".to_owned(),
        task_kinds: Some(vec![CognitiveTaskKind::Consolidate]),
    }]))
    .await;
    let record_id = seed_record(&host.handle, "bridge-consolidate-seed", "silver birch bark").await;

    let step = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::consolidate_step(
            host.handle.clone(),
            consolidate_input("bridge-consolidate-1", ConsolidateTargetKind::Both),
        ),
    )
    .await
    .expect("consolidateStep answers within the guard")
    .expect("the first step is a needs step");
    assert_eq!(step.kind, ReasonerStepKind::Needs);
    let request = step.request.expect("a needs step carries its call");
    assert_eq!(request.task_kind, "consolidate");
    assert!(request.system_prompt.contains("[acme.consolidate]"));
    assert!(
        request
            .system_prompt
            .contains("CONSOLIDATE_EXTENSION_MARKER")
    );
    assert!(request.user_payload.contains("silver birch"));
    assert!(request.output_schema.is_object());
    assert!(step.result.is_none());
    assert!(step.error.is_none());

    let verdict = json!({ "items": [distill_item(&record_id)] });
    let mismatch = MindHandle::consolidate_answer(
        host.handle.clone(),
        ConsolidateAnswerInput {
            call_id: "call-wrong".to_owned(),
            verdict: verdict.clone(),
        },
    )
    .await
    .expect_err("a mismatched call id refuses");
    let (code, details) = refused(mismatch);
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "REASONER_CALL_MISMATCH");

    let finished = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::consolidate_answer(
            host.handle.clone(),
            ConsolidateAnswerInput {
                call_id: request.call_id,
                verdict,
            },
        ),
    )
    .await
    .expect("consolidateAnswer answers within the guard")
    .expect("the answered call finishes the run");
    assert_eq!(finished.kind, ReasonerStepKind::Finished);
    assert!(finished.error.is_none());
    let report = finished
        .result
        .expect("a finished consolidate carries its report");
    assert_eq!(report.settled_knowledge_ids.len(), 1);
    assert_eq!(report.items.len(), 1);
    assert_eq!(report.items[0].kind, "knowledge_distilled");
    host.shutdown().await;
}

#[tokio::test]
async fn shared_sqlite_consolidate_admits_cognition_and_refuses_knowledge_and_both() {
    if std::env::var(ROLE_ENV).ok().as_deref() == Some("writer") {
        let root = PathBuf::from(std::env::var(ROOT_ENV).expect("the writer root env"));
        let client = open_with(&root, None, None).await;
        assert_eq!(
            client
                .with(|client| client.access_mode())
                .expect("accessMode"),
            AccessModeKind::ReadWrite
        );
        println!("WRITER_READY");
        std::io::stdout().flush().expect("flush WRITER_READY");
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).expect("read command");
        MindcoreClient::close(client).await.expect("writer closes");
        return;
    }

    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let (carrier, record_id) = {
        let client = open_with(&root, None, None).await;
        let created = MindcoreClient::create_mind(
            client.clone(),
            Some(CreateMindOptions {
                mind_id: Some(MIND.to_owned()),
                display_name: None,
            }),
        )
        .await
        .expect("the Mind is created");
        let handle = open_handle(&client).await;
        MindHandle::ensure_subject(
            handle.clone(),
            EnsureSubjectInput {
                subject_id: SUBJECT.to_owned(),
            },
        )
        .await
        .expect("the subject registers");
        let record_id = seed_record(&handle, "shared-consolidate-seed", "silver birch bark").await;
        drop(handle);
        MindcoreClient::close(client).await.expect("owner closes");
        (created.carrier_entry_id, record_id)
    };

    let exe = std::env::current_exe().expect("current exe");
    let mut writer = Command::new(&exe)
        .arg("--exact")
        .arg("shared_sqlite_consolidate_admits_cognition_and_refuses_knowledge_and_both")
        .arg("--nocapture")
        .env(ROLE_ENV, "writer")
        .env(ROOT_ENV, &root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn writer");
    let mut stdout = BufReader::new(writer.stdout.take().expect("writer stdout"));
    let mut line = String::new();
    loop {
        line.clear();
        let read = stdout.read_line(&mut line).expect("read writer line");
        assert!(read > 0, "writer exited before READY");
        if line.trim() == "WRITER_READY" {
            break;
        }
    }

    let secondary = open_with(&root, Some(OpenModeKind::Auto), None).await;
    assert_eq!(
        secondary
            .with(|client| client.access_mode())
            .expect("accessMode"),
        AccessModeKind::SharedSqlite
    );
    let reply = json!({
        "items": [{
            "action": "append_cognition",
            "cited_ids": [record_id],
            "record": belief_record(
                &carrier,
                MIND,
                "cog_shared_sqlite",
                &record_id,
                "silver birch is a tonic",
            ),
        }],
    });
    let reasoner = Arc::new(ScriptedReasoner::new(
        RuntimeCognitiveTaskKind::Consolidate,
        vec![reply],
    ));
    install_providers(
        &secondary,
        Some(reasoner.clone()),
        Some(Arc::new(AutoPolicy)),
    );
    let handle = open_handle(&secondary).await;

    for target in [
        ConsolidateTargetKind::Knowledge,
        ConsolidateTargetKind::Both,
    ] {
        let key = format!("shared-refused-{}", format!("{target:?}").to_lowercase());
        let error = MindHandle::consolidate(handle.clone(), consolidate_input(&key, target))
            .await
            .expect_err("a publisher-less SharedSqlite handle refuses knowledge writes");
        assert_reason(error, "INTERNAL_ERROR", "READ_ONLY_SECONDARY", "retryable");
    }
    assert_eq!(
        reasoner.calls(),
        0,
        "the target guard refuses before any provider runs"
    );

    let report = MindHandle::consolidate(
        handle.clone(),
        consolidate_input("shared-cognition", ConsolidateTargetKind::Cognition),
    )
    .await
    .expect("cognition settles under a publisher-less SharedSqlite handle");
    assert!(report.settled_knowledge_ids.is_empty());
    assert_eq!(
        report.settled_cognition_ids,
        vec!["cog_shared_sqlite".to_owned()]
    );
    assert_eq!(report.items.len(), 1);
    assert_eq!(report.items[0].kind, "cognition_appended");
    assert_eq!(reasoner.calls(), 1);

    drop(handle);
    MindcoreClient::close(secondary)
        .await
        .expect("secondary closes");
    {
        let mut stdin = writer.stdin.take().expect("writer stdin");
        writeln!(stdin, "EXIT").expect("send EXIT");
        stdin.flush().expect("flush EXIT");
    }
    let status = writer.wait().expect("wait writer");
    assert!(status.success(), "writer exited with {status}");
}

#[tokio::test]
async fn absorb_pending_passes_through_cursor_and_skip_escalated_and_reports_next_cursor() {
    let host = host().await;
    let first_candidate = seed_pending(&host.handle, "pending-cursor-1", "hazel").await;
    let second_candidate = seed_pending(&host.handle, "pending-cursor-2", "rowan").await;
    let reasoner = Arc::new(ScriptedReasoner::new(
        RuntimeCognitiveTaskKind::Absorb,
        vec![
            json!({
                "action": "escalate",
                "rationale": "needs a human decision",
                "evidence_ids": [],
            }),
            json!({ "action": "promote", "evidence_ids": [] }),
        ],
    ));
    install_providers(
        &host.client,
        Some(reasoner.clone()),
        Some(Arc::new(AutoPolicy)),
    );
    let handle = open_handle(&host.client).await;

    let first = MindHandle::absorb_pending(
        handle.clone(),
        AbsorbPendingInput {
            idempotency_key: "sweep-cursor-1".to_owned(),
            subject: SUBJECT.to_owned(),
            context: None,
            max_candidates: Some(1),
            cursor: None,
            skip_escalated: Some(false),
        },
    )
    .await
    .expect("the first pending page answers");
    assert_eq!(first.items.len(), 1);
    assert_eq!(first.items[0].candidate_id, first_candidate);
    assert_eq!(first.items[0].outcome.state, "pending");
    assert_eq!(
        first.items[0]
            .escalation
            .as_ref()
            .map(|view| view.rationale.as_str()),
        Some("needs a human decision")
    );
    assert!(first.has_more);
    let cursor = first
        .next_cursor
        .clone()
        .expect("has_more reports nextCursor");
    assert!(!cursor.is_empty());
    assert_eq!(reasoner.calls(), 1);

    let second = MindHandle::absorb_pending(
        handle.clone(),
        AbsorbPendingInput {
            idempotency_key: "sweep-cursor-2".to_owned(),
            subject: SUBJECT.to_owned(),
            context: None,
            max_candidates: Some(2),
            cursor: Some(cursor),
            skip_escalated: Some(true),
        },
    )
    .await
    .expect("the continuation page answers");
    assert_eq!(second.items.len(), 1);
    assert_eq!(second.items[0].candidate_id, second_candidate);
    assert_eq!(second.items[0].outcome.state, "settled");
    assert!(!second.has_more);
    assert!(second.next_cursor.is_none());
    assert_eq!(reasoner.calls(), 2);

    let third = MindHandle::absorb_pending(
        handle.clone(),
        AbsorbPendingInput {
            idempotency_key: "sweep-cursor-3".to_owned(),
            subject: SUBJECT.to_owned(),
            context: None,
            max_candidates: Some(2),
            cursor: None,
            skip_escalated: Some(true),
        },
    )
    .await
    .expect("a skip-escalated sweep answers");
    assert!(
        third.items.is_empty(),
        "skipEscalated skips the durable escalated candidate: {:?}",
        third.items.len()
    );
    assert!(!third.has_more);
    assert!(third.next_cursor.is_none());
    assert_eq!(
        reasoner.calls(),
        2,
        "skipEscalated never asks the provider about the escalated candidate"
    );
    drop(handle);
    host.shutdown().await;
}

#[tokio::test]
async fn consolidate_human_review_escalation_lists_dismisses_and_exposes_its_draft() {
    let host = host().await;
    let record_id = seed_record(&host.handle, "held-seed", "silver birch bark").await;
    let reasoner = Arc::new(ScriptedReasoner::new(
        RuntimeCognitiveTaskKind::Consolidate,
        vec![json!({ "items": [distill_item(&record_id)] })],
    ));
    install_providers(&host.client, Some(reasoner), Some(Arc::new(HoldingPolicy)));
    let handle = open_handle(&host.client).await;

    let report = MindHandle::consolidate(
        handle.clone(),
        consolidate_input("held-1", ConsolidateTargetKind::Both),
    )
    .await
    .expect("a held consolidation still reports its escalations");
    assert!(report.settled_knowledge_ids.is_empty());
    assert_eq!(report.items.len(), 1);
    assert_eq!(report.items[0].kind, "escalated");
    assert_eq!(report.escalations.len(), 1);
    let escalation = &report.escalations[0];
    assert_eq!(escalation.rationale, "a human must read this one");
    assert_eq!(escalation.cited_ids, vec![record_id.clone()]);
    assert_eq!(
        escalation.proposed_action.as_deref(),
        Some("distill_knowledge")
    );
    let draft = escalation
        .proposed_draft
        .as_ref()
        .expect("a held proposal carries its draft");
    assert_eq!(draft["canonical_name"], json!("Silver birch"));

    let listed = MindHandle::list_escalations(handle.clone())
        .await
        .expect("listEscalations answers");
    assert_eq!(listed.len(), 1);
    let view = &listed[0];
    assert!(!view.escalation_id.is_empty());
    assert_eq!(view.kind, "consolidate");
    assert_eq!(view.subject_id, SUBJECT);
    assert!(view.candidate_id.is_none());
    assert!(view.candidate_revision.is_none());
    assert_eq!(view.rationale, "a human must read this one");
    assert_eq!(view.cited_ids, vec![record_id]);
    let listed_draft = view
        .proposed_draft
        .as_ref()
        .expect("listEscalations exposes proposedDraft");
    assert_eq!(listed_draft["canonical_name"], json!("Silver birch"));

    let dismissed = MindHandle::dismiss_escalation(handle.clone(), view.escalation_id.clone())
        .await
        .expect("dismissEscalation answers the dismissed marker");
    assert_eq!(dismissed.escalation_id, view.escalation_id);
    assert_eq!(dismissed.kind, "consolidate");
    assert_eq!(dismissed.rationale, view.rationale);
    assert!(dismissed.proposed_draft.is_some());

    let after = MindHandle::list_escalations(handle.clone())
        .await
        .expect("listEscalations answers after dismissal");
    assert!(after.is_empty(), "a dismissed escalation is hidden");
    let again = MindHandle::dismiss_escalation(handle.clone(), view.escalation_id.clone())
        .await
        .expect_err("a dismissed escalation is no longer found");
    let (code, _) = refused(again);
    assert_eq!(code, "NOT_FOUND");
    drop(handle);
    host.shutdown().await;
}

#[tokio::test]
async fn list_escalations_exposes_an_absorb_candidate_identity_and_dismisses_it() {
    let host = host().await;
    let candidate_id = seed_pending(&host.handle, "pending-esc", "hazel").await;
    let reasoner = Arc::new(ScriptedReasoner::new(
        RuntimeCognitiveTaskKind::Absorb,
        vec![json!({
            "action": "escalate",
            "rationale": "needs human attention",
            "evidence_ids": [],
        })],
    ));
    install_providers(&host.client, Some(reasoner), Some(Arc::new(AutoPolicy)));
    let handle = open_handle(&host.client).await;
    let report = MindHandle::absorb_pending(
        handle.clone(),
        AbsorbPendingInput {
            idempotency_key: "sweep-esc-1".to_owned(),
            subject: SUBJECT.to_owned(),
            context: None,
            max_candidates: Some(1),
            cursor: None,
            skip_escalated: None,
        },
    )
    .await
    .expect("the pending sweep answers");
    assert_eq!(report.items.len(), 1);
    let escalation = report.items[0]
        .escalation
        .as_ref()
        .expect("the escalated candidate carries its view");
    assert_eq!(escalation.candidate_id, candidate_id);
    assert_eq!(escalation.rationale, "needs human attention");

    let listed = MindHandle::list_escalations(handle.clone())
        .await
        .expect("listEscalations answers");
    assert_eq!(listed.len(), 1);
    let view = &listed[0];
    assert_eq!(view.kind, "absorb");
    assert_eq!(view.subject_id, SUBJECT);
    assert_eq!(view.candidate_id.as_deref(), Some(candidate_id.as_str()));
    assert!(view.candidate_revision.is_some());
    assert_eq!(view.rationale, "needs human attention");
    assert!(view.cited_ids.is_empty());
    assert!(view.proposed_draft.is_none());

    let dismissed = MindHandle::dismiss_escalation(handle.clone(), view.escalation_id.clone())
        .await
        .expect("dismissEscalation answers the dismissed marker");
    assert_eq!(dismissed.candidate_id, view.candidate_id);
    let after = MindHandle::list_escalations(handle.clone())
        .await
        .expect("listEscalations answers after dismissal");
    assert!(after.is_empty());
    drop(handle);
    host.shutdown().await;
}

#[tokio::test]
async fn dismiss_escalation_requires_unrestricted_review_and_writable_handle() {
    let host = host().await;
    let root = host._dir.path().join("authority");
    for index in 0..5 {
        seed_pending(&host.handle, &format!("reg5-pending-{index}"), "hazel").await;
    }
    let reasoner = Arc::new(ScriptedReasoner::new(
        RuntimeCognitiveTaskKind::Absorb,
        vec![
            json!({
                "action": "escalate",
                "rationale": "needs review",
                "evidence_ids": [],
            });
            5
        ],
    ));
    install_providers(&host.client, Some(reasoner), Some(Arc::new(AutoPolicy)));
    let handle = open_handle(&host.client).await;
    let report = MindHandle::absorb_pending(
        handle.clone(),
        AbsorbPendingInput {
            idempotency_key: "reg5-sweep".to_owned(),
            subject: SUBJECT.to_owned(),
            context: None,
            max_candidates: Some(10),
            cursor: None,
            skip_escalated: None,
        },
    )
    .await
    .expect("the absorb sweep answers");
    assert_eq!(report.items.len(), 5);
    let mut ids: Vec<String> = MindHandle::list_escalations(handle.clone())
        .await
        .expect("escalations list")
        .into_iter()
        .filter(|view| view.kind == "absorb")
        .map(|view| view.escalation_id)
        .collect();
    assert_eq!(ids.len(), 5);
    ids.sort();

    issue_grant_for(
        &host.handle,
        "caller_reg5_recall",
        &["recall"],
        None,
        "reg5-g-recall",
    )
    .await;
    issue_grant_for(
        &host.handle,
        "caller_reg5_context",
        &["recall", "review"],
        Some(vec!["ctx-a".to_owned()]),
        "reg5-g-context",
    )
    .await;
    issue_grant_for(
        &host.handle,
        "caller_reg5_review",
        &["review"],
        None,
        "reg5-g-review",
    )
    .await;
    issue_grant_for(
        &host.handle,
        "caller_reg5_admin",
        &["admin"],
        None,
        "reg5-g-admin",
    )
    .await;
    let recall_id = ids.pop().expect("recall escalation id");
    let context_id = ids.pop().expect("context escalation id");
    let review_id = ids.pop().expect("review escalation id");
    let admin_id = ids.pop().expect("admin escalation id");
    let read_only_id = ids.pop().expect("read-only escalation id");
    handle.with_mut(|handle| handle.close());
    host.handle.with_mut(|handle| handle.close());
    MindcoreClient::close(host.client.clone())
        .await
        .expect("owner client closes");

    // Recall-only must not dismiss.
    let (recall_client, recall_handle) =
        open_principal_with_mode(&root, "caller_reg5_recall", None).await;
    let error = MindHandle::dismiss_escalation(recall_handle.clone(), recall_id.clone())
        .await
        .expect_err("recall-only must not dismiss an escalation");
    let (code, _) = refused(error);
    assert_eq!(code, "NOT_AUTHORIZED");
    recall_handle.with_mut(|handle| handle.close());
    MindcoreClient::close(recall_client)
        .await
        .expect("recall client closes");
    assert!(
        owner_lists_escalation(&root, &recall_id).await,
        "a refused recall-only dismissal leaves the escalation in place"
    );

    // Context-restricted review must not dismiss.
    let (context_client, context_handle) =
        open_principal_with_mode(&root, "caller_reg5_context", None).await;
    let error = MindHandle::dismiss_escalation(context_handle.clone(), context_id.clone())
        .await
        .expect_err("context-restricted review must not dismiss an escalation");
    let (code, _) = refused(error);
    assert_eq!(code, "NOT_AUTHORIZED");
    context_handle.with_mut(|handle| handle.close());
    MindcoreClient::close(context_client)
        .await
        .expect("context client closes");
    assert!(
        owner_lists_escalation(&root, &context_id).await,
        "a refused context-restricted dismissal leaves the escalation in place"
    );

    // Unrestricted review alone dismisses.
    let (review_client, review_handle) =
        open_principal_with_mode(&root, "caller_reg5_review", None).await;
    let dismissed = MindHandle::dismiss_escalation(review_handle.clone(), review_id.clone())
        .await
        .expect("unrestricted review dismisses the escalation");
    assert_eq!(dismissed.escalation_id, review_id);
    review_handle.with_mut(|handle| handle.close());
    MindcoreClient::close(review_client)
        .await
        .expect("review client closes");

    // Unrestricted admin alone dismisses.
    let (admin_client, admin_handle) =
        open_principal_with_mode(&root, "caller_reg5_admin", None).await;
    let dismissed = MindHandle::dismiss_escalation(admin_handle.clone(), admin_id.clone())
        .await
        .expect("unrestricted admin dismisses the escalation");
    assert_eq!(dismissed.escalation_id, admin_id);
    admin_handle.with_mut(|handle| handle.close());
    MindcoreClient::close(admin_client)
        .await
        .expect("admin client closes");

    // A read-only handle refuses READ_ONLY_SECONDARY.
    let (read_only_client, read_only_handle) =
        open_principal_with_mode(&root, OWNER, Some(OpenModeKind::ReadOnly)).await;
    let error = MindHandle::dismiss_escalation(read_only_handle.clone(), read_only_id)
        .await
        .expect_err("a read-only handle must not dismiss an escalation");
    assert_reason(error, "INTERNAL_ERROR", "READ_ONLY_SECONDARY", "retryable");
    read_only_handle.with_mut(|handle| handle.close());
    MindcoreClient::close(read_only_client)
        .await
        .expect("read-only client closes");
}

#[cfg(feature = "deliberation")]
fn deliberate_input(carrier: &str, key: Option<&str>) -> DeliberateInput {
    DeliberateInput {
        target: json!({
            "carrier": { "kind": "knowledge_entry", "namespace": "mindcore", "id": carrier },
            "target_id": "prop_gate_closed",
            "kind": "proposition",
        }),
        evidence: vec![DeliberateEvidenceInput {
            id: "ev_test".to_owned(),
            text: "the gate test passed on this commit".to_owned(),
        }],
        timeout_ms: 5_000,
        idempotency_key: key.map(str::to_owned),
    }
}

#[cfg(feature = "deliberation")]
fn promote_verdict() -> Value {
    json!({
        "recommendation": { "kind": "promote", "target_kind": "belief" },
        "rationale": "the supplied evidence supports this belief",
        "evidence_ids": ["ev_test"],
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
                "description": "the supplied evidence supports this belief"
            }
        }
    })
}

#[cfg(feature = "deliberation")]
#[tokio::test]
async fn deliberate_idempotency_key_replays_with_zero_additional_provider_calls() {
    let host = host().await;
    let reasoner = Arc::new(ScriptedReasoner::new(
        RuntimeCognitiveTaskKind::Deliberate,
        vec![promote_verdict()],
    ));
    install_providers(
        &host.client,
        Some(reasoner.clone()),
        Some(Arc::new(AutoPolicy)),
    );
    let handle = open_handle(&host.client).await;
    let input = deliberate_input(&host.carrier, Some("deliberate-key-1"));

    let first = MindHandle::deliberate(handle.clone(), input.clone())
        .await
        .expect("the keyed deliberation settles");
    assert_eq!(first.outcome, DeliberateOutcomeKind::Settled);
    assert_eq!(reasoner.calls(), 1);

    let replay = MindHandle::deliberate(handle.clone(), input)
        .await
        .expect("the same key replays its recorded outcome");
    assert_eq!(replay.outcome, DeliberateOutcomeKind::Settled);
    assert_eq!(
        reasoner.calls(),
        1,
        "a replayed deliberation calls the reasoner zero additional times"
    );

    let mut changed = deliberate_input(&host.carrier, Some("deliberate-key-1"));
    changed.evidence[0].text = "changed evidence under the same key".to_owned();
    let conflict = MindHandle::deliberate(handle.clone(), changed)
        .await
        .expect_err("a changed request under the same key conflicts");
    let (code, _) = refused(conflict);
    assert_eq!(code, "IDEMPOTENCY_CONFLICT");
    drop(handle);
    host.shutdown().await;
}
