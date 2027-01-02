//! Black-box safety and read-purity contract suite for the v0.7.0 self-loop convergence
//! (Track 2A, AC-1..AC-8): findings 001, 002, 003, 007, 008, 009, 010, 012, 013, 014, 018, 026.
//!
//! Every test drives a real temporary SQLite `MindStore` through the public `mindcore-runtime`
//! API and asserts only public outputs, persisted row counts, and durable markers.

use std::collections::BTreeSet;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_base::vectors::cosine;
use mindcore_runtime::journal_dir;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::spoke::MemoryWorkflowBinding;
use mindcore_runtime::{
    workflow_reject, AbsorbCandidateOutcome, AbsorbPendingReport, AbsorbPendingRequest, AccessMode,
    Capture, CognitionTarget, ConsolidateItemOutcome, ConsolidateRequest, ConsolidateTarget,
    Deliberation, Embedder, EmbeddingIdentity, Evidence, HumanReviewPolicy, KnowledgeEntry,
    KnowledgeReadPlan, MemoryCandidatesDismissRequest, MemoryCandidatesReviewDecision,
    MemoryCaptureRequest, MemoryGrantsGrantRequest, MemoryGrantsRevokeRequest,
    MemoryRecordsCreateRequest, MemoryRecordsGetRequest, MemoryRecordsUpdateRequest,
    MemorySpacesFreezeRequest, MemorySubjectsEnsureRequest, MemorySubjectsFenceRequest, Mind,
    MindCapabilities, MindEscalation, MindProviders, MindStore, OpenMode, Principal, Reasoner,
    Recall, SpiError, SpiMindWorkflows, SpokeReject, SpokeRejectCode, SpokeResult,
    StructuredReasonRequest, READ_ONLY_SECONDARY,
};
use mindcore_spi::{ConsolidateProposal, ConsolidateSnapshot};
use serde_json::{json, Value};
use tempfile::TempDir;

const OWNER: &str = "caller_safety_owner";
const AGENT: &str = "caller_safety_agent";
const SUBJECT: &str = "subj_safety";
const SUBJECT_ALT: &str = "subj_safety_alt";

// ---------------------------------------------------------------------------
// Result and JSON helpers
// ---------------------------------------------------------------------------

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected Ok, got {reject:?}"),
    }
}

fn reject_of<T>(result: SpokeResult<T>) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("expected Reject"),
    }
}

fn details_str<'a>(reject: &'a SpokeReject, key: &str) -> Option<&'a str> {
    reject
        .details
        .as_ref()
        .and_then(|details| details.get(key))
        .and_then(Value::as_str)
}

macro_rules! value_of {
    ($value:expr) => {
        serde_json::to_value($value).expect("value serializes")
    };
}

fn write_lint_failed(reject: &SpokeReject) {
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{reject:?}");
    assert_eq!(
        details_str(reject, "code"),
        Some("WRITE_LINT_FAILED"),
        "expected canonical WriteLint refusal: {reject:?}"
    );
}

// ---------------------------------------------------------------------------
// Store fixtures and request builders
// ---------------------------------------------------------------------------

struct Fixture {
    _dir: TempDir,
    db_path: PathBuf,
    journal: PathBuf,
    store: MindStore,
    space_id: String,
    mind_id: MindId,
}

async fn fixture() -> Fixture {
    let dir = TempDir::new().expect("tempdir");
    let journal = dir.path().join("journal");
    std::fs::create_dir_all(&journal).expect("journal root");
    let db_path = dir.path().join("mind.sqlite3");
    let store = MindStore::open(&db_path).await.expect("open MindStore");
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Self Loop Safety".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let space_id = created.id.as_str().to_owned();
    let owner = ok(Mind::open(&store, &CallerId::new(OWNER), &created.id).await);
    ensure_subject(&owner, &space_id, SUBJECT).await;
    Fixture {
        _dir: dir,
        db_path,
        journal,
        store,
        space_id,
        mind_id: created.id,
    }
}

async fn ensure_subject(handle: &Mind, space_id: &str, subject_id: &str) {
    let request: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": subject_id,
    }))
    .expect("ensure subject request");
    ok(handle.ensure_subject(&request).await);
}

async fn owner_handle(fixture: &Fixture) -> Mind {
    ok(Mind::open(&fixture.store, &CallerId::new(OWNER), &fixture.mind_id).await)
}

async fn writer_handle(fixture: &Fixture) -> Mind {
    ok(Mind::open(&fixture.store, &CallerId::new(OWNER), &fixture.mind_id).await)
        .with_journal_publisher(journal_dir(fixture.journal.clone()))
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

fn capture<'a>(
    subject: &'a str,
    context: Option<&'a str>,
    content: &'a Value,
    extensions: &'a Value,
    key: &'a str,
) -> Capture<'a> {
    Capture {
        subject,
        context,
        content,
        occurred_at: None,
        kind_hint: None,
        idempotency_key: key,
        extensions: Some(extensions),
    }
}

/// Capture one note and promote it immediately, returning the created Memory record id.
async fn capture_promote(
    handle: &Mind,
    subject: &str,
    context: Option<&str>,
    key: &str,
    text: &str,
) -> String {
    let content = json!({ "text": text });
    let ext = capture_extensions(key, text);
    let captured = ok(handle
        .capture(&capture(subject, context, &content, &ext, key))
        .await);
    let value = value_of!(&captured);
    let candidate_id = value["result"]["candidate_ids"][0]
        .as_str()
        .expect("captured candidate id")
        .to_owned();
    let decision: MemoryCandidatesReviewDecision =
        serde_json::from_value(json!({ "action": "promote" })).expect("promote decision");
    let reviewed = ok(handle
        .review(&candidate_id, &decision, &format!("rev-{key}"))
        .await);
    value_of!(&reviewed)["result"]["record_ids"][0]
        .as_str()
        .expect("promoted record id")
        .to_owned()
}

async fn create_shared_record(
    handle: &Mind,
    space_id: &str,
    subject: &str,
    key: &str,
    text: &str,
) -> String {
    let request: MemoryRecordsCreateRequest = serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": subject,
        "kind": "fact",
        "content": { "text": text },
        "scope": { "visibility": "shared" },
        "idempotency_key": key,
    }))
    .expect("record create request");
    let response = value_of!(&ok(handle.create_record(&request).await));
    response["result"]["record_id"]
        .as_str()
        .expect("created record id")
        .to_owned()
}

fn record_get_request(space_id: &str, record_id: &str) -> MemoryRecordsGetRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "record_id": record_id,
    }))
    .expect("record get request")
}

fn record_update_request(
    space_id: &str,
    record_id: &str,
    expected_revision: u64,
    text: &str,
    key: &str,
) -> MemoryRecordsUpdateRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "record_id": record_id,
        "content": { "text": text },
        "expected_revision": expected_revision,
        "idempotency_key": key,
    }))
    .expect("record update request")
}

fn grant_request(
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
        "shared_access": true,
        "idempotency_key": key,
    }))
    .expect("grant request")
}

fn grant_request_with_contexts(
    space_id: &str,
    principal_id: &str,
    capabilities: &[&str],
    context_ids: &[&str],
    key: &str,
) -> MemoryGrantsGrantRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "principal_id": principal_id,
        "capabilities": capabilities,
        "context_ids": context_ids,
        "shared_access": false,
        "idempotency_key": key,
    }))
    .expect("context-scoped grant request")
}

fn revoke_request(space_id: &str, grant_id: &str, key: &str) -> MemoryGrantsRevokeRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "grant_id": grant_id,
        "expected_revision": 1,
        "idempotency_key": key,
    }))
    .expect("revoke request")
}

fn freeze_request(space_id: &str, key: &str) -> MemorySpacesFreezeRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "expected_revision": 1,
        "idempotency_key": key,
    }))
    .expect("freeze request")
}

fn fence_request(space_id: &str, subject_id: &str, key: &str) -> MemorySubjectsFenceRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": subject_id,
        "action": "fence",
        "target": { "type": "subject" },
        "expected_revision": 1,
        "idempotency_key": key,
    }))
    .expect("fence request")
}

fn dismiss_request(
    space_id: &str,
    candidate_id: &str,
    key: &str,
) -> MemoryCandidatesDismissRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "candidate_id": candidate_id,
        "expected_revision": 1,
        "idempotency_key": key,
    }))
    .expect("dismiss request")
}

fn knowledge_entry(entry_id: &str, canonical_name: &str, summary: &str) -> KnowledgeEntry {
    serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": "fact",
        "canonical_name": canonical_name,
        "status": "confirmed",
        "body": { "summary": summary },
        "extensions": {},
        "revision": 1,
        "source_anchor": {
            "schema_version": 1,
            "source_id": format!("docs/{entry_id}.md"),
            "extensions": { "mindcore": {} },
        },
    }))
    .expect("valid fact knowledge entry")
}

fn live_entry_ids(entries: &[KnowledgeEntry]) -> BTreeSet<String> {
    entries.iter().map(|entry| entry.entry_id.clone()).collect()
}

fn extension_string(entry: &KnowledgeEntry, key: &str) -> Option<String> {
    fn find(value: &Value, key: &str) -> Option<String> {
        match value {
            Value::Object(map) => map
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| map.values().find_map(|item| find(item, key))),
            Value::Array(items) => items.iter().find_map(|item| find(item, key)),
            _ => None,
        }
    }
    let value = value_of!(entry);
    find(&value["extensions"], key)
}

fn distill_reply(cited_record_ids: &[String], supersedes: Option<&str>) -> Value {
    let mut item = json!({
        "action": "distill_knowledge",
        "canonical_name": "Distilled safety fact",
        "summary": "A distilled fact derived from admitted Memory records.",
        "entry_type": "fact",
        "cited_record_ids": cited_record_ids,
    });
    if let Some(old) = supersedes {
        item["supersedes_entry_id"] = json!(old);
    }
    json!({ "items": [item] })
}

fn belief_record(
    carrier_id: &str,
    context_id: &str,
    record_id: &str,
    evidence_ids: &[String],
    statement: &str,
) -> Value {
    let evidence: Vec<Value> = evidence_ids
        .iter()
        .map(|id| {
            json!({
                "kind": "memory_record",
                "namespace": "mindcore",
                "id": id,
            })
        })
        .collect();
    json!({
        "kind": "belief",
        "order": 1,
        "record_id": record_id,
        "holder": {
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": carrier_id,
        },
        "target": {
            "carrier": {
                "kind": "knowledge_entry",
                "namespace": "mindcore",
                "id": carrier_id,
            },
            "target_id": "prop_safety",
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
            "evidence": evidence,
        },
        "assessment_context": { "context_id": context_id },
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

fn cognition_target(carrier_id: &str, text: Option<&str>) -> CognitionTarget {
    let mut value = json!({
        "carrier": { "kind": "knowledge_entry", "namespace": "mindcore", "id": carrier_id },
        "target_id": "prop_safety",
        "kind": "proposition",
    });
    if let Some(text) = text {
        value["text"] = json!(text);
    }
    serde_json::from_value(value).expect("valid cognition target")
}

fn append_cognition_reply(
    carrier_id: &str,
    space_id: &str,
    record_id: &str,
    cited_id: &str,
    cited_kind: &str,
    statement: &str,
) -> Value {
    let mut record = belief_record(
        carrier_id,
        space_id,
        record_id,
        &[cited_id.to_owned()],
        statement,
    );
    record["basis"]["evidence"][0]["kind"] = json!(cited_kind);
    json!({
        "items": [{
            "action": "append_cognition",
            "record": record,
            "cited_ids": [cited_id],
        }]
    })
}

/// Seed one pending candidate, escalate it through `absorb_pending`, and return its escalation id.
async fn seed_absorb_escalation(fixture: &Fixture, key: &str) -> (String, String) {
    let owner = owner_handle(fixture).await;
    let text = format!("ESCALATE_ME {key} awaiting human review.");
    let content = json!({ "text": text });
    let ext = capture_extensions(key, &text);
    let captured = value_of!(&ok(owner
        .capture(&capture(
            SUBJECT,
            None,
            &content,
            &ext,
            &format!("{key}-cap")
        ))
        .await));
    let candidate_id = captured["result"]["candidate_ids"][0]
        .as_str()
        .expect("captured candidate id")
        .to_owned();
    let reasoner = Arc::new(ActionReasoner::new());
    let handle = owner_handle(fixture).await.with_providers(MindProviders {
        reasoner: Some(reasoner),
        ..MindProviders::default()
    });
    let report = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: key,
            cursor: None,
            skip_escalated: false,
        })
        .await);
    assert!(
        report
            .items
            .iter()
            .any(|item| item.candidate_id == candidate_id && item.escalation.is_some()),
        "the scripted absorb escalates the seeded candidate: {report:?}"
    );
    let listed = ok(handle.list_escalations().await);
    let escalation_id = listed
        .iter()
        .find(|escalation| escalation.candidate_id.as_deref() == Some(candidate_id.as_str()))
        .expect("absorb escalation is listed")
        .escalation_id
        .clone();
    (candidate_id, escalation_id)
}

async fn deliberate_settlement_writes(store: &MindStore, key: &str) -> (i64, i64) {
    let mut lease = store.connection().acquire().await.expect("conn");
    let markers: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_journal \
         WHERE op = 'mindcore.deliberate.escalation' AND idempotency_key = ?",
    )
    .bind(key)
    .fetch_one(&mut *lease)
    .await
    .expect("count deliberate escalation markers");
    let receipts: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_receipts \
         WHERE op = 'mindcore.deliberate' AND idempotency_key = ?",
    )
    .bind(key)
    .fetch_one(&mut *lease)
    .await
    .expect("count deliberate receipts");
    (markers, receipts)
}

fn promote_verdict() -> Value {
    json!({
        "recommendation": { "kind": "promote", "target_kind": "belief" },
        "rationale": "the supplied evidence carries the proposition state",
        "evidence_ids": ["ev_gate"],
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
            "basis": { "kind": "prior", "description": "the holder has always held the north gate" }
        }
    })
}

// ---------------------------------------------------------------------------
// Scripted providers
// ---------------------------------------------------------------------------

struct ReplyReasoner {
    reply: Value,
    calls: AtomicUsize,
    last_payload: Mutex<Option<String>>,
}

impl ReplyReasoner {
    fn new(reply: Value) -> Self {
        Self {
            reply,
            calls: AtomicUsize::new(0),
            last_payload: Mutex::new(None),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    #[allow(dead_code)]
    fn last_payload(&self) -> String {
        self.last_payload
            .lock()
            .expect("payload lock")
            .clone()
            .expect("reasoner payload recorded")
    }
}

#[async_trait]
impl Reasoner for ReplyReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.last_payload.lock().expect("payload lock") = Some(request.user_payload.to_owned());
        Ok(self.reply.clone())
    }
}

/// Absorb reasoner: `ESCALATE_ME` escalates, `SETTLE_ME` promotes.
struct ActionReasoner {
    calls: AtomicUsize,
}

impl ActionReasoner {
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
impl Reasoner for ActionReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let payload: Value = serde_json::from_str(request.user_payload).expect("payload JSON");
        let text = payload["candidate"]["text"].as_str().unwrap_or_default();
        if text.contains("ESCALATE_ME") {
            Ok(json!({
                "action": "escalate",
                "rationale": "ESCALATE_ME needs human review",
                "evidence_ids": [],
            }))
        } else {
            Ok(json!({
                "action": "promote",
                "evidence_ids": [],
            }))
        }
    }
}

struct CountingEmbedder {
    identity: EmbeddingIdentity,
    calls: AtomicUsize,
}

impl CountingEmbedder {
    fn new() -> Self {
        Self {
            identity: EmbeddingIdentity {
                provider_id: "test".to_owned(),
                model_id: "scripted".to_owned(),
                model_version: "1".to_owned(),
                dim: 4,
            },
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Embedder for CountingEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(texts.iter().map(|_| vec![1.0, 0.0, 0.0, 0.0]).collect())
    }
}

#[allow(clippy::large_enum_variant)]
enum Mutation {
    UpdateRecord {
        space_id: String,
        record_id: String,
        text: String,
    },
    UpdateKnowledge {
        space_id: String,
        entry: KnowledgeEntry,
        text: String,
    },
    RevokeGrant {
        space_id: String,
        grant_id: String,
    },
    Freeze {
        space_id: String,
    },
    Fence {
        space_id: String,
        subject_id: String,
    },
}

/// A reasoner that mutates the world during inference, before returning its scripted reply.
struct MutatingReasoner {
    handle: Mind,
    mutation: Mutation,
    reply: Value,
    calls: AtomicUsize,
}

impl MutatingReasoner {
    fn new(handle: Mind, mutation: Mutation, reply: Value) -> Self {
        Self {
            handle,
            mutation,
            reply,
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Reasoner for MutatingReasoner {
    async fn reason_structured(
        &self,
        _request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match &self.mutation {
            Mutation::UpdateRecord {
                space_id,
                record_id,
                text,
            } => {
                let update = record_update_request(
                    space_id,
                    record_id,
                    1,
                    text,
                    "mutate-record-during-inference",
                );
                ok(self.handle.update_record(&update).await);
            }
            Mutation::UpdateKnowledge {
                space_id,
                entry,
                text,
            } => {
                let mut updated = entry.clone();
                updated.body.summary = Some(text.clone());
                let outcome = ok(self
                    .handle
                    .knowledge_put(updated, Some(1), "mutate-knowledge-during-inference")
                    .await);
                assert_eq!(
                    outcome.entry.revision,
                    Some(2),
                    "the concurrent human knowledge edit advances the target revision"
                );
                let _ = space_id;
            }
            Mutation::RevokeGrant { space_id, grant_id } => {
                let revoke = revoke_request(space_id, grant_id, "mutate-revoke-during-inference");
                ok(self.handle.revoke_grant(&revoke).await);
            }
            Mutation::Freeze { space_id } => {
                let freeze = freeze_request(space_id, "mutate-freeze-during-inference");
                ok(self.handle.freeze(&freeze).await);
            }
            Mutation::Fence {
                space_id,
                subject_id,
            } => {
                let fence = fence_request(space_id, subject_id, "mutate-fence-during-inference");
                ok(self.handle.fence_subject(&fence).await);
            }
        }
        Ok(self.reply.clone())
    }
}

/// A reasoner whose first two concurrent calls block independently until the test releases each.
struct GatedReasoner {
    reply: Value,
    calls: AtomicUsize,
    entered: [tokio::sync::Notify; 2],
    release: [tokio::sync::Notify; 2],
}

impl GatedReasoner {
    fn new(reply: Value) -> Self {
        Self {
            reply,
            calls: AtomicUsize::new(0),
            entered: [tokio::sync::Notify::new(), tokio::sync::Notify::new()],
            release: [tokio::sync::Notify::new(), tokio::sync::Notify::new()],
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Reasoner for GatedReasoner {
    async fn reason_structured(
        &self,
        _request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        let index = self.calls.fetch_add(1, Ordering::SeqCst);
        if index < 2 {
            self.entered[index].notify_one();
            self.release[index].notified().await;
        }
        Ok(self.reply.clone())
    }
}

/// A reasoner whose first call blocks inside inference until the test releases it.
struct BlockingReasoner {
    reply: Value,
    calls: AtomicUsize,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl BlockingReasoner {
    fn new(reply: Value) -> Self {
        Self {
            reply,
            calls: AtomicUsize::new(0),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Reasoner for BlockingReasoner {
    async fn reason_structured(
        &self,
        _request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            self.entered.notify_one();
            self.release.notified().await;
        }
        Ok(self.reply.clone())
    }
}

// ---------------------------------------------------------------------------
// AC-1 (001 SEC-01): context-specific absorb candidate must not update Shared record
// ---------------------------------------------------------------------------

#[tokio::test]
async fn context_specific_absorb_candidate_escalates_instead_of_updating_shared_record() {
    let fixture = fixture().await;
    let writer = writer_handle(&fixture).await;
    let shared_id = create_shared_record(
        &writer,
        &fixture.space_id,
        SUBJECT,
        "shared-target-1",
        "Shared target content before mismatch.",
    )
    .await;

    // A context-specific candidate whose reasoner points at the Shared record.
    let mismatch_text = "Context-only candidate that tries to rewrite a Shared record.";
    let mismatch_reply = json!({
        "action": "update",
        "record_id": shared_id,
        "evidence_ids": [shared_id],
    });
    let mismatch_reasoner = Arc::new(ReplyReasoner::new(mismatch_reply));
    let mismatch_handle = owner_handle(&fixture).await.with_providers(MindProviders {
        reasoner: Some(mismatch_reasoner),
        ..MindProviders::default()
    });
    let content = json!({ "text": mismatch_text });
    let ext = capture_extensions("ctx-mismatch", mismatch_text);
    let outcomes = ok(mismatch_handle
        .absorb(&capture(
            SUBJECT,
            Some("ctx_private"),
            &content,
            &ext,
            "ctx-mismatch",
        ))
        .await);
    let candidate_id = match outcomes.as_slice() {
        [AbsorbCandidateOutcome::Pending { candidate_id }] => candidate_id.clone(),
        other => panic!("expected Pending escalation, got {other:?}"),
    };

    let stored = value_of!(&ok(writer
        .get_record(&record_get_request(&fixture.space_id, &shared_id))
        .await));
    assert_eq!(
        stored["record"]["content"]["text"].as_str(),
        Some("Shared target content before mismatch."),
        "the Shared record content must be unchanged"
    );
    assert_eq!(
        stored["record"]["revision"],
        json!(1),
        "the Shared record revision must be unchanged"
    );

    let escalations = ok(mismatch_handle.list_escalations().await);
    assert!(
        escalations.iter().any(|escalation| {
            escalation.candidate_id.as_deref() == Some(candidate_id.as_str())
                && escalation.subject_id == SUBJECT
        }),
        "the context-specific mismatch must leave a discoverable escalation: {escalations:?}"
    );

    // A Shared candidate targeting the same Shared record still updates successfully.
    let match_text = "Shared candidate updating the Shared record in place.";
    let match_reply = json!({
        "action": "update",
        "record_id": shared_id,
        "evidence_ids": [shared_id],
    });
    let match_reasoner = Arc::new(ReplyReasoner::new(match_reply));
    let match_handle = owner_handle(&fixture).await.with_providers(MindProviders {
        reasoner: Some(match_reasoner),
        ..MindProviders::default()
    });
    let content = json!({ "text": match_text });
    let ext = capture_extensions("shared-match", match_text);
    let outcomes = ok(match_handle
        .absorb(&capture(SUBJECT, None, &content, &ext, "shared-match"))
        .await);
    assert!(
        matches!(
            outcomes.as_slice(),
            [AbsorbCandidateOutcome::Settled { record_ids, .. }] if record_ids == &vec![shared_id.clone()]
        ),
        "a placement-matching update must still settle: {outcomes:?}"
    );
    let stored = value_of!(&ok(writer
        .get_record(&record_get_request(&fixture.space_id, &shared_id))
        .await));
    assert_eq!(
        stored["record"]["content"]["text"].as_str(),
        Some(match_text),
        "the matching update writes the candidate content"
    );
    assert_eq!(stored["record"]["revision"], json!(2));
}

// ---------------------------------------------------------------------------
// AC-2 (002 SEC-02): no cross-scope widening on consolidate; stamped visibility; no cross-subject supersede
// ---------------------------------------------------------------------------

#[tokio::test]
async fn context_restricted_memory_cannot_be_widened_into_mind_wide_knowledge() {
    let fixture = fixture().await;
    let owner = owner_handle(&fixture).await;
    let restricted_text = "Private context-only operational note for room spruce.";
    let record_id = capture_promote(
        &owner,
        SUBJECT,
        Some("ctx_private"),
        "ctx-restricted-memory",
        restricted_text,
    )
    .await;
    let reply = distill_reply(std::slice::from_ref(&record_id), None);
    let reasoner = Arc::new(ReplyReasoner::new(reply));
    let handle = owner_handle(&fixture).await.with_providers(MindProviders {
        reasoner: Some(reasoner),
        ..MindProviders::default()
    });
    let before_live = live_entry_ids(&ok(handle.knowledge_list().await));

    let report = ok(handle
        .consolidate(&ConsolidateRequest {
            subject_id: SUBJECT,
            context: None,
            max_records: 32,
            target: ConsolidateTarget::Knowledge,
            idempotency_key: "consolidate-restricted-widening",
            cursor: None,
        })
        .await);
    assert!(
        report.settled_knowledge_ids.is_empty(),
        "restricted Memory must never settle Mind-wide Knowledge: {report:?}"
    );
    assert!(
        report
            .items
            .iter()
            .any(|item| matches!(item, ConsolidateItemOutcome::Escalated { .. })),
        "the widening attempt must be reported as Escalated: {:?}",
        report.items
    );
    assert!(
        report.escalations.iter().any(|escalation| {
            escalation.cited_ids.contains(&record_id) && !escalation.rationale.trim().is_empty()
        }),
        "the escalation carries a rationale and the cited record: {:?}",
        report.escalations
    );
    assert_eq!(
        live_entry_ids(&ok(handle.knowledge_list().await)),
        before_live,
        "no new Knowledge entry may be written for restricted Memory"
    );
    assert_eq!(report.next_cursor, None);
}

#[tokio::test]
async fn allowed_distillation_stamps_subject_and_visibility_extensions() {
    let fixture = fixture().await;
    let owner = owner_handle(&fixture).await;
    let record_id = capture_promote(
        &owner,
        SUBJECT,
        None,
        "shared-memory-distill",
        "Shared operational fact that may be distilled into Mind-wide Knowledge.",
    )
    .await;
    let reasoner = Arc::new(ReplyReasoner::new(distill_reply(&[record_id], None)));
    let handle = owner_handle(&fixture).await.with_providers(MindProviders {
        reasoner: Some(reasoner),
        ..MindProviders::default()
    });

    let report = ok(handle
        .consolidate(&ConsolidateRequest {
            subject_id: SUBJECT,
            context: None,
            max_records: 32,
            target: ConsolidateTarget::Knowledge,
            idempotency_key: "consolidate-stamp-extension",
            cursor: None,
        })
        .await);
    let entry_id = report
        .settled_knowledge_ids
        .first()
        .expect("distilled entry id")
        .clone();
    let entry = ok(handle.knowledge_get(&entry_id, None).await);
    assert_eq!(
        extension_string(&entry, "consolidated_subject_id"),
        Some(SUBJECT.to_owned()),
        "distilled Knowledge must stamp consolidated_subject_id"
    );
    assert_eq!(
        extension_string(&entry, "consolidated_visibility"),
        Some("shared".to_owned()),
        "distilled Knowledge must stamp consolidated_visibility"
    );
}

#[tokio::test]
async fn subject_b_cannot_supersede_subject_a_distilled_knowledge() {
    let fixture = fixture().await;
    let owner = owner_handle(&fixture).await;
    ensure_subject(&owner, &fixture.space_id, SUBJECT_ALT).await;
    let record_a = capture_promote(
        &owner,
        SUBJECT,
        None,
        "subject-a-record",
        "Subject A shared fact that becomes its distilled Knowledge.",
    )
    .await;
    let reasoner_a = Arc::new(ReplyReasoner::new(distill_reply(&[record_a], None)));
    let handle_a = owner_handle(&fixture).await.with_providers(MindProviders {
        reasoner: Some(reasoner_a),
        ..MindProviders::default()
    });
    let report_a = ok(handle_a
        .consolidate(&ConsolidateRequest {
            subject_id: SUBJECT,
            context: None,
            max_records: 32,
            target: ConsolidateTarget::Knowledge,
            idempotency_key: "subject-a-distill",
            cursor: None,
        })
        .await);
    let entry_a_id = report_a
        .settled_knowledge_ids
        .first()
        .expect("subject A distilled entry")
        .clone();
    let entry_a_before = ok(handle_a.knowledge_get(&entry_a_id, None).await);
    assert_eq!(entry_a_before.revision, Some(1));

    let record_b = capture_promote(
        &owner,
        SUBJECT_ALT,
        None,
        "subject-b-record",
        "Subject B shared fact attempting to replace Subject A's entry.",
    )
    .await;
    let reasoner_b = Arc::new(ReplyReasoner::new(distill_reply(
        &[record_b],
        Some(&entry_a_id),
    )));
    let handle_b = owner_handle(&fixture).await.with_providers(MindProviders {
        reasoner: Some(reasoner_b),
        ..MindProviders::default()
    });
    let before_live = live_entry_ids(&ok(handle_b.knowledge_list().await));

    match handle_b
        .consolidate(&ConsolidateRequest {
            subject_id: SUBJECT_ALT,
            context: None,
            max_records: 32,
            target: ConsolidateTarget::Knowledge,
            idempotency_key: "subject-b-cross-supersede",
            cursor: None,
        })
        .await
    {
        SpokeResult::Reject(_) => {}
        SpokeResult::Ok(report) => {
            assert!(
                !report.superseded_knowledge_ids.contains(&entry_a_id),
                "Subject B may not supersede Subject A's distilled entry: {report:?}"
            );
            assert!(
                report.items.iter().all(|item| !matches!(
                    item,
                    ConsolidateItemOutcome::KnowledgeSuperseded { superseded_entry_id, .. }
                        if superseded_entry_id == &entry_a_id
                )),
                "no KnowledgeSuperseded item may name Subject A's entry"
            );
            assert!(
                !report.escalations.is_empty() || report.settled_knowledge_ids.is_empty(),
                "the cross-subject supersede must be refused or escalated: {report:?}"
            );
            assert_eq!(
                live_entry_ids(&ok(handle_b.knowledge_list().await)),
                before_live,
                "a refused/escalated cross-subject supersede writes no new entry"
            );
        }
    }

    let entry_a_after = ok(owner.knowledge_get(&entry_a_id, None).await);
    assert_eq!(
        entry_a_after.revision,
        Some(1),
        "Subject A's entry stays live and unchanged"
    );
    assert_eq!(
        value_of!(&entry_a_after)["body"]["summary"],
        value_of!(&entry_a_before)["body"]["summary"]
    );
}

// ---------------------------------------------------------------------------
// AC-3 (003 SEC-03): consolidate write leg revalidates after the snapshot
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stale_or_unauthorized_world_after_snapshot_refuses_consolidate_write() {
    enum Case {
        CitedRevisionChanged,
        GrantRevoked,
        SpaceFrozen,
        SubjectFenced,
    }
    for case in [
        Case::CitedRevisionChanged,
        Case::GrantRevoked,
        Case::SpaceFrozen,
        Case::SubjectFenced,
    ] {
        let fixture = fixture().await;
        let owner = owner_handle(&fixture).await;
        let record_id = create_shared_record(
            &writer_handle(&fixture).await,
            &fixture.space_id,
            SUBJECT,
            "ac3-record",
            "Cited fact that will be invalidated during inference.",
        )
        .await;
        let reply = distill_reply(std::slice::from_ref(&record_id), None);

        let (consolidating_handle, mutation) = match case {
            Case::CitedRevisionChanged => (
                owner_handle(&fixture).await,
                Mutation::UpdateRecord {
                    space_id: fixture.space_id.clone(),
                    record_id: record_id.clone(),
                    text: "Concurrent human edit during consolidate inference.".to_owned(),
                },
            ),
            Case::GrantRevoked => {
                let grant = value_of!(&ok(owner
                    .issue_grant(&grant_request(
                        &fixture.space_id,
                        AGENT,
                        &["recall", "knowledge_read", "knowledge_write"],
                        "ac3-agent-grant",
                    ))
                    .await));
                let grant_id = grant["result"]["grant_id"]
                    .as_str()
                    .expect("grant id")
                    .to_owned();
                let agent =
                    ok(Mind::open(&fixture.store, &CallerId::new(AGENT), &fixture.mind_id).await);
                (
                    agent,
                    Mutation::RevokeGrant {
                        space_id: fixture.space_id.clone(),
                        grant_id,
                    },
                )
            }
            Case::SpaceFrozen => (
                owner_handle(&fixture).await,
                Mutation::Freeze {
                    space_id: fixture.space_id.clone(),
                },
            ),
            Case::SubjectFenced => (
                owner_handle(&fixture).await,
                Mutation::Fence {
                    space_id: fixture.space_id.clone(),
                    subject_id: SUBJECT.to_owned(),
                },
            ),
        };

        let reasoner = Arc::new(MutatingReasoner::new(
            owner_handle(&fixture).await,
            mutation,
            reply,
        ));
        let handle = consolidating_handle.with_providers(MindProviders {
            reasoner: Some(reasoner.clone()),
            ..MindProviders::default()
        });
        let before_live = live_entry_ids(&ok(owner.knowledge_list().await));

        let reject = reject_of(
            handle
                .consolidate(&ConsolidateRequest {
                    subject_id: SUBJECT,
                    context: None,
                    max_records: 32,
                    target: ConsolidateTarget::Knowledge,
                    idempotency_key: "ac3-revalidation",
                    cursor: None,
                })
                .await,
        );
        assert_eq!(
            reasoner.calls(),
            1,
            "the reasoner ran once before revalidation"
        );
        assert!(
            !reject.message.trim().is_empty(),
            "the refusal carries a message: {reject:?}"
        );
        assert_eq!(
            live_entry_ids(&ok(owner.knowledge_list().await)),
            before_live,
            "no stale Knowledge may be committed after the world moved: reject={reject:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// AC-4 (007 SEC-04 + 008 SEC-05): replay admission and stale absorb escalations
// ---------------------------------------------------------------------------

#[tokio::test]
async fn consolidate_replay_requires_live_admission_and_authorized_replay_is_provider_free() {
    // Authorized replay: replayed=true with zero further Reasoner calls.
    {
        let fixture = fixture().await;
        let _owner = owner_handle(&fixture).await;
        let record_id = create_shared_record(
            &writer_handle(&fixture).await,
            &fixture.space_id,
            SUBJECT,
            "ac4-record",
            "Shared fact for authorized replay.",
        )
        .await;
        let reasoner = Arc::new(ReplyReasoner::new(distill_reply(&[record_id], None)));
        let handle = owner_handle(&fixture).await.with_providers(MindProviders {
            reasoner: Some(reasoner.clone()),
            ..MindProviders::default()
        });
        let request = ConsolidateRequest {
            subject_id: SUBJECT,
            context: None,
            max_records: 32,
            target: ConsolidateTarget::Knowledge,
            idempotency_key: "ac4-authorized-replay",
            cursor: None,
        };
        let first = ok(handle.consolidate(&request).await);
        assert!(!first.replayed);
        assert_eq!(reasoner.calls(), 1);
        let live_after_first = live_entry_ids(&ok(handle.knowledge_list().await));
        let second = ok(handle.consolidate(&request).await);
        assert!(
            second.replayed,
            "authorized same-key replay reports replayed=true"
        );
        assert_eq!(reasoner.calls(), 1, "replay makes zero Reasoner calls");
        assert_eq!(
            live_entry_ids(&ok(handle.knowledge_list().await)),
            live_after_first,
            "replay writes no Knowledge"
        );
    }

    // Grant revocation refuses the same-key replay without leaking the report.
    {
        let fixture = fixture().await;
        let owner = owner_handle(&fixture).await;
        let record_id = create_shared_record(
            &writer_handle(&fixture).await,
            &fixture.space_id,
            SUBJECT,
            "ac4-revoke-record",
            "Shared fact for revoked replay.",
        )
        .await;
        let grant = value_of!(&ok(owner
            .issue_grant(&grant_request(
                &fixture.space_id,
                AGENT,
                &["recall", "knowledge_read", "knowledge_write"],
                "ac4-agent-grant",
            ))
            .await));
        let grant_id = grant["result"]["grant_id"]
            .as_str()
            .expect("grant id")
            .to_owned();
        let reasoner = Arc::new(ReplyReasoner::new(distill_reply(&[record_id], None)));
        let agent = ok(Mind::open(&fixture.store, &CallerId::new(AGENT), &fixture.mind_id).await)
            .with_providers(MindProviders {
                reasoner: Some(reasoner.clone()),
                ..MindProviders::default()
            });
        let request = ConsolidateRequest {
            subject_id: SUBJECT,
            context: None,
            max_records: 32,
            target: ConsolidateTarget::Knowledge,
            idempotency_key: "ac4-revoked-replay",
            cursor: None,
        };
        let first = ok(agent.consolidate(&request).await);
        assert!(!first.replayed);
        let calls_after_first = reasoner.calls();

        ok(owner
            .revoke_grant(&revoke_request(&fixture.space_id, &grant_id, "ac4-revoke"))
            .await);

        let reject = reject_of(agent.consolidate(&request).await);
        assert!(
            matches!(
                reject.code,
                SpokeRejectCode::NotAuthorized | SpokeRejectCode::NotFound
            ),
            "revoked replay must refuse authorization: {reject:?}"
        );
        assert_eq!(
            reasoner.calls(),
            calls_after_first,
            "the refused replay makes zero provider calls"
        );
    }

    // Freeze refuses the same-key replay as well.
    {
        let fixture = fixture().await;
        let owner = owner_handle(&fixture).await;
        let record_id = create_shared_record(
            &writer_handle(&fixture).await,
            &fixture.space_id,
            SUBJECT,
            "ac4-freeze-record",
            "Shared fact for frozen replay.",
        )
        .await;
        let reasoner = Arc::new(ReplyReasoner::new(distill_reply(&[record_id], None)));
        let handle = owner_handle(&fixture).await.with_providers(MindProviders {
            reasoner: Some(reasoner.clone()),
            ..MindProviders::default()
        });
        let request = ConsolidateRequest {
            subject_id: SUBJECT,
            context: None,
            max_records: 32,
            target: ConsolidateTarget::Knowledge,
            idempotency_key: "ac4-frozen-replay",
            cursor: None,
        };
        let first = ok(handle.consolidate(&request).await);
        assert!(!first.replayed);
        let calls_after_first = reasoner.calls();

        ok(owner
            .freeze(&freeze_request(&fixture.space_id, "ac4-freeze"))
            .await);

        let reject = reject_of(handle.consolidate(&request).await);
        assert_eq!(
            reject.code,
            SpokeRejectCode::SpaceFrozen,
            "frozen replay must refuse SpaceFrozen: {reject:?}"
        );
        assert_eq!(reasoner.calls(), calls_after_first);
    }
}

#[tokio::test]
async fn absorb_pending_escalation_replay_refuses_after_recall_revocation() {
    let fixture = fixture().await;
    let owner = owner_handle(&fixture).await;
    let keep = value_of!(&ok(owner
        .issue_grant(&grant_request(
            &fixture.space_id,
            AGENT,
            &["capture", "review", "records_write"],
            "ac4-keep-grant",
        ))
        .await));
    let _ = keep;
    let recall_grant = value_of!(&ok(owner
        .issue_grant(&grant_request(
            &fixture.space_id,
            AGENT,
            &["recall"],
            "ac4-recall-grant",
        ))
        .await));
    let recall_grant_id = recall_grant["result"]["grant_id"]
        .as_str()
        .expect("recall grant id")
        .to_owned();
    let agent = ok(Mind::open(&fixture.store, &CallerId::new(AGENT), &fixture.mind_id).await);

    let text = "ESCALATE_ME pending candidate awaiting escalation replay.";
    let content = json!({ "text": text });
    let ext = capture_extensions("ac4-escalation-candidate", text);
    let captured = value_of!(&ok(agent
        .capture(&capture(SUBJECT, None, &content, &ext, "ac4-escap-cap"))
        .await));
    let candidate_id = captured["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_owned();

    let reasoner = Arc::new(ActionReasoner::new());
    let agent_absorb =
        ok(Mind::open(&fixture.store, &CallerId::new(AGENT), &fixture.mind_id).await)
            .with_providers(MindProviders {
                reasoner: Some(reasoner.clone()),
                ..MindProviders::default()
            });
    let request = AbsorbPendingRequest {
        subject_id: SUBJECT,
        context: None,
        max_candidates: 10,
        idempotency_key: "ac4-escalation-sweep",
        cursor: None,
        skip_escalated: false,
    };
    let first = ok(agent_absorb.absorb_pending(&request).await);
    assert_eq!(first.items.len(), 1);
    assert_eq!(first.items[0].candidate_id, candidate_id);
    assert!(first.items[0].escalation.is_some());
    let calls_after_first = reasoner.calls();

    ok(owner
        .revoke_grant(&revoke_request(
            &fixture.space_id,
            &recall_grant_id,
            "ac4-revoke-recall",
        ))
        .await);

    let reject = reject_of(agent_absorb.absorb_pending(&request).await);
    assert!(
        matches!(
            reject.code,
            SpokeRejectCode::NotAuthorized
                | SpokeRejectCode::NotFound
                | SpokeRejectCode::GrantRevoked
        ),
        "escalation replay after recall revocation must refuse: {reject:?}"
    );
    assert_eq!(
        reasoner.calls(),
        calls_after_first,
        "refused replay must not call the Reasoner again"
    );
}

#[tokio::test]
async fn stale_absorb_escalation_marker_is_suppressed_after_consumption() {
    let fixture = fixture().await;
    let owner = owner_handle(&fixture).await;
    let text = "ESCALATE_ME pending candidate later dismissed.";
    let content = json!({ "text": text });
    let ext = capture_extensions("ac4-stale-cap", text);
    let captured = value_of!(&ok(owner
        .capture(&capture(SUBJECT, None, &content, &ext, "ac4-stale-cap"))
        .await));
    let candidate_id = captured["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_owned();

    let reasoner = Arc::new(ActionReasoner::new());
    let handle = owner_handle(&fixture).await.with_providers(MindProviders {
        reasoner: Some(reasoner.clone()),
        ..MindProviders::default()
    });
    let first = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "ac4-stale-sweep",
            cursor: None,
            skip_escalated: false,
        })
        .await);
    assert_eq!(first.items.len(), 1);
    assert!(first.items[0].escalation.is_some());
    let calls_after_first = reasoner.calls();

    ok(owner
        .dismiss_candidate(&dismiss_request(
            &fixture.space_id,
            &candidate_id,
            "ac4-stale-dismiss",
        ))
        .await);

    let replay = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "ac4-stale-sweep-fresh-key",
            cursor: None,
            skip_escalated: false,
        })
        .await);
    assert!(
        replay
            .items
            .iter()
            .all(|item| item.candidate_id != candidate_id && item.escalation.is_none()),
        "a consumed/dismissed candidate's old escalation must not be returned: {replay:?}"
    );
    assert_eq!(
        reasoner.calls(),
        calls_after_first,
        "a suppressed stale marker makes no Reasoner call"
    );
}

// ---------------------------------------------------------------------------
// AC-5 (009 SEC-06): canonical WriteLint covers Connect absorb and Mind::deliberate
// ---------------------------------------------------------------------------

#[tokio::test]
async fn connect_absorb_and_deliberate_refuse_write_lint_violations() {
    // Connect `tools.mindcore.absorb` handler path: SpiMindWorkflows::absorb over a binding.
    {
        let fixture = fixture().await;
        let secret_text = "authorization sk-1234567890abcdef";
        let request: MemoryCaptureRequest = serde_json::from_value(json!({
            "space_id": fixture.space_id,
            "subject_id": SUBJECT,
            "capture_scope": { "visibility": "shared" },
            "extensions": {
                "mindcore": {
                    "source_id": "docs/connect-bad-absorb.md",
                    "quote_span": { "start": 0, "end": secret_text.len() },
                }
            },
            "content": { "text": secret_text },
            "idempotency_key": "connect-bad-absorb",
        }))
        .expect("capture request");
        let binding = MemoryWorkflowBinding::new(fixture.store.connection(), false)
            .with_host_services(fixture.store.host_services().clone());
        let workflows = SpiMindWorkflows::new(binding);
        let principal: Principal = serde_json::from_value(json!({
            "principal_id": OWNER,
            "extensions": {},
        }))
        .expect("principal");
        let caps = MindCapabilities {
            embedder: None,
            reasoner: None,
            router: None,
            policy_hook: None,
            prompt_extensions: &[],
            services: fixture.store.host_services(),
            judge: None,
        };
        let error = workflows
            .absorb(&principal, &request, None, &caps)
            .await
            .expect_err(
                "WriteLint-violating content must be refused at the shared staging boundary",
            );
        let reject = workflow_reject(error);
        write_lint_failed(&reject);
    }

    // `Mind::deliberate` rejects invalid record content with WRITE_LINT_FAILED.
    {
        let fixture = fixture().await;
        let owner = owner_handle(&fixture).await;
        let carrier_id = owner.carrier_entry_id().to_owned();
        let target = cognition_target(&carrier_id, Some("authorization sk-1234567890abcdef"));
        let evidence = [Evidence {
            id: "ev_gate",
            text: "the north gate is closed at dusk",
        }];
        let reasoner = Arc::new(ReplyReasoner::new(promote_verdict()));
        let handle = owner_handle(&fixture).await.with_providers(MindProviders {
            reasoner: Some(reasoner),
            ..MindProviders::default()
        });
        let reject = reject_of(
            handle
                .deliberate(&Deliberation {
                    target: &target,
                    evidence: &evidence,
                    timeout: Duration::from_secs(5),
                    idempotency_key: Some("ac5-deliberate-bad"),
                })
                .await,
        );
        write_lint_failed(&reject);
        assert!(
            ok(owner.cognition_read().await).is_none(),
            "the WriteLint refusal writes no cognition record"
        );
    }
}

// ---------------------------------------------------------------------------
// AC-6 (010 BUG-04): queried recall_context_with_plan is provider-read and write-pure
// ---------------------------------------------------------------------------

async fn db_table_counts(store: &MindStore) -> Vec<(&'static str, i64)> {
    let mut lease = store.connection().acquire().await.expect("conn");
    let queries: [(&'static str, &'static str); 8] = [
        ("memory_records", "SELECT COUNT(*) FROM memory_records"),
        ("memory_journal", "SELECT COUNT(*) FROM memory_journal"),
        ("memory_receipts", "SELECT COUNT(*) FROM memory_receipts"),
        (
            "memory_candidates",
            "SELECT COUNT(*) FROM memory_candidates",
        ),
        (
            "knowledge_entries",
            "SELECT COUNT(*) FROM knowledge_entries",
        ),
        (
            "cognition_records",
            "SELECT COUNT(*) FROM cognition_records",
        ),
        (
            "memory_embedding_vectors",
            "SELECT COUNT(*) FROM memory_embedding_vectors",
        ),
        (
            "knowledge_vectors",
            "SELECT COUNT(*) FROM knowledge_vectors",
        ),
    ];
    let mut counts = Vec::new();
    for (table, sql) in queries {
        let count: i64 = sqlx::query_scalar(sql)
            .fetch_one(&mut *lease)
            .await
            .unwrap_or_else(|error| panic!("count {table}: {error}"));
        counts.push((table, count));
    }
    counts
}

async fn total_changes(store: &MindStore) -> i64 {
    let mut lease = store.connection().acquire().await.expect("conn");
    sqlx::query_scalar("SELECT total_changes()")
        .fetch_one(&mut *lease)
        .await
        .expect("total_changes")
}

#[tokio::test]
async fn queried_recall_context_is_provider_read_and_write_pure_across_modes() {
    for warm in [false, true] {
        let fixture = fixture().await;
        let embedder = Arc::new(CountingEmbedder::new());
        let seeder = if warm {
            owner_handle(&fixture).await.with_providers(MindProviders {
                embedder: Some(embedder.clone()),
                ..MindProviders::default()
            })
        } else {
            owner_handle(&fixture).await
        };
        let text = "The north gate is closed at dusk for the lighthouse watch.";
        capture_promote(&seeder, SUBJECT, None, "ac6-record", text).await;
        ok(seeder
            .knowledge_put(
                knowledge_entry("ke_ac6_gate", "North gate policy", text),
                None,
                "ac6-knowledge",
            )
            .await);

        let shared_store = MindStore::open_with_mode(&fixture.db_path, OpenMode::Auto)
            .await
            .expect("open shared store");
        assert_eq!(shared_store.access_mode(), AccessMode::SharedSqlite);
        let read_only_store = MindStore::open_read_only(&fixture.db_path)
            .await
            .expect("open read-only store");
        assert_eq!(read_only_store.access_mode(), AccessMode::ReadOnly);

        for mode in ["read_write", "shared_sqlite", "read_only"] {
            let store = match mode {
                "read_write" => &fixture.store,
                "shared_sqlite" => &shared_store,
                _ => &read_only_store,
            };
            let reasoner = Arc::new(ReplyReasoner::new(json!({"action": "promote"})));
            let read_embedder = Arc::new(CountingEmbedder::new());
            let handle = ok(Mind::open(store, &CallerId::new(OWNER), &fixture.mind_id).await)
                .with_providers(MindProviders {
                    embedder: Some(read_embedder.clone()),
                    reasoner: Some(reasoner.clone()),
                    ..MindProviders::default()
                });
            let selection = json!({ "mode": "subject_all" });
            let recall = Recall {
                subject: SUBJECT,
                selection: &selection,
                max_items: 20,
                max_bytes: None,
                query: Some("north gate lighthouse"),
                cursor: None,
            };
            let counts_before = db_table_counts(store).await;
            let changes_before = total_changes(store).await;
            ok(handle
                .recall_context_with_plan(
                    &recall,
                    NonZeroUsize::new(2048).expect("non-zero token budget"),
                    &KnowledgeReadPlan::default(),
                )
                .await);
            let counts_after = db_table_counts(store).await;
            let changes_after = total_changes(store).await;

            assert_eq!(
                reasoner.calls(),
                0,
                "{mode} (warm={warm}) queried recall must make zero Reasoner calls"
            );
            assert_eq!(
                changes_after, changes_before,
                "{mode} (warm={warm}) queried recall must perform zero SQLite row writes"
            );
            assert_eq!(
                counts_after, counts_before,
                "{mode} (warm={warm}) row and vector table counts must stay unchanged"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// AC-7 (012 BUG-06 + 013 BUG-07 + 014 BUG-08): supersede CAS, concurrent fence, carrier holder
// ---------------------------------------------------------------------------

#[tokio::test]
async fn consolidate_supersede_uses_snapshot_revision_and_refuses_concurrent_update() {
    let fixture = fixture().await;
    let owner = owner_handle(&fixture).await;
    let record_id = create_shared_record(
        &writer_handle(&fixture).await,
        &fixture.space_id,
        SUBJECT,
        "ac7a-record",
        "Shared fact for supersede CAS.",
    )
    .await;
    let original = knowledge_entry(
        "ke_target_policy",
        "Target policy",
        "Original target policy summary at revision one.",
    );
    ok(owner.knowledge_put(original.clone(), None, "ac7a-kp").await);

    let reply = distill_reply(&[record_id], Some("ke_target_policy"));
    let reasoner = Arc::new(MutatingReasoner::new(
        owner_handle(&fixture).await,
        Mutation::UpdateKnowledge {
            space_id: fixture.space_id.clone(),
            entry: original,
            text: "Human updated target policy summary during inference.".to_owned(),
        },
        reply,
    ));
    let handle = owner_handle(&fixture).await.with_providers(MindProviders {
        reasoner: Some(reasoner),
        ..MindProviders::default()
    });

    let reject = reject_of(
        handle
            .consolidate(&ConsolidateRequest {
                subject_id: SUBJECT,
                context: None,
                max_records: 32,
                target: ConsolidateTarget::Knowledge,
                idempotency_key: "ac7a-supersede-cas",
                cursor: None,
            })
            .await,
    );
    assert_eq!(
        reject.code,
        SpokeRejectCode::RevisionConflict,
        "a target updated during inference must refuse RevisionConflict: {reject:?}"
    );
    let stored = ok(owner.knowledge_get("ke_target_policy", None).await);
    assert_eq!(
        stored.revision,
        Some(2),
        "the concurrent human update's revision remains authoritative"
    );
    assert_eq!(
        value_of!(&stored)["body"]["summary"],
        json!("Human updated target policy summary during inference."),
        "the concurrent update content must not be overwritten"
    );
}

#[tokio::test]
async fn concurrent_same_key_consolidate_call_is_fenced_before_inference() {
    let fixture = fixture().await;
    let _owner = owner_handle(&fixture).await;
    let record_id = create_shared_record(
        &writer_handle(&fixture).await,
        &fixture.space_id,
        SUBJECT,
        "ac7b-record",
        "Shared fact for concurrent consolidate.",
    )
    .await;
    let reasoner = Arc::new(BlockingReasoner::new(distill_reply(&[record_id], None)));
    let handle = Arc::new(owner_handle(&fixture).await.with_providers(MindProviders {
        reasoner: Some(reasoner.clone()),
        ..MindProviders::default()
    }));

    let subject = SUBJECT.to_owned();
    let key = "ac7b-concurrent-key".to_owned();
    let first_handle = Arc::clone(&handle);
    let first = tokio::spawn(async move {
        let request = ConsolidateRequest {
            subject_id: &subject,
            context: None,
            max_records: 32,
            target: ConsolidateTarget::Knowledge,
            idempotency_key: &key,
            cursor: None,
        };
        first_handle.consolidate(&request).await
    });
    tokio::time::timeout(Duration::from_secs(10), reasoner.entered.notified())
        .await
        .expect("the first consolidate entered inference");

    let request = ConsolidateRequest {
        subject_id: SUBJECT,
        context: None,
        max_records: 32,
        target: ConsolidateTarget::Knowledge,
        idempotency_key: "ac7b-concurrent-key",
        cursor: None,
    };
    let reject = reject_of(handle.consolidate(&request).await);
    assert_eq!(
        details_str(&reject, "retry_class"),
        Some("retryable"),
        "the concurrent same-key caller must fail with a retryable refusal before inference: {reject:?}"
    );
    assert_eq!(
        reasoner.calls(),
        1,
        "only the first caller enters Reasoner inference"
    );

    reasoner.release.notify_one();
    let first_report = tokio::time::timeout(Duration::from_secs(10), first)
        .await
        .expect("first consolidate finishes after release")
        .expect("first consolidate task joins");
    ok(first_report);
    assert_eq!(reasoner.calls(), 1);
}

#[tokio::test]
async fn reply_with_wrong_holder_cognition_is_rejected_without_knowledge_commit() {
    let fixture = fixture().await;
    let owner = owner_handle(&fixture).await;
    let carrier_id = owner.carrier_entry_id().to_owned();
    let record_id = create_shared_record(
        &writer_handle(&fixture).await,
        &fixture.space_id,
        SUBJECT,
        "ac7c-record",
        "Shared fact for carrier holder validation.",
    )
    .await;
    let wrong_holder_record = belief_record(
        "ke_wrong_holder",
        &fixture.space_id,
        "cog_wrong_holder",
        std::slice::from_ref(&record_id),
        "A cognition record naming the wrong holder.",
    );
    let reply = json!({
        "items": [
            {
                "action": "distill_knowledge",
                "canonical_name": "Should not commit",
                "summary": "This distillation must roll back with the invalid cognition reply.",
                "entry_type": "fact",
                "cited_record_ids": [record_id],
            },
            {
                "action": "append_cognition",
                "record": wrong_holder_record,
                "cited_ids": [record_id],
            },
        ]
    });
    let reasoner = Arc::new(ReplyReasoner::new(reply));
    let handle = owner_handle(&fixture).await.with_providers(MindProviders {
        reasoner: Some(reasoner),
        ..MindProviders::default()
    });
    let before_live = live_entry_ids(&ok(owner.knowledge_list().await));

    reject_of(
        handle
            .consolidate(&ConsolidateRequest {
                subject_id: SUBJECT,
                context: None,
                max_records: 32,
                target: ConsolidateTarget::Both,
                idempotency_key: "ac7c-wrong-holder",
                cursor: None,
            })
            .await,
    );
    assert_eq!(
        live_entry_ids(&ok(owner.knowledge_list().await)),
        before_live,
        "the whole reply is rejected and no prior DistillKnowledge entry commits"
    );
    assert!(
        ok(owner.cognition_read().await).is_none(),
        "no cognition record commits for the rejected reply"
    );
    let _ = carrier_id;
}

// ---------------------------------------------------------------------------
// AC-8 (018 BUG-11 + 026 BUG-12): ReadOnly reindex guard and cosine finiteness
// ---------------------------------------------------------------------------

#[tokio::test]
async fn read_only_reindex_vectors_refuses_before_any_embedder_call() {
    let fixture = fixture().await;
    let owner = owner_handle(&fixture).await;
    ok(owner
        .knowledge_put(
            knowledge_entry("ke_ro_seed", "Read only seed", "A live entry to embed."),
            None,
            "ac8-ro-seed",
        )
        .await);

    let ro_store = MindStore::open_read_only(&fixture.db_path)
        .await
        .expect("open read-only store");
    assert_eq!(ro_store.access_mode(), AccessMode::ReadOnly);
    let embedder = Arc::new(CountingEmbedder::new());
    let ro_handle = ok(Mind::open(&ro_store, &CallerId::new(OWNER), &fixture.mind_id).await)
        .with_providers(MindProviders {
            embedder: Some(embedder.clone()),
            ..MindProviders::default()
        });

    let reject = reject_of(ro_handle.reindex_vectors().await);
    assert_eq!(
        details_str(&reject, "reason"),
        Some(READ_ONLY_SECONDARY),
        "ReadOnly reindex must refuse READ_ONLY_SECONDARY: {reject:?}"
    );
    assert_eq!(
        embedder.calls(),
        0,
        "the ReadOnly refusal must precede embed_all and make zero embedder calls"
    );
}

#[test]
fn cosine_returns_finite_values_for_zero_subnormal_extreme_and_ordinary_vectors() {
    let zero_of = |left: &[f32], right: &[f32]| {
        let value = cosine(left, right);
        assert!(value.is_finite(), "cosine must be finite, got {value}");
        assert_eq!(value, 0.0, "expected finite 0.0");
    };

    zero_of(&[], &[]);
    zero_of(&[1.0], &[1.0, 0.0]);
    zero_of(&[0.0, 0.0], &[1.0, 0.0]);
    zero_of(&[0.0, 0.0], &[0.0, 0.0]);

    let subnormal = f32::from_bits(1);
    zero_of(&[subnormal, subnormal], &[subnormal, subnormal]);
    zero_of(&[f32::MIN_POSITIVE, 0.0], &[f32::MIN_POSITIVE, 0.0]);
    zero_of(&[f32::NAN, 1.0], &[1.0, 0.0]);
    zero_of(&[f32::INFINITY, 0.0], &[1.0, 0.0]);
    zero_of(&[1.0, 0.0], &[f32::NEG_INFINITY, 0.0]);

    let extreme = cosine(&[f32::MAX, f32::MAX], &[f32::MAX, f32::MAX]);
    assert!(
        extreme.is_finite() && (-1.0..=1.0).contains(&extreme),
        "extreme-magnitude vectors must stay finite and clamped, got {extreme}"
    );

    let same = cosine(&[1.0, 0.0], &[1.0, 0.0]);
    assert!(
        (same - 1.0).abs() < 1e-9,
        "identical vectors ~= 1.0: {same}"
    );
    let orthogonal = cosine(&[1.0, 0.0], &[0.0, 1.0]);
    assert!(
        orthogonal.abs() < 1e-9,
        "orthogonal vectors ~= 0.0: {orthogonal}"
    );
    let scaled = cosine(&[3.0, 4.0], &[6.0, 8.0]);
    assert!(
        (scaled - 1.0).abs() < 1e-9,
        "scaled vectors ~= 1.0: {scaled}"
    );
    let opposite = cosine(&[-1.0, 0.0], &[1.0, 0.0]);
    assert!(
        (opposite + 1.0).abs() < 1e-9,
        "opposite vectors ~= -1.0: {opposite}"
    );
}

// ---------------------------------------------------------------------------
// Target API compile pin: planning shapes that have no runtime assert of their own
// ---------------------------------------------------------------------------

fn pin_spi_contract_shapes(
    snapshot: &ConsolidateSnapshot,
    proposal: &ConsolidateProposal,
) -> (Option<Value>, Option<u64>) {
    let holder = snapshot.carrier_holder.clone();
    let expected = match proposal {
        ConsolidateProposal::DistillKnowledge {
            expected_superseded_revision,
            ..
        } => *expected_superseded_revision,
        _ => None,
    };
    (holder, expected)
}

fn pin_escalation_shape(
    escalation: &MindEscalation,
) -> (&str, &str, &str, Option<&str>, Option<u64>, &str) {
    let MindEscalation {
        escalation_id,
        kind,
        subject_id,
        candidate_id,
        candidate_revision,
        rationale,
        cited_ids,
        proposed_draft,
    } = escalation;
    let _ = (cited_ids, proposed_draft);
    (
        escalation_id.as_str(),
        kind.as_str(),
        subject_id.as_str(),
        candidate_id.as_deref(),
        *candidate_revision,
        rationale.as_str(),
    )
}

#[tokio::test]
async fn target_api_shapes_are_pinned() {
    let entry = knowledge_entry("ke_shape_pin", "Shape pin", "Shape pin summary");
    let snapshot = ConsolidateSnapshot {
        records: Vec::new(),
        knowledge: Vec::new(),
        cognition: Vec::new(),
        mind_state: None,
        carrier_revision: 0,
        has_more: false,
        carrier_holder: None,
    };
    let proposal = ConsolidateProposal::DistillKnowledge {
        entry: Box::new(entry),
        cited_record_ids: Vec::new(),
        supersedes_entry_id: None,
        expected_superseded_revision: Some(1),
    };
    assert_eq!(
        pin_spi_contract_shapes(&snapshot, &proposal),
        (None, Some(1))
    );

    // The escalation shape pins all fields of `MindEscalation` at compile time.
    let fixture = fixture().await;
    let owner = owner_handle(&fixture).await;
    let text = "ESCALATE_ME shape pin escalation.";
    let content = json!({ "text": text });
    let ext = capture_extensions("shape-escalation", text);
    let captured = value_of!(&ok(owner
        .capture(&capture(SUBJECT, None, &content, &ext, "shape-escalation"))
        .await));
    let _candidate_id = captured["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id");
    let escalations = ok(owner.list_escalations().await);
    for escalation in &escalations {
        let (_, kind, _, _, _, _) = pin_escalation_shape(escalation);
        assert!(matches!(kind, "absorb" | "consolidate" | "deliberate"));
    }

    // Pins the remaining new fields read by the behavior tests.
    let report = AbsorbPendingReport {
        items: Vec::new(),
        has_more: false,
        next_cursor: None,
    };
    assert_eq!(report.next_cursor, None);
    let pending = AbsorbPendingRequest {
        subject_id: SUBJECT,
        context: None,
        max_candidates: 1,
        idempotency_key: "shape-pin",
        cursor: None,
        skip_escalated: true,
    };
    assert!(pending.skip_escalated);
    let _: Option<ConsolidateRequest<'_>> = None;
}

// ---------------------------------------------------------------------------
// Track 4A regression hardening (REG-001..REG-009)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum AppendCognitionCase {
    SpaceFrozen,
    SubjectFenced,
    RecallRevoked,
    CitedRevisionChanged,
}

impl AppendCognitionCase {
    fn tag(self) -> &'static str {
        match self {
            Self::SpaceFrozen => "frozen",
            Self::SubjectFenced => "fenced",
            Self::RecallRevoked => "recall-revoked",
            Self::CitedRevisionChanged => "revision-changed",
        }
    }
}

async fn consolidate_append_cognition_fails_closed(case: AppendCognitionCase) {
    let fixture = fixture().await;
    let owner = owner_handle(&fixture).await;
    let carrier_id = owner.carrier_entry_id().to_owned();
    let tag = case.tag();
    let record_id = create_shared_record(
        &writer_handle(&fixture).await,
        &fixture.space_id,
        SUBJECT,
        &format!("reg1-record-{tag}"),
        "Shared fact invalidated before the consolidation cognition append.",
    )
    .await;
    let (consolidating_handle, mutation, cited_id, cited_kind, expected_code) = match case {
        AppendCognitionCase::SpaceFrozen => (
            owner_handle(&fixture).await,
            Mutation::Freeze {
                space_id: fixture.space_id.clone(),
            },
            record_id.clone(),
            "memory_record",
            SpokeRejectCode::SpaceFrozen,
        ),
        AppendCognitionCase::SubjectFenced => (
            owner_handle(&fixture).await,
            Mutation::Fence {
                space_id: fixture.space_id.clone(),
                subject_id: SUBJECT.to_owned(),
            },
            record_id.clone(),
            "memory_record",
            SpokeRejectCode::SubjectFenced,
        ),
        AppendCognitionCase::CitedRevisionChanged => (
            owner_handle(&fixture).await,
            Mutation::UpdateRecord {
                space_id: fixture.space_id.clone(),
                record_id: record_id.clone(),
                text: "Concurrent human edit after the consolidation snapshot.".to_owned(),
            },
            record_id.clone(),
            "memory_record",
            SpokeRejectCode::RevisionConflict,
        ),
        AppendCognitionCase::RecallRevoked => {
            let recall_grant = value_of!(&ok(owner
                .issue_grant(&grant_request(
                    &fixture.space_id,
                    AGENT,
                    &["recall"],
                    "reg1-recall-grant",
                ))
                .await));
            let recall_grant_id = recall_grant["result"]["grant_id"]
                .as_str()
                .expect("recall grant id")
                .to_owned();
            ok(owner
                .issue_grant(&grant_request(
                    &fixture.space_id,
                    AGENT,
                    &["knowledge_read", "knowledge_write"],
                    "reg1-write-grant",
                ))
                .await);
            ok(owner
                .knowledge_put(
                    knowledge_entry(
                        "ke_reg1_cited",
                        "Reg1 cited knowledge",
                        "Knowledge entry cited by the consolidation cognition record.",
                    ),
                    None,
                    "reg1-knowledge",
                )
                .await);
            let agent =
                ok(Mind::open(&fixture.store, &CallerId::new(AGENT), &fixture.mind_id).await);
            (
                agent,
                Mutation::RevokeGrant {
                    space_id: fixture.space_id.clone(),
                    grant_id: recall_grant_id,
                },
                "ke_reg1_cited".to_owned(),
                "knowledge_entry",
                SpokeRejectCode::NotAuthorized,
            )
        }
    };
    let reply = append_cognition_reply(
        &carrier_id,
        &fixture.space_id,
        &format!("cog_reg1_{tag}"),
        &cited_id,
        cited_kind,
        "A cognition record whose write must fail closed.",
    );
    let reasoner = Arc::new(MutatingReasoner::new(
        owner_handle(&fixture).await,
        mutation,
        reply,
    ));
    let handle = consolidating_handle.with_providers(MindProviders {
        reasoner: Some(reasoner.clone()),
        ..MindProviders::default()
    });
    let carrier_before = ok(owner.knowledge_get(&carrier_id, None).await).revision;

    let reject = reject_of(
        handle
            .consolidate(&ConsolidateRequest {
                subject_id: SUBJECT,
                context: None,
                max_records: 32,
                target: ConsolidateTarget::Cognition,
                idempotency_key: &format!("reg1-consolidate-{tag}"),
                cursor: None,
            })
            .await,
    );
    assert_eq!(
        reasoner.calls(),
        1,
        "the reasoner ran once before the append revalidation"
    );
    assert_eq!(
        reject.code, expected_code,
        "the changed world must refuse the cognition append: {reject:?}"
    );
    assert!(
        ok(owner.cognition_read().await).is_none(),
        "no cognition record may commit for a stale, fenced, frozen or unauthorized append"
    );
    assert_eq!(
        ok(owner.knowledge_get(&carrier_id, None).await).revision,
        carrier_before,
        "the cognition carrier revision must stay unchanged"
    );
}

#[tokio::test]
async fn consolidate_append_cognition_refuses_frozen_space() {
    consolidate_append_cognition_fails_closed(AppendCognitionCase::SpaceFrozen).await;
}

#[tokio::test]
async fn consolidate_append_cognition_refuses_fenced_subject() {
    consolidate_append_cognition_fails_closed(AppendCognitionCase::SubjectFenced).await;
}

#[tokio::test]
async fn consolidate_append_cognition_refuses_revoked_recall_for_knowledge_citation() {
    consolidate_append_cognition_fails_closed(AppendCognitionCase::RecallRevoked).await;
}

#[tokio::test]
async fn consolidate_append_cognition_refuses_changed_cited_memory_revision() {
    consolidate_append_cognition_fails_closed(AppendCognitionCase::CitedRevisionChanged).await;
}

#[tokio::test]
async fn consolidate_append_cognition_escalates_context_restricted_citation() {
    let fixture = fixture().await;
    let owner = owner_handle(&fixture).await;
    let carrier_id = owner.carrier_entry_id().to_owned();
    let record_id = capture_promote(
        &owner,
        SUBJECT,
        Some("ctx_private"),
        "reg2-restricted-memory",
        "Context-restricted fact that may not widen into the Mind-wide carrier.",
    )
    .await;
    let reply = append_cognition_reply(
        &carrier_id,
        &fixture.space_id,
        "cog_reg2_restricted",
        &record_id,
        "memory_record",
        "A belief derived from a context-restricted Memory record.",
    );
    let reasoner = Arc::new(ReplyReasoner::new(reply));
    let handle = owner_handle(&fixture).await.with_providers(MindProviders {
        reasoner: Some(reasoner),
        ..MindProviders::default()
    });

    let report = ok(handle
        .consolidate(&ConsolidateRequest {
            subject_id: SUBJECT,
            context: None,
            max_records: 32,
            target: ConsolidateTarget::Cognition,
            idempotency_key: "reg2-consolidate",
            cursor: None,
        })
        .await);
    assert!(
        report.settled_cognition_ids.is_empty(),
        "context-restricted Memory must not write the Mind-wide cognition carrier: {report:?}"
    );
    assert!(
        report
            .items
            .iter()
            .any(|item| matches!(item, ConsolidateItemOutcome::Escalated { .. })),
        "the widening attempt must be reportable as Escalated: {:?}",
        report.items
    );
    let escalation = report
        .escalations
        .iter()
        .find(|escalation| escalation.proposed_action.as_deref() == Some("append_cognition"))
        .expect("the escalation names append_cognition as its proposed action");
    assert!(
        escalation.cited_ids.contains(&record_id),
        "the escalation cites the restricted Memory record: {escalation:?}"
    );
    assert!(
        !escalation.rationale.trim().is_empty(),
        "the escalation carries a rationale: {escalation:?}"
    );
    assert!(
        ok(owner.cognition_read().await).is_none(),
        "no cognition record may commit for a context-restricted citation"
    );
}

#[tokio::test]
async fn escalation_and_retention_require_unrestricted_space_grants() {
    let fixture = fixture().await;
    let owner = owner_handle(&fixture).await;
    let (_, escalation_id) = seed_absorb_escalation(&fixture, "reg3-escalation").await;

    ok(owner
        .issue_grant(&grant_request_with_contexts(
            &fixture.space_id,
            AGENT,
            &["recall"],
            &["ctx-a"],
            "reg3-recall-ctx",
        ))
        .await);
    ok(owner
        .issue_grant(&grant_request_with_contexts(
            &fixture.space_id,
            AGENT,
            &["admin"],
            &["ctx-a"],
            "reg3-admin-ctx",
        ))
        .await);
    let agent = ok(Mind::open(&fixture.store, &CallerId::new(AGENT), &fixture.mind_id).await);

    let list_reject = reject_of(agent.list_escalations().await);
    assert_eq!(
        list_reject.code,
        SpokeRejectCode::NotAuthorized,
        "a context-restricted recall grant must not list space-wide escalations: {list_reject:?}"
    );
    let dismiss_reject = reject_of(agent.dismiss_escalation(&escalation_id).await);
    assert_eq!(
        dismiss_reject.code,
        SpokeRejectCode::NotAuthorized,
        "a context-restricted recall grant must not dismiss escalations: {dismiss_reject:?}"
    );
    assert!(
        ok(owner.list_escalations().await)
            .iter()
            .any(|escalation| escalation.escalation_id == escalation_id),
        "a refused dismissal leaves the durable escalation in place"
    );
    let stats_reject = reject_of(agent.retention_stats().await);
    assert_eq!(
        stats_reject.code,
        SpokeRejectCode::NotAuthorized,
        "a context-restricted admin grant must not read retention stats: {stats_reject:?}"
    );
    let compact_reject = reject_of(agent.compact_retention(chrono::Utc::now()).await);
    assert_eq!(
        compact_reject.code,
        SpokeRejectCode::NotAuthorized,
        "a context-restricted admin grant must not compact retention: {compact_reject:?}"
    );

    ok(owner
        .issue_grant(&grant_request(
            &fixture.space_id,
            AGENT,
            &["recall", "review"],
            "reg3-unrestricted-review",
        ))
        .await);
    ok(owner
        .issue_grant(&grant_request(
            &fixture.space_id,
            AGENT,
            &["admin"],
            "reg3-unrestricted-admin",
        ))
        .await);
    assert!(
        ok(agent.list_escalations().await)
            .iter()
            .any(|escalation| escalation.escalation_id == escalation_id),
        "an unrestricted recall grant lists escalations"
    );
    assert_eq!(
        ok(agent.dismiss_escalation(&escalation_id).await).escalation_id,
        escalation_id,
        "unrestricted recall+review dismisses the escalation"
    );
    ok(agent.retention_stats().await);
    ok(agent.compact_retention(chrono::Utc::now()).await);
}

#[derive(Clone, Copy)]
enum DismissCase {
    RecallOnly,
    ContextRestrictedReview,
    UnrestrictedReview,
    AdminOnly,
    ReadOnly,
}

#[tokio::test]
async fn dismiss_escalation_requires_unrestricted_review_and_writable_handle() {
    for case in [
        DismissCase::RecallOnly,
        DismissCase::ContextRestrictedReview,
        DismissCase::UnrestrictedReview,
        DismissCase::AdminOnly,
        DismissCase::ReadOnly,
    ] {
        let fixture = fixture().await;
        let owner = owner_handle(&fixture).await;
        let (_, escalation_id) = seed_absorb_escalation(&fixture, "reg5-escalation").await;
        match case {
            DismissCase::RecallOnly => {
                ok(owner
                    .issue_grant(&grant_request(
                        &fixture.space_id,
                        AGENT,
                        &["recall"],
                        "reg5-recall-only",
                    ))
                    .await);
                let agent =
                    ok(Mind::open(&fixture.store, &CallerId::new(AGENT), &fixture.mind_id).await);
                let reject = reject_of(agent.dismiss_escalation(&escalation_id).await);
                assert_eq!(
                    reject.code,
                    SpokeRejectCode::NotAuthorized,
                    "recall-only must not dismiss escalations: {reject:?}"
                );
                assert!(
                    ok(owner.list_escalations().await)
                        .iter()
                        .any(|escalation| escalation.escalation_id == escalation_id),
                    "a refused recall-only dismissal leaves the escalation in place"
                );
            }
            DismissCase::ContextRestrictedReview => {
                ok(owner
                    .issue_grant(&grant_request_with_contexts(
                        &fixture.space_id,
                        AGENT,
                        &["recall", "review"],
                        &["ctx-a"],
                        "reg5-context-review",
                    ))
                    .await);
                let agent =
                    ok(Mind::open(&fixture.store, &CallerId::new(AGENT), &fixture.mind_id).await);
                let reject = reject_of(agent.dismiss_escalation(&escalation_id).await);
                assert_eq!(
                    reject.code,
                    SpokeRejectCode::NotAuthorized,
                    "context-restricted review must not dismiss escalations: {reject:?}"
                );
                assert!(
                    ok(owner.list_escalations().await)
                        .iter()
                        .any(|escalation| escalation.escalation_id == escalation_id),
                    "a refused context-restricted dismissal leaves the escalation in place"
                );
            }
            DismissCase::UnrestrictedReview => {
                ok(owner
                    .issue_grant(&grant_request(
                        &fixture.space_id,
                        AGENT,
                        &["review"],
                        "reg5-unrestricted-review",
                    ))
                    .await);
                let agent =
                    ok(Mind::open(&fixture.store, &CallerId::new(AGENT), &fixture.mind_id).await);
                assert_eq!(
                    ok(agent.dismiss_escalation(&escalation_id).await).escalation_id,
                    escalation_id,
                    "an unrestricted review grant dismisses the escalation"
                );
            }
            DismissCase::AdminOnly => {
                ok(owner
                    .issue_grant(&grant_request(
                        &fixture.space_id,
                        AGENT,
                        &["admin"],
                        "reg5-admin-only",
                    ))
                    .await);
                let agent =
                    ok(Mind::open(&fixture.store, &CallerId::new(AGENT), &fixture.mind_id).await);
                assert_eq!(
                    ok(agent.dismiss_escalation(&escalation_id).await).escalation_id,
                    escalation_id,
                    "an unrestricted admin grant dismisses the escalation"
                );
            }
            DismissCase::ReadOnly => {
                let read_only_store = MindStore::open_read_only(&fixture.db_path)
                    .await
                    .expect("open read-only store");
                let read_only =
                    ok(Mind::open(&read_only_store, &CallerId::new(OWNER), &fixture.mind_id).await);
                let reject = reject_of(read_only.dismiss_escalation(&escalation_id).await);
                assert_eq!(
                    details_str(&reject, "reason"),
                    Some(READ_ONLY_SECONDARY),
                    "a read-only handle must refuse READ_ONLY_SECONDARY: {reject:?}"
                );
                assert!(
                    ok(owner.list_escalations().await)
                        .iter()
                        .any(|escalation| escalation.escalation_id == escalation_id),
                    "a read-only refusal leaves the escalation in place"
                );
            }
        }
    }
}

#[tokio::test]
async fn dismissed_absorb_escalation_unblocks_skip_escalated_absorb_pending() {
    let fixture = fixture().await;
    let owner = owner_handle(&fixture).await;
    let text = "ESCALATE_ME pending candidate awaiting escalation release.";
    let content = json!({ "text": text });
    let ext = capture_extensions("reg6-candidate", text);
    let captured = value_of!(&ok(owner
        .capture(&capture(SUBJECT, None, &content, &ext, "reg6-candidate"))
        .await));
    let candidate_id = captured["result"]["candidate_ids"][0]
        .as_str()
        .expect("captured candidate id")
        .to_owned();
    let reasoner = Arc::new(ActionReasoner::new());
    let handle = owner_handle(&fixture).await.with_providers(MindProviders {
        reasoner: Some(reasoner.clone()),
        ..MindProviders::default()
    });

    let first = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "reg6-sweep-1",
            cursor: None,
            skip_escalated: false,
        })
        .await);
    assert_eq!(first.items.len(), 1);
    assert!(first.items[0].escalation.is_some());
    assert_eq!(reasoner.calls(), 1);
    let esc_0 = ok(handle.list_escalations().await)
        .into_iter()
        .find(|escalation| escalation.candidate_id.as_deref() == Some(candidate_id.as_str()))
        .expect("the escalated candidate is listed")
        .escalation_id;

    let skipped = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "reg6-sweep-2",
            cursor: None,
            skip_escalated: true,
        })
        .await);
    assert!(
        skipped.items.is_empty(),
        "skip_escalated skips the active escalation before dismissal: {skipped:?}"
    );
    assert_eq!(reasoner.calls(), 1);

    ok(handle.dismiss_escalation(&esc_0).await);

    let unlocked = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "reg6-sweep-3",
            cursor: None,
            skip_escalated: true,
        })
        .await);
    assert_eq!(
        unlocked.items.len(),
        1,
        "dismissing the escalation unblocks skip_escalated: {unlocked:?}"
    );
    assert_eq!(unlocked.items[0].candidate_id, candidate_id);
    assert!(
        unlocked.items[0].escalation.is_some(),
        "the re-presented candidate is decided again by the reasoner"
    );
    assert_eq!(reasoner.calls(), 2);
    let esc_1 = ok(handle.list_escalations().await)
        .into_iter()
        .find(|escalation| escalation.candidate_id.as_deref() == Some(candidate_id.as_str()))
        .expect("the re-escalation after dismissal is listed")
        .escalation_id;
    assert_ne!(
        esc_1, esc_0,
        "a dismissed candidate re-escalates under a fresh visible escalation id"
    );

    let skipped_after_reescalation = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "reg6-sweep-4",
            cursor: None,
            skip_escalated: true,
        })
        .await);
    assert!(
        skipped_after_reescalation.items.is_empty(),
        "skip_escalated skips the new visible escalation: {skipped_after_reescalation:?}"
    );
    assert_eq!(
        reasoner.calls(),
        2,
        "skip_escalated must not burn another reasoner call on the re-escalated candidate"
    );

    let replayed = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "reg6-sweep-5",
            cursor: None,
            skip_escalated: false,
        })
        .await);
    assert_eq!(replayed.items.len(), 1);
    assert_eq!(replayed.items[0].candidate_id, candidate_id);
    assert!(
        replayed.items[0].escalation.is_some(),
        "skip_escalated=false replays the recorded escalation"
    );
    assert_eq!(
        reasoner.calls(),
        2,
        "replaying esc_1 must not call the reasoner again"
    );
    assert_eq!(
        ok(handle.list_escalations().await)
            .into_iter()
            .find(|escalation| escalation.candidate_id.as_deref() == Some(candidate_id.as_str()))
            .expect("the replayed escalation stays listed")
            .escalation_id,
        esc_1,
        "skip_escalated=false replays esc_1 without writing a new marker"
    );

    ok(handle.dismiss_escalation(&esc_1).await);

    let unlocked_again = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "reg6-sweep-6",
            cursor: None,
            skip_escalated: true,
        })
        .await);
    assert_eq!(
        unlocked_again.items.len(),
        1,
        "dismissing esc_1 unblocks the candidate again: {unlocked_again:?}"
    );
    assert!(unlocked_again.items[0].escalation.is_some());
    assert_eq!(reasoner.calls(), 3);
    let esc_2 = ok(handle.list_escalations().await)
        .into_iter()
        .find(|escalation| escalation.candidate_id.as_deref() == Some(candidate_id.as_str()))
        .expect("the second re-escalation is listed")
        .escalation_id;
    assert_ne!(esc_2, esc_1);
    assert_ne!(esc_2, esc_0);

    // Backdate esc_0 so compact_retention prunes its marker row while keeping its dismissal row.
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let backdated = sqlx::query(
        "UPDATE memory_journal SET updated_at = ? \
         WHERE space_id = ? AND receipt_id = ? AND op = 'mindcore.absorb.escalation'",
    )
    .bind("2000-01-01T00:00:00.000Z")
    .bind(&fixture.space_id)
    .bind(&esc_0)
    .execute(&mut *lease)
    .await
    .expect("backdate the esc_0 marker");
    assert_eq!(
        backdated.rows_affected(),
        1,
        "the esc_0 marker row is present before compaction"
    );
    drop(lease);
    let report = ok(handle.compact_retention(chrono::Utc::now()).await);
    assert_eq!(
        report.applied_journal_rows_pruned, 1,
        "compact_retention prunes only the over-cutoff esc_0 marker row: {report:?}"
    );
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let esc_0_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_journal WHERE space_id = ? AND receipt_id = ?",
    )
    .bind(&fixture.space_id)
    .bind(&esc_0)
    .fetch_one(&mut *lease)
    .await
    .expect("count esc_0 marker rows");
    assert_eq!(
        esc_0_rows, 0,
        "compact_retention prunes the esc_0 marker row"
    );
    let esc_0_dismissals: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_journal \
         WHERE space_id = ? AND state = 'applied' AND op = 'mindcore.escalation.dismissed' \
           AND json_extract(result_json, '$.escalation_id') = ?",
    )
    .bind(&fixture.space_id)
    .bind(&esc_0)
    .fetch_one(&mut *lease)
    .await
    .expect("count esc_0 dismissal rows");
    assert_eq!(
        esc_0_dismissals, 1,
        "compact_retention keeps the esc_0 dismissal row"
    );
    drop(lease);

    let skipped_after_compact = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "reg6-sweep-7",
            cursor: None,
            skip_escalated: true,
        })
        .await);
    assert!(
        skipped_after_compact.items.is_empty(),
        "skip_escalated still skips esc_2 after compaction: {skipped_after_compact:?}"
    );
    assert_eq!(reasoner.calls(), 3);

    let replayed_after_compact = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "reg6-sweep-8",
            cursor: None,
            skip_escalated: false,
        })
        .await);
    assert_eq!(replayed_after_compact.items.len(), 1);
    assert_eq!(replayed_after_compact.items[0].candidate_id, candidate_id);
    assert!(replayed_after_compact.items[0].escalation.is_some());
    assert_eq!(reasoner.calls(), 3);
    assert_eq!(
        ok(handle.list_escalations().await)
            .into_iter()
            .find(|escalation| escalation.candidate_id.as_deref() == Some(candidate_id.as_str()))
            .expect("esc_2 stays listed after replay")
            .escalation_id,
        esc_2,
        "skip_escalated=false replays esc_2 after compaction"
    );

    ok(handle.dismiss_escalation(&esc_2).await);

    let unlocked_after_compact = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "reg6-sweep-9",
            cursor: None,
            skip_escalated: true,
        })
        .await);
    assert_eq!(
        unlocked_after_compact.items.len(),
        1,
        "dismissing esc_2 still unblocks the candidate after compaction: {unlocked_after_compact:?}"
    );
    assert!(unlocked_after_compact.items[0].escalation.is_some());
    assert_eq!(reasoner.calls(), 4);
    let esc_3 = ok(handle.list_escalations().await)
        .into_iter()
        .find(|escalation| escalation.candidate_id.as_deref() == Some(candidate_id.as_str()))
        .expect("the post-compaction re-escalation is listed")
        .escalation_id;
    assert_ne!(esc_3, esc_2);
    assert_ne!(esc_3, esc_1);
    assert_ne!(esc_3, esc_0);
}

#[tokio::test]
async fn concurrent_keyed_deliberate_replay_requires_live_admission() {
    enum Case {
        GrantRevoked,
        SpaceFrozen,
    }
    for case in [Case::GrantRevoked, Case::SpaceFrozen] {
        let fixture = fixture().await;
        let owner = owner_handle(&fixture).await;
        let carrier_id = owner.carrier_entry_id().to_owned();
        let grant = value_of!(&ok(owner
            .issue_grant(&grant_request(
                &fixture.space_id,
                AGENT,
                &["recall", "knowledge_read", "knowledge_write"],
                "reg8-grant",
            ))
            .await));
        let grant_id = grant["result"]["grant_id"]
            .as_str()
            .expect("grant id")
            .to_owned();
        let agent = ok(Mind::open(&fixture.store, &CallerId::new(AGENT), &fixture.mind_id).await);
        let reasoner = Arc::new(GatedReasoner::new(promote_verdict()));
        let handle = Arc::new(agent.with_providers(MindProviders {
            reasoner: Some(reasoner.clone()),
            ..MindProviders::default()
        }));

        let first_handle = Arc::clone(&handle);
        let first_carrier = carrier_id.clone();
        let first = tokio::spawn(async move {
            let target = cognition_target(&first_carrier, None);
            let evidence = [Evidence {
                id: "ev_gate",
                text: "the north gate is closed at dusk",
            }];
            first_handle
                .deliberate(&Deliberation {
                    target: &target,
                    evidence: &evidence,
                    timeout: Duration::from_secs(10),
                    idempotency_key: Some("reg8-race-key"),
                })
                .await
        });
        tokio::time::timeout(Duration::from_secs(10), reasoner.entered[0].notified())
            .await
            .expect("the first deliberation entered inference");

        let second_handle = Arc::clone(&handle);
        let second_carrier = carrier_id.clone();
        let second = tokio::spawn(async move {
            let target = cognition_target(&second_carrier, None);
            let evidence = [Evidence {
                id: "ev_gate",
                text: "the north gate is closed at dusk",
            }];
            second_handle
                .deliberate(&Deliberation {
                    target: &target,
                    evidence: &evidence,
                    timeout: Duration::from_secs(10),
                    idempotency_key: Some("reg8-race-key"),
                })
                .await
        });
        tokio::time::timeout(Duration::from_secs(10), reasoner.entered[1].notified())
            .await
            .expect("the second deliberation entered inference");

        reasoner.release[0].notify_one();
        let first_outcome = tokio::time::timeout(Duration::from_secs(10), first)
            .await
            .expect("first deliberation finishes after release")
            .expect("first deliberation task joins");
        ok(first_outcome);

        let expected_code = match case {
            Case::GrantRevoked => {
                ok(owner
                    .revoke_grant(&revoke_request(&fixture.space_id, &grant_id, "reg8-revoke"))
                    .await);
                SpokeRejectCode::NotAuthorized
            }
            Case::SpaceFrozen => {
                ok(owner
                    .freeze(&freeze_request(&fixture.space_id, "reg8-freeze"))
                    .await);
                SpokeRejectCode::SpaceFrozen
            }
        };

        reasoner.release[1].notify_one();
        let second_outcome = tokio::time::timeout(Duration::from_secs(10), second)
            .await
            .expect("second deliberation finishes after release")
            .expect("second deliberation task joins");
        let reject = reject_of(second_outcome);
        assert_eq!(
            reject.code, expected_code,
            "the concurrent keyed replay must pass live admission: {reject:?}"
        );
        assert_eq!(reasoner.calls(), 2);
    }
}

#[tokio::test]
async fn deliberate_needs_review_settlement_requires_live_admission() {
    enum Case {
        GrantRevoked,
        SpaceFrozen,
    }
    for case in [Case::GrantRevoked, Case::SpaceFrozen] {
        let fixture = fixture().await;
        let owner = owner_handle(&fixture).await;
        let carrier_id = owner.carrier_entry_id().to_owned();
        let grant = value_of!(&ok(owner
            .issue_grant(&grant_request(
                &fixture.space_id,
                AGENT,
                &["recall", "knowledge_read", "knowledge_write"],
                "reg8-settle-grant",
            ))
            .await));
        let grant_id = grant["result"]["grant_id"]
            .as_str()
            .expect("grant id")
            .to_owned();
        let agent = ok(Mind::open(&fixture.store, &CallerId::new(AGENT), &fixture.mind_id).await);
        let expected_code = match case {
            Case::GrantRevoked => SpokeRejectCode::NotAuthorized,
            Case::SpaceFrozen => SpokeRejectCode::SpaceFrozen,
        };
        let mutation = match case {
            Case::GrantRevoked => Mutation::RevokeGrant {
                space_id: fixture.space_id.clone(),
                grant_id,
            },
            Case::SpaceFrozen => Mutation::Freeze {
                space_id: fixture.space_id.clone(),
            },
        };
        let reasoner = Arc::new(MutatingReasoner::new(
            owner_handle(&fixture).await,
            mutation,
            promote_verdict(),
        ));
        let handle = agent.with_providers(MindProviders {
            reasoner: Some(reasoner.clone()),
            policy_hook: Some(Arc::new(HumanReviewPolicy)),
            ..MindProviders::default()
        });
        let target = cognition_target(&carrier_id, None);
        let evidence = [Evidence {
            id: "ev_gate",
            text: "the north gate is closed at dusk",
        }];
        let key = "reg8-needs-review";
        let reject = reject_of(
            handle
                .deliberate(&Deliberation {
                    target: &target,
                    evidence: &evidence,
                    timeout: Duration::from_secs(5),
                    idempotency_key: Some(key),
                })
                .await,
        );
        assert_eq!(reasoner.calls(), 1);
        assert_eq!(
            reject.code, expected_code,
            "NeedsReview settlement must pass live admission: {reject:?}"
        );
        let (markers, receipts) = deliberate_settlement_writes(&fixture.store, key).await;
        assert_eq!(
            markers, 0,
            "a refused NeedsReview settlement writes no escalation marker"
        );
        assert_eq!(
            receipts, 0,
            "a refused NeedsReview settlement writes no deliberate receipt"
        );
        assert!(
            ok(owner.list_escalations().await).is_empty(),
            "a refused NeedsReview settlement leaves no listed escalation"
        );
        assert!(
            ok(owner.cognition_read().await).is_none(),
            "a refused NeedsReview settlement writes no cognition record"
        );
    }
}

#[tokio::test]
async fn consolidate_lease_lost_before_item_write_rejects_retryably_without_item_writes() {
    enum Case {
        Knowledge,
        Cognition,
    }
    for case in [Case::Knowledge, Case::Cognition] {
        let fixture = fixture().await;
        let owner = owner_handle(&fixture).await;
        let carrier_id = owner.carrier_entry_id().to_owned();
        let record_id = create_shared_record(
            &writer_handle(&fixture).await,
            &fixture.space_id,
            SUBJECT,
            "reg9-record",
            "Shared fact whose consolidation item must not land after lease loss.",
        )
        .await;
        let (target, reply) = match case {
            Case::Knowledge => (
                ConsolidateTarget::Knowledge,
                distill_reply(std::slice::from_ref(&record_id), None),
            ),
            Case::Cognition => (
                ConsolidateTarget::Cognition,
                append_cognition_reply(
                    &carrier_id,
                    &fixture.space_id,
                    "cog_reg9_lease_lost",
                    &record_id,
                    "memory_record",
                    "A cognition record whose item must not land after lease loss.",
                ),
            ),
        };
        let reasoner = Arc::new(BlockingReasoner::new(reply));
        let handle = Arc::new(owner_handle(&fixture).await.with_providers(MindProviders {
            reasoner: Some(reasoner.clone()),
            ..MindProviders::default()
        }));
        let knowledge_before = ok(owner.knowledge_list().await).len();
        let key = match case {
            Case::Knowledge => "reg9-lease-knowledge",
            Case::Cognition => "reg9-lease-cognition",
        };
        let subject = SUBJECT.to_owned();
        let owned_key = key.to_owned();
        let task = tokio::spawn(async move {
            handle
                .consolidate(&ConsolidateRequest {
                    subject_id: &subject,
                    context: None,
                    max_records: 32,
                    target,
                    idempotency_key: &owned_key,
                    cursor: None,
                })
                .await
        });
        tokio::time::timeout(Duration::from_secs(10), reasoner.entered.notified())
            .await
            .expect("the consolidation entered inference");
        let mut lease = fixture.store.connection().acquire().await.expect("conn");
        let changed = sqlx::query(
            "UPDATE memory_receipts SET owner_id = ? \
             WHERE space_id = ? AND op = 'mindcore.consolidate' \
               AND idempotency_key = ? AND status = 'pending'",
        )
        .bind("reg9-other-owner")
        .bind(&fixture.space_id)
        .bind(key)
        .execute(&mut *lease)
        .await
        .expect("simulate a lease takeover");
        assert_eq!(
            changed.rows_affected(),
            1,
            "the pending consolidate lease row is present before takeover"
        );
        drop(lease);

        reasoner.release.notify_one();
        let outcome = tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("the slow consolidation finishes after release")
            .expect("the slow consolidation task joins");
        let reject = reject_of(outcome);
        assert_eq!(
            reject.code,
            SpokeRejectCode::InternalError,
            "a lost lease must refuse with a retryable internal error: {reject:?}"
        );
        assert_eq!(
            details_str(&reject, "retry_class"),
            Some("retryable"),
            "a lost lease must be retryable: {reject:?}"
        );
        assert_eq!(
            ok(owner.knowledge_list().await).len(),
            knowledge_before,
            "no consolidated Knowledge entry may land after lease loss"
        );
        assert!(
            ok(owner.cognition_read().await).is_none(),
            "no consolidated cognition record may land after lease loss"
        );
    }
}

async fn auto_settle_frozen_deliberate_fails_closed(pre_frozen: bool, keyed: bool) {
    let fixture = fixture().await;
    let owner = owner_handle(&fixture).await;
    let carrier_id = owner.carrier_entry_id().to_owned();
    let carrier_before = ok(owner.knowledge_get(&carrier_id, None).await).revision;
    if pre_frozen {
        ok(owner
            .freeze(&freeze_request(&fixture.space_id, "r2-001-pre-freeze"))
            .await);
    }
    let reasoner: Arc<dyn Reasoner> = if pre_frozen {
        Arc::new(ReplyReasoner::new(promote_verdict()))
    } else {
        Arc::new(MutatingReasoner::new(
            owner_handle(&fixture).await,
            Mutation::Freeze {
                space_id: fixture.space_id.clone(),
            },
            promote_verdict(),
        ))
    };
    let handle = owner_handle(&fixture).await.with_providers(MindProviders {
        reasoner: Some(reasoner),
        ..MindProviders::default()
    });
    let target = cognition_target(&carrier_id, None);
    let evidence = [Evidence {
        id: "ev_gate",
        text: "the north gate is closed at dusk",
    }];
    let key = keyed.then_some("r2-001-default-policy");
    let reject = reject_of(
        handle
            .deliberate(&Deliberation {
                target: &target,
                evidence: &evidence,
                timeout: Duration::from_secs(5),
                idempotency_key: key,
            })
            .await,
    );
    assert_eq!(
        reject.code,
        SpokeRejectCode::SpaceFrozen,
        "default AutoSettle deliberate must refuse SpaceFrozen \
         (pre_frozen={pre_frozen}, keyed={keyed}): {reject:?}"
    );
    assert!(
        ok(owner.cognition_read().await).is_none(),
        "a frozen refusal appends no cognition record \
         (pre_frozen={pre_frozen}, keyed={keyed})"
    );
    assert_eq!(
        ok(owner.knowledge_get(&carrier_id, None).await).revision,
        carrier_before,
        "a frozen refusal leaves the carrier revision unchanged \
         (pre_frozen={pre_frozen}, keyed={keyed})"
    );
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let receipts: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_receipts \
         WHERE space_id = ? AND op = 'mindcore.deliberate'",
    )
    .bind(&fixture.space_id)
    .fetch_one(&mut *lease)
    .await
    .expect("count deliberate receipts");
    assert_eq!(
        receipts, 0,
        "a frozen refusal writes no mindcore.deliberate receipt \
         (pre_frozen={pre_frozen}, keyed={keyed})"
    );
}

#[tokio::test]
async fn auto_settle_deliberate_refuses_pre_frozen_unkeyed() {
    auto_settle_frozen_deliberate_fails_closed(true, false).await;
}

#[tokio::test]
async fn auto_settle_deliberate_refuses_pre_frozen_keyed() {
    auto_settle_frozen_deliberate_fails_closed(true, true).await;
}

#[tokio::test]
async fn auto_settle_deliberate_refuses_mid_flight_frozen_unkeyed() {
    auto_settle_frozen_deliberate_fails_closed(false, false).await;
}

#[tokio::test]
async fn auto_settle_deliberate_refuses_mid_flight_frozen_keyed() {
    auto_settle_frozen_deliberate_fails_closed(false, true).await;
}
