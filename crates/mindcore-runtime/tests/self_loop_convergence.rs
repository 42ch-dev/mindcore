//! Black-box convergence, escalation-queue, bounded-history and deliberation persistence contract
//! suite for the v0.7.0 self-loop convergence (Track 2A, AC-9..AC-13): findings 004, 005, 006,
//! 017, 021, 024.
//!
//! Every test drives a real temporary SQLite `MindStore` through the public `mindcore-runtime`
//! API and asserts only public outputs, persisted row counts, and durable markers.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_runtime::journal_dir;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::spoke::entry::{activation, TenantRepos};
use mindcore_runtime::{
    AbsorbCandidateOutcome, AbsorbPendingRequest, Capture, CognitionAppendRequest, CognitionTarget,
    CognitiveTaskKind, ConsolidateItemOutcome, ConsolidateRequest, ConsolidateTarget,
    DeliberateOutcome, Deliberation, Embedder, EmbeddingIdentity, Evidence, HostServices,
    HumanReviewPolicy, KnowledgeEntry, MemoryCandidatesReviewDecision, MemoryGrantsGrantRequest,
    MemoryGrantsRevokeRequest, MemoryRecordsCreateRequest, MemorySubjectsEnsureRequest,
    MemoryWriteReceiptState, Mind, MindEscalation, MindProviders, MindStore, OpenMode, Principal,
    Reasoner, SpiError, SpokeReject, SpokeRejectCode, SpokeResult, StructuredReasonRequest,
    TenantAuthorities,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const OWNER: &str = "caller_convergence_owner";
const AGENT: &str = "caller_convergence_agent";
const SUBJECT: &str = "subj_convergence";
const TENANT: &str = "acme";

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
    #[allow(dead_code)]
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
            display_name: Some("Self Loop Convergence".to_owned()),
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

/// Capture one note without a reasoner, leaving its candidate pending; returns candidate id.
async fn capture_pending(handle: &Mind, subject: &str, key: &str, text: &str) -> String {
    let content = json!({ "text": text });
    let ext = capture_extensions(key, text);
    let captured = value_of!(&ok(handle
        .capture(&capture(subject, None, &content, &ext, key))
        .await));
    captured["result"]["candidate_ids"][0]
        .as_str()
        .expect("captured candidate id")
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

fn revoke_request(space_id: &str, grant_id: &str, key: &str) -> MemoryGrantsRevokeRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "grant_id": grant_id,
        "expected_revision": 1,
        "idempotency_key": key,
    }))
    .expect("revoke request")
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

fn distill_reply(cited_record_ids: &[String]) -> Value {
    json!({
        "items": [{
            "action": "distill_knowledge",
            "canonical_name": "Distilled convergence fact",
            "summary": "A distilled fact derived from admitted Memory records.",
            "entry_type": "fact",
            "cited_record_ids": cited_record_ids,
        }]
    })
}

fn no_change_reply() -> Value {
    json!({ "items": [{ "action": "no_change" }] })
}

fn belief_record(
    carrier_id: &str,
    context_id: &str,
    record_id: &str,
    target_id: &str,
    statement: &str,
) -> Value {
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
            "target_id": target_id,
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
            "kind": "prior",
            "description": "the holder has always held this history belief"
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
        "target_id": "prop_convergence",
        "kind": "proposition",
    });
    if let Some(text) = text {
        value["text"] = json!(text);
    }
    serde_json::from_value(value).expect("valid cognition target")
}

fn prior_promote_verdict() -> Value {
    json!({
        "recommendation": { "kind": "promote", "target_kind": "belief" },
        "rationale": "the standing assumption carries the north gate state",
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

/// Consolidate reasoner returning one deterministic `distill_knowledge` item per prompt cluster.
struct DistillClustersReasoner {
    calls: AtomicUsize,
}

impl DistillClustersReasoner {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }

    #[allow(dead_code)]
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Reasoner for DistillClustersReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(request.task_kind, CognitiveTaskKind::Consolidate);
        let payload: Value = serde_json::from_str(request.user_payload).expect("payload JSON");
        let mut items = Vec::new();
        for cluster in payload["clusters"]
            .as_array()
            .expect("clusters array")
            .iter()
        {
            let record_ids: Vec<String> = cluster["record_ids"]
                .as_array()
                .expect("cluster record_ids")
                .iter()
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

// ---------------------------------------------------------------------------
// AC-9 (004 BUG-01 + 006 BUG-03): multi-cycle cursor drain and >512 pagination
// ---------------------------------------------------------------------------

async fn drain_stable_subject(record_count: usize) {
    let fixture = fixture().await;
    let writer = writer_handle(&fixture).await;
    let mut all_ids = BTreeSet::new();
    for index in 0..record_count {
        let record_id = create_shared_record(
            &writer,
            &fixture.space_id,
            SUBJECT,
            &format!("ac9a-record-{record_count}-{index}"),
            &format!("Stable subject record {index:03} for drain convergence."),
        )
        .await;
        all_ids.insert(record_id);
    }

    let reasoner = Arc::new(DistillClustersReasoner::new());
    let handle = owner_handle(&fixture).await.with_providers(MindProviders {
        reasoner: Some(reasoner.clone()),
        ..MindProviders::default()
    });

    let mut seen_cited = BTreeSet::new();
    let mut cursor: Option<String> = None;
    let mut cycles = 0usize;
    loop {
        let key = format!("ac9a-drain-{record_count}-{cycles}");
        let report = ok(handle
            .consolidate(&ConsolidateRequest {
                subject_id: SUBJECT,
                context: None,
                max_records: 32,
                target: ConsolidateTarget::Knowledge,
                idempotency_key: &key,
                cursor: cursor.as_deref(),
            })
            .await);
        for item in &report.items {
            if let ConsolidateItemOutcome::KnowledgeDistilled {
                cited_record_ids, ..
            } = item
            {
                seen_cited.extend(cited_record_ids.iter().cloned());
            }
        }
        if !report.has_more {
            assert_eq!(
                report.next_cursor, None,
                "the final page of a drained subject carries no next_cursor"
            );
            break;
        }
        let next = report
            .next_cursor
            .clone()
            .expect("has_more must return a next_cursor");
        assert_ne!(
            Some(next.as_str()),
            cursor.as_deref(),
            "the cursor must advance between cycles"
        );
        cursor = Some(next);
        cycles += 1;
        assert!(cycles < 40, "drain of {record_count} records must converge");
    }
    assert_eq!(
        seen_cited, all_ids,
        "every one of the {record_count} records must be processed across cursor cycles"
    );

    let live_after_drain = live_entry_ids(&ok(handle.knowledge_list().await));
    assert!(
        live_after_drain
            .iter()
            .any(|entry_id| entry_id.starts_with("ke_consolidate_")),
        "drain must settle at least one distilled Knowledge entry"
    );

    // Fresh idempotency keys re-reading the first page must not mint duplicate entries.
    for extra in 0..2 {
        let key = format!("ac9a-extra-{record_count}-{extra}");
        let report = ok(handle
            .consolidate(&ConsolidateRequest {
                subject_id: SUBJECT,
                context: None,
                max_records: 32,
                target: ConsolidateTarget::Knowledge,
                idempotency_key: &key,
                cursor: None,
            })
            .await);
        assert!(!report.replayed, "a fresh key is not a receipt replay");
    }
    let live_after_extra = live_entry_ids(&ok(handle.knowledge_list().await));
    assert_eq!(
        live_after_extra, live_after_drain,
        "extra cycles with fresh keys must not mint duplicate ke_consolidate_* entries"
    );
}

#[tokio::test]
async fn stable_subject_drains_across_cursor_cycles_without_duplicate_knowledge() {
    for record_count in [33usize, 257usize] {
        drain_stable_subject(record_count).await;
    }
}

#[tokio::test]
async fn consolidate_and_reindex_succeed_at_511_512_513_live_knowledge_entries() {
    for live_count in [511usize, 512usize, 513usize] {
        let fixture = fixture().await;
        let owner = owner_handle(&fixture).await;
        for index in 0..live_count {
            ok(owner
                .knowledge_put(
                    knowledge_entry(
                        &format!("ke_seed_{index}"),
                        &format!("Seed entry {index}"),
                        &format!("Seed summary {index} for collection capacity."),
                    ),
                    None,
                    &format!("ac9b-put-{live_count}-{index}"),
                )
                .await);
        }
        let record_id = capture_promote(
            &owner,
            SUBJECT,
            None,
            &format!("ac9b-record-{live_count}"),
            "Shared record distilled beside many live Knowledge entries.",
        )
        .await;
        let reasoner = Arc::new(ReplyReasoner::new(distill_reply(&[record_id])));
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
                idempotency_key: &format!("ac9b-consolidate-{live_count}"),
                cursor: None,
            })
            .await);
        assert_eq!(
            report.settled_knowledge_ids.len(),
            1,
            "consolidate settles under {live_count} live entries without COLLECTION_OVER_CAPACITY"
        );

        let embedder = Arc::new(CountingEmbedder::new());
        let reindex_handle = owner_handle(&fixture).await.with_providers(MindProviders {
            embedder: Some(embedder.clone()),
            ..MindProviders::default()
        });
        ok(reindex_handle.reindex_vectors().await);
        assert!(
            embedder.calls() > 0,
            "reindex embeds the paged live Knowledge entries under {live_count} entries"
        );
    }
}

// ---------------------------------------------------------------------------
// AC-10 (005 BUG-02): anti-starvation, cursor/skip_escalated, durable marker, single-shot discovery
// ---------------------------------------------------------------------------

#[tokio::test]
async fn escalated_head_candidates_do_not_starve_newer_settleable_candidate() {
    let fixture = fixture().await;
    let owner = owner_handle(&fixture).await;

    let mut escalated_ids = Vec::new();
    for index in 0..2 {
        let candidate_id = capture_pending(
            &owner,
            SUBJECT,
            &format!("ac10-escalate-{index}"),
            &format!("ESCALATE_ME pending conflict {index} awaiting human review."),
        )
        .await;
        escalated_ids.push(candidate_id);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let settle_text = "SETTLE_ME newer settleable candidate behind escalated head.";
    let settle_id = capture_pending(&owner, SUBJECT, "ac10-settle", settle_text).await;
    tokio::time::sleep(Duration::from_millis(10)).await;

    let reasoner = Arc::new(ActionReasoner::new());
    let handle = owner_handle(&fixture).await.with_providers(MindProviders {
        reasoner: Some(reasoner.clone()),
        ..MindProviders::default()
    });

    // First cycle: max_candidates=2 lands on the two older escalated candidates.
    let first = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 2,
            idempotency_key: "ac10-sweep-1",
            cursor: None,
            skip_escalated: false,
        })
        .await);
    assert_eq!(
        first.items.len(),
        2,
        "the head candidates fill the first cycle"
    );
    assert_eq!(
        first.items[0].candidate_id, escalated_ids[0],
        "the oldest escalated candidate is at the head"
    );
    assert!(
        first.items.iter().all(|item| matches!(
            item.outcome,
            AbsorbCandidateOutcome::Pending { .. }
        ) && item.escalation.is_some()),
        "the head candidates escalate and stay pending: {:?}",
        first.items
    );
    assert!(
        first.has_more,
        "the newer candidate remains behind the page"
    );
    let next_cursor = first
        .next_cursor
        .clone()
        .expect("has_more must return next_cursor");
    assert_eq!(reasoner.calls(), 2);

    // Follow-up cycle with cursor and skip_escalated advances to the newer candidate and settles it.
    let second = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 2,
            idempotency_key: "ac10-sweep-2",
            cursor: Some(next_cursor.as_str()),
            skip_escalated: true,
        })
        .await);
    assert!(
        second.items.iter().any(|item| {
            item.candidate_id == settle_id
                && matches!(item.outcome, AbsorbCandidateOutcome::Settled { .. })
        }),
        "the newer settleable candidate settles after advancing: {:?}",
        second.items
    );
    assert!(
        second
            .items
            .iter()
            .all(|item| !escalated_ids.contains(&item.candidate_id)),
        "skip_escalated skips the already-escalated candidates"
    );
    assert!(!second.has_more);
    let calls_after_second = reasoner.calls();
    assert_eq!(
        calls_after_second, 3,
        "only the settleable candidate invoked the Reasoner"
    );

    // A fresh idempotency_key still recognizes the durable candidate-keyed markers.
    let third = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 5,
            idempotency_key: "ac10-sweep-fresh-key",
            cursor: None,
            skip_escalated: false,
        })
        .await);
    assert_eq!(
        reasoner.calls(),
        calls_after_second,
        "the durable candidate-keyed marker must not invoke the Reasoner again"
    );
    for candidate_id in &escalated_ids {
        let item = third
            .items
            .iter()
            .find(|item| &item.candidate_id == candidate_id)
            .unwrap_or_else(|| {
                panic!("expected durable marker item for {candidate_id}: {third:?}")
            });
        assert!(
            item.escalation.is_some(),
            "the persisted escalation is returned under the fresh key"
        );
        assert!(matches!(
            item.outcome,
            AbsorbCandidateOutcome::Pending { .. }
        ));
    }

    // Single-shot `absorb` escalation is discoverable through `list_escalations`.
    let single_text = "ESCALATE_ME single-shot absorb needing review.";
    let content = json!({ "text": single_text });
    let ext = capture_extensions("ac10-single", single_text);
    let outcomes = ok(handle
        .absorb(&capture(SUBJECT, None, &content, &ext, "ac10-single"))
        .await);
    let single_id = match outcomes.as_slice() {
        [AbsorbCandidateOutcome::Pending { candidate_id }] => candidate_id.clone(),
        other => panic!("expected single-shot escalation Pending, got {other:?}"),
    };
    let escalations = ok(handle.list_escalations().await);
    let found = escalations
        .iter()
        .find(|escalation| escalation.candidate_id.as_deref() == Some(single_id.as_str()))
        .expect("single-shot absorb escalation must be discoverable via list_escalations");
    let MindEscalation {
        escalation_id,
        kind,
        subject_id,
        candidate_id,
        candidate_revision,
        rationale,
        cited_ids,
        proposed_draft,
    } = found;
    assert!(!escalation_id.is_empty());
    assert_eq!(kind, "absorb");
    assert_eq!(subject_id, SUBJECT);
    assert_eq!(candidate_id.as_deref(), Some(single_id.as_str()));
    assert!(
        candidate_revision.is_some(),
        "the actionable escalation names the candidate revision"
    );
    assert!(!rationale.trim().is_empty());
    let _ = (cited_ids, proposed_draft);
}

// ---------------------------------------------------------------------------
// AC-11 (017 BUG-10): propose draft, consolidate receipt, list/dismiss escalations with admission
// ---------------------------------------------------------------------------

fn tenant_principal(caller: &str) -> Principal {
    serde_json::from_value(json!({
        "principal_id": caller,
        "extensions": { "mindcore": { "tenant": TENANT } },
    }))
    .expect("tenant principal")
}

struct TenantFixture {
    _dir: TempDir,
    store: MindStore,
    repos: Arc<TenantRepos>,
    space_id: String,
    mind_id: String,
}

async fn tenant_fixture() -> TenantFixture {
    let dir = TempDir::new().expect("tempdir");
    let authorities = Arc::new(ok(TenantAuthorities::open(dir.path().join("root")).await));
    let tenant = ok(authorities.for_tenant(TENANT).await);
    ok(activation::activate(&tenant.connection).await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant(TENANT).await);
    let store = MindStore::from_tenant(&tenant, HostServices::single_threaded());
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: Some(MindId::new("spc_convergence_ac11")),
            display_name: Some("Convergence Escalations".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let space_id = created.id.as_str().to_owned();
    let handle =
        ok(Mind::open_authenticated(&store, tenant_principal(OWNER), &space_id, &repos).await);
    ensure_subject(&handle, &space_id, SUBJECT).await;
    let mind_id = space_id.clone();
    TenantFixture {
        _dir: dir,
        store,
        repos,
        space_id,
        mind_id,
    }
}

impl TenantFixture {
    async fn open(&self, caller: &str) -> Mind {
        ok(Mind::open_authenticated(
            &self.store,
            tenant_principal(caller),
            &self.mind_id,
            &self.repos,
        )
        .await)
    }
}

#[tokio::test]
async fn human_review_consolidate_escalation_exposes_draft_receipt_and_dismissal() {
    let fixture = tenant_fixture().await;
    let seed_handle = fixture.open(OWNER).await;
    let record_id = capture_promote(
        &seed_handle,
        SUBJECT,
        None,
        "ac11-record",
        "Shared fact held for human review during consolidation.",
    )
    .await;

    let reasoner = Arc::new(ReplyReasoner::new(distill_reply(&[record_id])));
    let handle = fixture.open(OWNER).await.with_providers(MindProviders {
        reasoner: Some(reasoner),
        policy_hook: Some(Arc::new(HumanReviewPolicy)),
        ..MindProviders::default()
    });
    let report = ok(handle
        .consolidate(&ConsolidateRequest {
            subject_id: SUBJECT,
            context: None,
            max_records: 32,
            target: ConsolidateTarget::Knowledge,
            idempotency_key: "ac11-hold-key",
            cursor: None,
        })
        .await);
    assert!(
        report
            .items
            .iter()
            .all(|item| matches!(item, ConsolidateItemOutcome::Escalated { .. })),
        "HumanReviewPolicy holds the write proposal: {:?}",
        report.items
    );
    assert!(!report.escalations.is_empty());
    assert!(
        report
            .escalations
            .iter()
            .all(|escalation| escalation.proposed_draft.is_some()),
        "held consolidate escalations expose the proposed draft: {:?}",
        report.escalations
    );
    assert_eq!(
        report.escalations[0].proposed_action.as_deref(),
        Some("distill_knowledge")
    );

    // The committed consolidate receipt is readable under its operation name.
    let admin = fixture.open(OWNER).await;
    let receipt = ok(admin
        .memory_write_receipt("mindcore.consolidate", "ac11-hold-key")
        .await)
    .expect("consolidate receipt is readable");
    assert!(
        matches!(receipt.state, MemoryWriteReceiptState::Committed { .. }),
        "the consolidate receipt is committed: {receipt:?}"
    );

    let escalations = ok(admin.list_escalations().await);
    let held = escalations
        .iter()
        .find(|escalation| {
            escalation.kind == "consolidate"
                && escalation.subject_id == SUBJECT
                && escalation.proposed_draft.is_some()
        })
        .expect("held consolidate escalation is returned by list_escalations");
    let held_id = held.escalation_id.clone();
    assert!(!held.rationale.trim().is_empty());

    let dismissed = ok(admin.dismiss_escalation(&held_id).await);
    assert_eq!(
        dismissed.escalation_id, held_id,
        "dismiss answers the escalation it dismissed"
    );
    let after_dismiss = ok(admin.list_escalations().await);
    assert!(
        after_dismiss
            .iter()
            .all(|escalation| escalation.escalation_id != held_id),
        "a dismissed escalation disappears from list_escalations"
    );

    // A live grant covering recall may list/dismiss; revoking it refuses both without dismissing.
    let grant = value_of!(&ok(admin
        .issue_grant(&grant_request(
            &fixture.space_id,
            AGENT,
            &["recall", "knowledge_read", "knowledge_write"],
            "ac11-agent-grant",
        ))
        .await));
    let grant_id = grant["result"]["grant_id"]
        .as_str()
        .expect("grant id")
        .to_owned();
    let agent = fixture.open(AGENT).await;
    ok(agent.list_escalations().await);

    // Create one more held escalation with a fresh key using the real record id.
    let seed_handle_2 = fixture.open(OWNER).await;
    let record_id_2 = capture_promote(
        &seed_handle_2,
        SUBJECT,
        None,
        "ac11-record-2",
        "Second shared fact held for human review.",
    )
    .await;
    let reasoner_2 = Arc::new(ReplyReasoner::new(distill_reply(&[record_id_2])));
    let hold_handle = fixture.open(OWNER).await.with_providers(MindProviders {
        reasoner: Some(reasoner_2),
        policy_hook: Some(Arc::new(HumanReviewPolicy)),
        ..MindProviders::default()
    });
    ok(hold_handle
        .consolidate(&ConsolidateRequest {
            subject_id: SUBJECT,
            context: None,
            max_records: 32,
            target: ConsolidateTarget::Knowledge,
            idempotency_key: "ac11-hold-key-2",
            cursor: None,
        })
        .await);
    let before_revoke = ok(admin.list_escalations().await);
    let second_id = before_revoke
        .iter()
        .find(|escalation| {
            escalation.kind == "consolidate"
                && escalation.escalation_id != held_id
                && escalation.proposed_draft.is_some()
        })
        .expect("second held escalation present")
        .escalation_id
        .clone();

    ok(admin
        .revoke_grant(&revoke_request(&fixture.space_id, &grant_id, "ac11-revoke"))
        .await);

    let list_reject = reject_of(agent.list_escalations().await);
    assert!(
        matches!(
            list_reject.code,
            SpokeRejectCode::NotAuthorized | SpokeRejectCode::NotFound
        ),
        "revoked grant must refuse list_escalations: {list_reject:?}"
    );
    let dismiss_reject = reject_of(agent.dismiss_escalation(&second_id).await);
    assert!(
        matches!(
            dismiss_reject.code,
            SpokeRejectCode::NotAuthorized | SpokeRejectCode::NotFound
        ),
        "revoked grant must refuse dismiss_escalation: {dismiss_reject:?}"
    );
    let still_there = ok(admin.list_escalations().await);
    assert!(
        still_there
            .iter()
            .any(|escalation| escalation.escalation_id == second_id),
        "a refused dismissal leaves the durable marker in place"
    );
}

// ---------------------------------------------------------------------------
// AC-12 (021 PERF-01): bounded cognition history in consolidate/deliberate payloads
// ---------------------------------------------------------------------------

#[tokio::test]
async fn consolidate_and_deliberate_payloads_bound_cognition_history() {
    let fixture = fixture().await;
    let owner = owner_handle(&fixture).await;
    let carrier_id = owner.carrier_entry_id().to_owned();
    let mut carrier_revision = ok(owner.knowledge_get(&carrier_id, None).await)
        .revision
        .expect("carrier revision");
    for index in 0..200usize {
        let record = belief_record(
            &carrier_id,
            &fixture.space_id,
            &format!("cog_history_{index}"),
            &format!("prop_history_{index}"),
            &format!("History belief record number {index}."),
        );
        let outcome = ok(owner
            .cognition_append(CognitionAppendRequest {
                record,
                expected_carrier_revision: carrier_revision,
                idempotency_key: format!("ac12-cog-{index}"),
            })
            .await);
        carrier_revision = outcome.carrier_revision;
    }
    let newest_id = "cog_history_199".to_owned();
    let baseline_cognition_rows = count_rows(&fixture.store, "cognition_records").await;
    assert!(
        baseline_cognition_rows >= 200,
        "200 cognition rows are seeded: {baseline_cognition_rows}"
    );

    capture_promote(
        &owner,
        SUBJECT,
        None,
        "ac12-record",
        "Shared record consolidated beside a long cognition history.",
    )
    .await;

    // Consolidate prompt: bounded latest window + mind_state.
    let consolidate_reasoner = Arc::new(ReplyReasoner::new(no_change_reply()));
    let consolidate_handle = owner_handle(&fixture).await.with_providers(MindProviders {
        reasoner: Some(consolidate_reasoner.clone()),
        ..MindProviders::default()
    });
    ok(consolidate_handle
        .consolidate(&ConsolidateRequest {
            subject_id: SUBJECT,
            context: None,
            max_records: 32,
            target: ConsolidateTarget::Both,
            idempotency_key: "ac12-consolidate",
            cursor: None,
        })
        .await);
    let consolidate_payload: Value = serde_json::from_str(&consolidate_reasoner.last_payload())
        .expect("consolidate payload JSON");
    let consolidation_cognition = consolidate_payload["cognition"]
        .as_array()
        .expect("consolidate payload carries cognition array");
    assert!(
        consolidation_cognition.len() <= 64,
        "consolidate cognition history is bounded to at most 64: {}",
        consolidation_cognition.len()
    );
    assert!(
        consolidation_cognition
            .iter()
            .any(|record| record["record_id"].as_str() == Some(newest_id.as_str())),
        "the bounded window includes the newest cognition record"
    );
    assert!(
        consolidate_payload
            .get("mind_state")
            .is_some_and(|state| !state.is_null()),
        "consolidate payload carries mind_state"
    );

    // Deliberate prompt: bounded latest window + mind_state.
    let target = cognition_target(&carrier_id, None);
    let evidence = [Evidence {
        id: "ev_gate",
        text: "the north gate is closed at dusk",
    }];
    let deliberate_reasoner = Arc::new(ReplyReasoner::new(prior_promote_verdict()));
    let deliberate_handle = owner_handle(&fixture).await.with_providers(MindProviders {
        reasoner: Some(deliberate_reasoner.clone()),
        ..MindProviders::default()
    });
    ok(deliberate_handle
        .deliberate(&Deliberation {
            target: &target,
            evidence: &evidence,
            timeout: Duration::from_secs(5),
            idempotency_key: Some("ac12-deliberate"),
        })
        .await);
    let deliberate_payload: Value =
        serde_json::from_str(&deliberate_reasoner.last_payload()).expect("deliberate payload JSON");
    let deliberate_cognition = deliberate_payload["cognition"]
        .as_array()
        .expect("deliberate payload carries cognition array");
    assert!(
        deliberate_cognition.len() <= 64,
        "deliberate cognition history is bounded to at most 64: {}",
        deliberate_cognition.len()
    );
    assert!(
        deliberate_cognition
            .iter()
            .any(|record| record["record_id"].as_str() == Some(newest_id.as_str())),
        "the bounded window includes the newest cognition record"
    );
    assert!(
        deliberate_payload
            .get("mind_state")
            .is_some_and(|state| !state.is_null()),
        "deliberate payload carries mind_state"
    );

    let after_cognition_rows = count_rows(&fixture.store, "cognition_records").await;
    assert!(
        after_cognition_rows >= 200,
        "SQLite keeps the full cognition append log: {after_cognition_rows}"
    );
}

async fn count_rows(store: &MindStore, table: &str) -> i64 {
    let mut lease = store.connection().acquire().await.expect("conn");
    let sql = match table {
        "cognition_records" => "SELECT COUNT(*) FROM cognition_records",
        other => panic!("unexpected table in test query: {other}"),
    };
    sqlx::query_scalar(sql)
        .fetch_one(&mut *lease)
        .await
        .unwrap_or_else(|error| panic!("count {table}: {error}"))
}

// ---------------------------------------------------------------------------
// AC-13 (024 DEBT-03): publisher-less SharedSqlite deliberate, replay, lint, durable NeedsReview
// ---------------------------------------------------------------------------

#[tokio::test]
async fn shared_sqlite_deliberate_settles_replays_lints_and_records_needs_review_marker() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("shared.sqlite3");
    let writer_store = MindStore::open(&db_path).await.expect("open writer");
    let created = ok(minds::create(
        &writer_store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Convergence Deliberate".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let mind_id = created.id.clone();
    let carrier_id = created.carrier_entry_id.clone();

    let shared_store = MindStore::open_with_mode(&db_path, OpenMode::Auto)
        .await
        .expect("open shared store");
    assert_eq!(
        shared_store.access_mode(),
        mindcore_runtime::AccessMode::SharedSqlite
    );
    let evidence = [Evidence {
        id: "ev_gate",
        text: "the north gate is closed at dusk",
    }];
    let timeout = Duration::from_secs(5);

    // Publisher-less SharedSqlite settles a promotion.
    let target = cognition_target(&carrier_id, None);
    let settle_reasoner = Arc::new(ReplyReasoner::new(prior_promote_verdict()));
    let settle_handle = ok(Mind::open(&shared_store, &CallerId::new(OWNER), &mind_id).await)
        .with_providers(MindProviders {
            reasoner: Some(settle_reasoner.clone()),
            ..MindProviders::default()
        });
    let deliberation = Deliberation {
        target: &target,
        evidence: &evidence,
        timeout,
        idempotency_key: Some("ac13-settle-key"),
    };
    let first = ok(settle_handle.deliberate(&deliberation).await);
    let first_record_id = match &first {
        DeliberateOutcome::Settled { record, .. } => value_of!(record)["record_id"]
            .as_str()
            .expect("record id")
            .to_owned(),
        other => panic!("expected Settled on publisher-less SharedSqlite, got {other:?}"),
    };
    assert_eq!(settle_reasoner.calls(), 1);

    // Same idempotency key replays with zero Reasoner calls.
    let second = ok(settle_handle.deliberate(&deliberation).await);
    let second_record_id = match &second {
        DeliberateOutcome::Settled { record, .. } => value_of!(record)["record_id"]
            .as_str()
            .expect("record id")
            .to_owned(),
        other => panic!("expected Settled replay, got {other:?}"),
    };
    assert_eq!(
        second_record_id, first_record_id,
        "replay returns the committed cognition record"
    );
    assert_eq!(
        settle_reasoner.calls(),
        1,
        "idempotent deliberate replay must make zero Reasoner calls"
    );

    // NeedsReview is durable and replay-stable.
    let review_reasoner = Arc::new(ReplyReasoner::new(prior_promote_verdict()));
    let review_handle = ok(Mind::open(&shared_store, &CallerId::new(OWNER), &mind_id).await)
        .with_providers(MindProviders {
            reasoner: Some(review_reasoner.clone()),
            policy_hook: Some(Arc::new(HumanReviewPolicy)),
            ..MindProviders::default()
        });
    let review_deliberation = Deliberation {
        target: &target,
        evidence: &evidence,
        timeout,
        idempotency_key: Some("ac13-review-key"),
    };
    let review_first = ok(review_handle.deliberate(&review_deliberation).await);
    assert!(
        matches!(review_first, DeliberateOutcome::NeedsReview { .. }),
        "HumanReviewPolicy holds the verdict as NeedsReview: {review_first:?}"
    );
    assert_eq!(review_reasoner.calls(), 1);
    let review_replay = ok(review_handle.deliberate(&review_deliberation).await);
    assert!(matches!(
        review_replay,
        DeliberateOutcome::NeedsReview { .. }
    ));
    assert_eq!(
        review_reasoner.calls(),
        1,
        "NeedsReview replay makes zero Reasoner calls"
    );
    let escalations = ok(review_handle.list_escalations().await);
    assert!(
        escalations
            .iter()
            .any(|escalation| escalation.kind == "deliberate"),
        "NeedsReview leaves a durable marker discoverable via list_escalations: {escalations:?}"
    );

    // Invalid record content is rejected with WRITE_LINT_FAILED.
    let rows_before = count_rows(&shared_store, "cognition_records").await;
    let bad_target = cognition_target(&carrier_id, Some("authorization sk-1234567890abcdef"));
    let lint_reasoner = Arc::new(ReplyReasoner::new(prior_promote_verdict()));
    let lint_handle = ok(Mind::open(&shared_store, &CallerId::new(OWNER), &mind_id).await)
        .with_providers(MindProviders {
            reasoner: Some(lint_reasoner),
            ..MindProviders::default()
        });
    let reject = reject_of(
        lint_handle
            .deliberate(&Deliberation {
                target: &bad_target,
                evidence: &evidence,
                timeout,
                idempotency_key: Some("ac13-lint-key"),
            })
            .await,
    );
    write_lint_failed(&reject);
    let rows_after = count_rows(&shared_store, "cognition_records").await;
    assert_eq!(
        rows_after, rows_before,
        "the WriteLint refusal writes no cognition record"
    );
    drop(writer_store);
}

// ---------------------------------------------------------------------------
// Track 4A regression hardening (REG-007): consolidate receipt lookup coverage
// ---------------------------------------------------------------------------

#[tokio::test]
async fn consolidate_receipt_lookup_requires_knowledge_read() {
    let fixture = tenant_fixture().await;
    let owner = fixture.open(OWNER).await;
    let record_id = capture_promote(
        &owner,
        SUBJECT,
        None,
        "reg7-record",
        "Shared fact for the consolidate receipt lookup.",
    )
    .await;
    ok(owner
        .issue_grant(&grant_request(
            &fixture.space_id,
            AGENT,
            &["recall", "knowledge_write"],
            "reg7-recall-write",
        ))
        .await);
    let read_grant = value_of!(&ok(owner
        .issue_grant(&grant_request(
            &fixture.space_id,
            AGENT,
            &["knowledge_read"],
            "reg7-knowledge-read",
        ))
        .await));
    let read_grant_id = read_grant["result"]["grant_id"]
        .as_str()
        .expect("knowledge_read grant id")
        .to_owned();
    let reasoner = Arc::new(ReplyReasoner::new(no_change_reply()));
    let agent = fixture.open(AGENT).await.with_providers(MindProviders {
        reasoner: Some(reasoner.clone()),
        ..MindProviders::default()
    });
    let request = ConsolidateRequest {
        subject_id: SUBJECT,
        context: None,
        max_records: 32,
        target: ConsolidateTarget::Knowledge,
        idempotency_key: "reg7-consolidate",
        cursor: None,
    };
    let first = ok(agent.consolidate(&request).await);
    assert!(!first.replayed);
    assert_eq!(reasoner.calls(), 1);
    let _ = record_id;

    let receipt = ok(agent
        .memory_write_receipt("mindcore.consolidate", "reg7-consolidate")
        .await)
    .expect("the consolidate receipt answers while knowledge_read is live");
    assert!(
        matches!(receipt.state, MemoryWriteReceiptState::Committed { .. }),
        "the consolidate receipt is committed: {receipt:?}"
    );

    ok(owner
        .revoke_grant(&revoke_request(
            &fixture.space_id,
            &read_grant_id,
            "reg7-revoke-read",
        ))
        .await);

    let reject = reject_of(
        agent
            .memory_write_receipt("mindcore.consolidate", "reg7-consolidate")
            .await,
    );
    assert_eq!(
        reject.code,
        SpokeRejectCode::NotAuthorized,
        "a consolidate receipt lookup requires knowledge_read: {reject:?}"
    );
}
