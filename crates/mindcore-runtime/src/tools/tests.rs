//! The tool mapping: the closed argument/result shapes, the authenticated peer resolved to an
//! admitted `Principal`, and the reject kinds a failed workflow surfaces.
//!
//! The handler's responder binding (weak session handle, authenticated peer) is exercised by the
//! loopback task; here the serving path is driven with an already authenticated peer id. The
//! mapping is crate-internal, so these assertions live beside it rather than behind a public API.

use std::sync::Mutex;

use async_trait::async_trait;

use mindcore_spi::{
    AbsorbCandidateOutcome, ContextPack, DeliberateOutcome, DeliberateRequest, DomainLens,
    MindCapabilities, MindWorkflows, Reasoner, SpiError, StructuredReasonRequest,
};
use mindcore_sqlite::ConnectionHandle;
use spoke_operations::{spoke_reject, validate_tool_arguments};
use spoke_schemas::{CognitionRecord, Judgment, KnowledgeEntry, RetainedRecord};
// The registry seed opens its own `BEGIN` on the leased connection.
use sqlx::Connection as _;

use super::*;

/// A workflow engine that records what it was handed and answers a configured result.
#[derive(Default)]
struct Fake {
    recall: Mutex<Option<Result<ContextPack, SpiError>>>,
    absorb: Mutex<Option<Result<Vec<AbsorbCandidateOutcome>, SpiError>>>,
    deliberate: Mutex<Option<Result<DeliberateOutcome, SpiError>>>,
    seen: Mutex<Vec<String>>,
}

impl Fake {
    fn reply_recall(&self, result: Result<ContextPack, SpiError>) {
        *self.recall.lock().expect("recall reply") = Some(result);
    }

    fn reply_absorb(&self, result: Result<Vec<AbsorbCandidateOutcome>, SpiError>) {
        *self.absorb.lock().expect("absorb reply") = Some(result);
    }

    fn reply_deliberate(&self, result: Result<DeliberateOutcome, SpiError>) {
        *self.deliberate.lock().expect("deliberate reply") = Some(result);
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("seen calls").clone()
    }

    fn record(&self, call: String) {
        self.seen.lock().expect("seen calls").push(call);
    }
}

#[async_trait]
impl MindWorkflows for Fake {
    async fn recall_context(
        &self,
        principal: &Principal,
        request: &MemoryRecallRequest,
        max_tokens: NonZeroUsize,
        _caps: &MindCapabilities<'_>,
    ) -> Result<ContextPack, SpiError> {
        self.record(format!(
            "recall:{}:{}:{}",
            principal.principal_id.as_str(),
            request.space_id.as_str(),
            max_tokens
        ));
        self.recall
            .lock()
            .expect("recall reply")
            .clone()
            .expect("a recall reply is configured")
    }

    async fn absorb(
        &self,
        principal: &Principal,
        request: &MemoryCaptureRequest,
        _lens: Option<&dyn DomainLens>,
        _caps: &MindCapabilities<'_>,
    ) -> Result<Vec<AbsorbCandidateOutcome>, SpiError> {
        self.record(format!(
            "absorb:{}:{}",
            principal.principal_id.as_str(),
            request.idempotency_key.as_str()
        ));
        self.absorb
            .lock()
            .expect("absorb reply")
            .clone()
            .expect("an absorb reply is configured")
    }

    async fn deliberate(
        &self,
        principal: &Principal,
        request: DeliberateRequest<'_>,
        _lens: Option<&dyn DomainLens>,
        _caps: &MindCapabilities<'_>,
    ) -> Result<DeliberateOutcome, SpiError> {
        let evidence: Vec<&str> = request.evidence.iter().map(|item| item.id).collect();
        self.record(format!(
            "deliberate:{}:{}:{}:{}:{}",
            principal.principal_id.as_str(),
            request.space_id,
            request.subject_id.unwrap_or(""),
            request.timeout.as_millis(),
            evidence.join(",")
        ));
        self.deliberate
            .lock()
            .expect("deliberate reply")
            .clone()
            .expect("a deliberate reply is configured")
    }

    async fn route_recall(
        &self,
        _principal: &Principal,
        _request: &mindcore_spi::RouteRecallRequest<'_>,
        _lens: Option<&dyn DomainLens>,
        _caps: &MindCapabilities<'_>,
    ) -> Result<mindcore_spi::RoutedPack, SpiError> {
        Err(SpiError::RouterUnavailable)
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

fn principal() -> Principal {
    serde_json::from_value(json!({ "principal_id": "prn_driver", "extensions": {} }))
        .expect("principal JSON matches the schema")
}

fn admission() -> MemoryAdmission {
    Arc::new(|peer_id: &str| match peer_id {
        "peer-driver" => SpokeResult::Ok(principal()),
        _ => spoke_reject(
            SpokeRejectCode::NotAuthorized,
            format!("peer {peer_id} holds no workflow admission"),
            None,
        ),
    })
}

/// A store connection seeded with the registry rows the carrier resolution reads: the handler
/// looks the carrier entry id up in the registry row of the request's space, so the probe seeds
/// the one row the tests name.
async fn registry_connection() -> ConnectionHandle {
    let dir = tempfile::TempDir::new().expect("a scratch directory");
    let store = mindcore_sqlite::MindStore::open(&dir.path().join("registry.db"))
        .await
        .expect("a migrated store");
    let connection = store.connection();
    let mut lease = connection.acquire().await.expect("the store's connection");
    // The seed is an independent writer: it opens SQLx's own begin on the lease and commits it
    // before the handler runs.
    let mut transaction = lease
        .begin_with("BEGIN")
        .await
        .expect("the seed transaction");
    // The registry rows, the entries they name and the grants are seeded in one order that the
    // deferred keys settle at commit, so no statement depends on the order of the seed.
    sqlx::query("PRAGMA defer_foreign_keys = ON")
        .execute(&mut *transaction)
        .await
        .expect("defer the seed's foreign keys");
    sqlx::query(
        "INSERT INTO minds (space_id, knowledge_collection, carrier_entry_id) VALUES ('spc_1', 'wren', 'ke_wren')",
    )
    .execute(&mut *transaction)
    .await
    .expect("seed mind row");
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, \
          context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES ('grt_probe', 'spc_1', NULL, 'prn_driver', '[\"knowledge_read\"]', '[]', 0, NULL, NULL, 1, '2026-11-21T00:00:00Z')",
    )
    .execute(&mut *transaction)
    .await
    .expect("seed probe grant");
    sqlx::query(
        "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, updated_at) \
         VALUES ('wren', 'ke_wren', 1, ?, '2026-11-21T00:00:00Z', '2026-11-21T00:00:00Z')",
    )
    .bind(
        serde_json::json!({
            "schema_version": 1,
            "entry_id": "ke_wren",
            "entry_type": "note",
            "canonical_name": "wren's carrier",
            "status": "confirmed",
            "revision": 1,
            "body": { "summary": "what this holder currently holds" },
            "modules": { "cognition": { "records": [], "world_facts": [], "extensions": {} } },
            "extensions": {},
        })
        .to_string(),
    )
    .execute(&mut *transaction)
    .await
    .expect("seed the carrier entry");
    sqlx::query(
        "INSERT INTO cognition_records (collection, entry_id, append_seq, record_id, payload, \
         append_prior_shape) VALUES ('wren', 'ke_wren', 1, 'cog_1', ?, NULL)",
    )
    .bind(
        serde_json::to_value(cognition())
            .expect("the cognition fixture serializes")
            .to_string(),
    )
    .execute(&mut *transaction)
    .await
    .expect("seed the committed judgment");
    sqlx::query(
        "INSERT INTO minds (space_id, knowledge_collection, carrier_entry_id) \
         VALUES ('spc_2', 'mora', 'ke_mora')",
    )
    .execute(&mut *transaction)
    .await
    .expect("seed the fresh mind row");
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, \
          context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES ('grt_fresh', 'spc_2', NULL, 'prn_driver', '[\"knowledge_read\"]', '[]', 0, NULL, NULL, 1, '2026-11-21T00:00:00Z')",
    )
    .execute(&mut *transaction)
    .await
    .expect("seed the fresh grant");
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, superseded_by, created_at, updated_at) \
         VALUES ('mora', 'ke_mora', 1, ?, NULL, '2026-11-21T00:00:00Z', '2026-11-21T00:00:00Z')",
    )
    .bind(
        serde_json::json!({
            "schema_version": 1,
            "entry_id": "ke_mora",
            "entry_type": "note",
            "canonical_name": "mora's carrier",
            "status": "confirmed",
            "revision": 1,
            "body": { "summary": "a holder that has not judged anything yet" },
            "modules": { "cognition": { "records": [], "world_facts": [], "extensions": {} } },
            "extensions": {},
        })
        .to_string(),
    )
    .execute(&mut *transaction)
    .await
    .expect("seed the fresh carrier entry");
    sqlx::query(
        "INSERT INTO minds (space_id, knowledge_collection, carrier_entry_id) \
         VALUES ('spc_3', 'ghost', 'ke_ghost')",
    )
    .execute(&mut *transaction)
    .await
    .expect("seed the ghost mind row");
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, \
          context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES ('grt_ghost', 'spc_3', NULL, 'prn_other', '[\"knowledge_read\"]', '[]', 0, NULL, NULL, 1, '2026-11-21T00:00:00Z')",
    )
    .execute(&mut *transaction)
    .await
    .expect("seed the ghost grant");
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, superseded_by, created_at, updated_at) \
         VALUES ('ghost', 'ke_ghost', 1, ?, NULL, '2026-11-21T00:00:00Z', '2026-11-21T00:00:00Z')",
    )
    .bind(
        serde_json::json!({
            "schema_version": 1,
            "entry_id": "ke_ghost",
            "entry_type": "note",
            "canonical_name": "ghost's carrier",
            "status": "confirmed",
            "revision": 1,
            "body": { "summary": "a holder only another principal is admitted to" },
            "modules": { "cognition": { "records": [], "world_facts": [], "extensions": {} } },
            "extensions": {},
        })
        .to_string(),
    )
    .execute(&mut *transaction)
    .await
    .expect("seed the ghost carrier entry");
    sqlx::query(
        "INSERT INTO minds (space_id, knowledge_collection, carrier_entry_id) \
         VALUES ('spc_4', 'ash', 'ke_ash')",
    )
    .execute(&mut *transaction)
    .await
    .expect("seed the underprivileged mind row");
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, \
          context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES ('grt_recall_only', 'spc_4', NULL, 'prn_driver', '[\"recall\"]', '[]', 0, NULL, NULL, 1, '2026-11-21T00:00:00Z')",
    )
    .execute(&mut *transaction)
    .await
    .expect("seed the underprivileged grant");
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, superseded_by, created_at, updated_at) \
         VALUES ('ash', 'ke_ash', 1, ?, NULL, '2026-11-21T00:00:00Z', '2026-11-21T00:00:00Z')",
    )
    .bind(
        serde_json::json!({
            "schema_version": 1,
            "entry_id": "ke_ash",
            "entry_type": "note",
            "canonical_name": "ash's carrier",
            "status": "confirmed",
            "revision": 1,
            "body": { "summary": "a holder this caller may not read" },
            "modules": { "cognition": { "records": [], "world_facts": [], "extensions": {} } },
            "extensions": {},
        })
        .to_string(),
    )
    .execute(&mut *transaction)
    .await
    .expect("seed the underprivileged carrier entry");
    for space in ["spc_1", "spc_2", "spc_3", "spc_4"] {
        sqlx::query(
            "INSERT INTO memory_spaces \
             (space_id, display_name, authority_host_id, authority_generation, status, revision, \
              created_at) \
             VALUES (?, NULL, 'host_1', 1, 'active', 1, '2026-11-21T00:00:00Z')",
        )
        .bind(space)
        .execute(&mut *transaction)
        .await
        .expect("seed the space row");
    }
    transaction.commit().await.expect("the seed commits");
    connection
}

async fn tools(fake: Arc<Fake>) -> WorkflowTools {
    tools_over(fake, registry_connection().await).await
}

async fn tools_over(fake: Arc<Fake>, connection: ConnectionHandle) -> WorkflowTools {
    tools_over_services(
        fake,
        connection,
        mindcore_spi::HostServices::single_threaded(),
    )
    .await
}

/// A reasoner the mapping tests never call: the fake workflow answers every deliberate call.
struct StubReasoner;

#[async_trait]
impl Reasoner for StubReasoner {
    async fn reason_structured(
        &self,
        _request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        Err(SpiError::ReasonerUnavailable)
    }
}

async fn tools_over_services(
    fake: Arc<Fake>,
    connection: ConnectionHandle,
    services: HostServices,
) -> WorkflowTools {
    WorkflowTools::new(
        fake,
        admission(),
        MindProviders {
            reasoner: Some(Arc::new(StubReasoner)),
            ..MindProviders::default()
        },
        services,
        connection,
    )
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: unexpectedly rejected with {reject:?}"),
    }
}

/// One refusal rendered the way a peer decodes it from the wire: the code string, the message and
/// the details, and nothing else.
fn wire_refusal(reject: &SpokeReject) -> String {
    json!({
        "code": reject.code.as_str(),
        "message": reject.message,
        "details": reject.details,
    })
    .to_string()
}

fn expect_reject<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(value) => panic!("{context}: unexpectedly accepted with {value:?}"),
    }
}

fn record() -> RetainedRecord {
    serde_json::from_value(json!({
        "schema_version": 1,
        "record_id": "rec_1",
        "space_id": "spc_1",
        "subject_id": "subj_1",
        "kind": "fact",
        "content": { "text": "the north gate is closed at dusk" },
        "scope": { "visibility": "shared" },
        "provenance": {
            "source_context_ids": ["ctx_a"],
            "anchors": [],
            "captured_by": "prn_driver",
            "captured_at": "2026-11-20T09:00:00Z"
        },
        "created_at": "2026-11-20T09:00:00Z",
        "updated_at": "2026-11-20T09:00:00Z",
        "revision": 1,
        "extensions": {}
    }))
    .expect("record JSON matches the schema")
}

fn entry() -> KnowledgeEntry {
    serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": "ke_1",
        "entry_type": "location",
        "canonical_name": "north gate",
        "status": "confirmed",
        "body": { "summary": "the north gate closes at dusk" },
        "revision": 1,
        "extensions": {}
    }))
    .expect("entry JSON matches the schema")
}

/// One current-view belief over the north-gate proposition.
fn cognition() -> CognitionRecord {
    serde_json::from_value(json!({
        "kind": "belief",
        "order": 1,
        "record_id": "cog_1",
        "holder": { "kind": "knowledge_entry", "namespace": "mindcore", "id": "ke_wren" },
        "target": {
            "carrier": { "kind": "knowledge_entry", "namespace": "mindcore", "id": "ke_gate" },
            "target_id": "prop_gate_closed",
            "kind": "proposition"
        },
        "assessor": { "kind": "knowledge_entry", "namespace": "mindcore", "id": "ke_wren" },
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": [{ "kind": "memory_record", "namespace": "mindcore", "id": "rec_1" }]
        },
        "assessment_context": { "context_id": "ctx_dusk" },
        "effective_at": "2026-11-20T18:00:00Z",
        "assessed_at": "2026-11-20T18:05:00Z",
        "view": "current",
        "q": {
            "value": 0.7,
            "assertion": "belief_attribution",
            "method": "single_self_report",
            "calibration": "uncalibrated"
        },
        "extensions": {}
    }))
    .expect("cognition record JSON matches the schema")
}

/// One validated `spoke-judgment` projection, as the workflow emits it.
fn judgment() -> Judgment {
    serde_json::from_value(json!({
        "schema_version": 1,
        "judgment_id": "jd_test",
        "judgment_kind": "mindcore:deliberate",
        "target": {
            "kind": "proposition",
            "id": "prop_gate_closed",
            "namespace": "mindcore"
        },
        "evidence": [{
            "kind": "memory_record",
            "namespace": "mindcore",
            "id": "rec_1",
            "revision": 3
        }],
        "verdict": {
            "outcome": "mindcore:settled",
            "detail": { "recommendation": { "kind": "promote" } }
        },
        "basis": "the gate test passed on the supplied evidence",
        "created_at": "2026-11-24T00:00:00Z",
        "extensions": {}
    }))
    .expect("judgment JSON matches the schema")
}

fn recall_arguments() -> Value {
    json!({
        "request": {
            "space_id": "spc_1",
            "subject_id": "subj_1",
            "selection": { "mode": "shared_only" },
            "budget": { "max_items": 10 }
        },
        "max_tokens": 64
    })
}

fn absorb_arguments() -> Value {
    json!({
        "request": {
            "space_id": "spc_1",
            "subject_id": "subj_1",
            "capture_scope": { "visibility": "shared" },
            "content": { "text": "the north gate is closed at dusk" },
            "idempotency_key": "cap_1",
            "extensions": {
                "mindcore": {
                    "source_id": "docs/north-gate",
                    "quote_span": { "start": 0, "end": 31 }
                }
            }
        }
    })
}

fn deliberate_arguments() -> Value {
    json!({
        "space_id": "spc_1",
        "subject_id": "subj_1",
        "target": {
            "carrier": { "kind": "knowledge_entry", "namespace": "mindcore", "id": "ke_gate" },
            "target_id": "prop_gate_closed",
            "kind": "proposition"
        },
        "evidence": [{ "id": "ev_1", "text": "the north gate closed at dusk" }],
        "timeout_ms": 5000
    })
}

/// The cognition read names one Mind and nothing else.
fn cognition_read_arguments(space: &str) -> Value {
    json!({ "space_id": space })
}

#[tokio::test]
async fn recall_context_round_trips_the_pack() {
    let fake = Arc::new(Fake::default());
    fake.reply_recall(Ok(ContextPack {
        records: vec![record()],
        knowledge: vec![entry()],
        tokens_used: 7,
    }));

    let value = expect_ok(
        tools(Arc::clone(&fake))
            .await
            .call(RECALL_CONTEXT, "peer-driver", recall_arguments())
            .await,
        "recall context",
    );

    assert_eq!(value["tokens_used"], 7);
    assert_eq!(value["records"][0]["record_id"], "rec_1");
    assert_eq!(value["knowledge"][0]["entry_id"], "ke_1");
    assert_eq!(
        fake.seen(),
        ["recall:prn_driver:spc_1:64"],
        "the admitted principal and decoded budget reach the workflow"
    );
}

#[tokio::test]
async fn absorb_round_trips_every_candidate_status() {
    let fake = Arc::new(Fake::default());
    fake.reply_absorb(Ok(vec![
        AbsorbCandidateOutcome::Pending {
            candidate_id: "cand_pending".into(),
        },
        AbsorbCandidateOutcome::Dropped {
            candidate_id: "cand_dropped".into(),
        },
        AbsorbCandidateOutcome::Settled {
            candidate_id: "cand_settled".into(),
            record_ids: vec!["rec_1".into()],
        },
    ]));

    let tool = tools(Arc::clone(&fake)).await;
    let value = expect_ok(
        tool.call(ABSORB, "peer-driver", absorb_arguments()).await,
        "absorb",
    );

    assert_eq!(
        value,
        json!([
            { "status": "pending", "candidate_id": "cand_pending" },
            { "status": "dropped", "candidate_id": "cand_dropped" },
            {
                "status": "settled",
                "candidate_id": "cand_settled",
                "record_ids": ["rec_1"]
            }
        ])
    );
    assert_eq!(fake.seen(), ["absorb:prn_driver:cap_1"]);

    let output = output_of(&tool, ABSORB);
    assert_closed(&output, &output, &mut Vec::new());
    assert!(
        accepts(&output, &output, &value),
        "every emitted outcome matches an advertised branch: {value}"
    );
    assert!(
        !accepts(
            &output,
            &output,
            &json!([{ "status": "settled", "candidate_id": "cand_settled" }])
        ),
        "a settled outcome carries record_ids; the advertised branch without it is not settled"
    );
    assert!(
        !accepts(
            &output,
            &output,
            &json!([{ "status": "pending", "candidate_id": "cand_pending", "record_ids": [] }])
        ),
        "record_ids belong to the settled branch, never to pending"
    );
}

#[tokio::test]
async fn deliberate_round_trips_every_outcome_branch() {
    let fake = Arc::new(Fake::default());
    let tool = tools(Arc::clone(&fake)).await;

    fake.reply_deliberate(Ok(DeliberateOutcome::NoChange {
        verdict: json!({ "recommendation": { "kind": "none" } }),
        judgment: judgment(),
    }));
    let value = expect_ok(
        tool.call(DELIBERATE, "peer-driver", deliberate_arguments())
            .await,
        "deliberate no change",
    );
    assert_eq!(value["status"], "no_change");
    assert_eq!(value["verdict"]["recommendation"]["kind"], "none");
    assert_eq!(value["judgment"]["judgment_id"], "jd_test");
    assert!(value.get("draft").is_none(), "no draft is written");
    let output = output_of(&tool, DELIBERATE);
    assert!(
        accepts(&output, &output, &value),
        "a no_change outcome matches its advertised branch: {value}"
    );
    assert!(
        !accepts(&output, &output, &without_judgment(&value)),
        "a no_change outcome carries its judgment"
    );

    fake.reply_deliberate(Ok(DeliberateOutcome::NeedsReview {
        verdict: json!({ "recommendation": { "kind": "promote" } }),
        draft: cognition(),
        judgment: judgment(),
    }));
    let value = expect_ok(
        tool.call(DELIBERATE, "peer-driver", deliberate_arguments())
            .await,
        "deliberate needs review",
    );
    assert_eq!(value["status"], "needs_review");
    assert_eq!(value["draft"]["record_id"], "cog_1");
    assert!(value.get("record").is_none(), "nothing settled");
    assert!(
        accepts(&output, &output, &value),
        "a needs_review outcome matches its advertised branch: {value}"
    );
    assert!(
        !accepts(&output, &output, &without_judgment(&value)),
        "a needs_review outcome carries its judgment"
    );

    fake.reply_deliberate(Ok(DeliberateOutcome::Settled {
        verdict: json!({ "recommendation": { "kind": "promote" } }),
        record: cognition(),
        mind_state_version: 3,
        judgment: judgment(),
    }));
    let value = expect_ok(
        tool.call(DELIBERATE, "peer-driver", deliberate_arguments())
            .await,
        "deliberate settled",
    );
    assert_eq!(value["status"], "settled");
    assert_eq!(value["record"]["record_id"], "cog_1");
    assert_eq!(value["mind_state_version"], 3);
    assert_closed(&output, &output, &mut Vec::new());
    assert!(
        accepts(&output, &output, &value),
        "a settled outcome matches its advertised branch: {value}"
    );
    assert!(
        !accepts(&output, &output, &without_judgment(&value)),
        "a settled outcome carries its judgment"
    );
    let judgment_value = serde_json::to_value(judgment()).expect("judgment serializes");
    assert!(
        !accepts(
            &output,
            &output,
            &json!({ "status": "needs_review", "verdict": {}, "judgment": &judgment_value })
        ),
        "a review outcome carries its draft"
    );
    assert!(
        !accepts(
            &output,
            &output,
            &json!({
                "status": "no_change",
                "verdict": {},
                "draft": {},
                "judgment": &judgment_value
            })
        ),
        "a no_change outcome carries no draft"
    );

    let seen = fake.seen();
    assert_eq!(
        seen.len(),
        3,
        "each branch runs the workflow once: {seen:?}"
    );
    for entry in &seen {
        let fields: Vec<&str> = entry.split(':').collect();
        assert_eq!(
            &fields[..4],
            ["deliberate", "prn_driver", "spc_1", "subj_1"],
            "{entry}"
        );
        assert_eq!(fields[5], "ev_1", "{entry}");
        let timeout: u64 = fields[4]
            .parse()
            .expect("the recorded call ends with its remaining budget in milliseconds");
        assert!(
            (1..=5_000).contains(&timeout),
            "the pre-check is charged against the request's budget: {entry}"
        );
    }
}

#[tokio::test]
async fn malformed_arguments_are_invalid_input() {
    let cases = [
        (
            "recall without a budget",
            RECALL_CONTEXT,
            json!({ "request": recall_arguments()["request"].clone() }),
        ),
        (
            "recall with a zero budget",
            RECALL_CONTEXT,
            json!({ "request": recall_arguments()["request"].clone(), "max_tokens": 0 }),
        ),
        (
            "recall carrying a caller principal",
            RECALL_CONTEXT,
            json!({
                "request": recall_arguments()["request"].clone(),
                "max_tokens": 64,
                "principal_id": "prn_forged"
            }),
        ),
        ("absorb without a request", ABSORB, json!({})),
        (
            "deliberate without evidence ids",
            DELIBERATE,
            json!({
                "space_id": "spc_1",
                "subject_id": "subj_1",
                "target": {
                    "carrier": { "kind": "knowledge_entry", "namespace": "mindcore", "id": "ke_gate" },
                    "target_id": "prop_gate_closed",
                    "kind": "proposition"
                },
                "evidence": [{ "text": "the north gate closed at dusk" }],
                "timeout_ms": 5000
            }),
        ),
        (
            "deliberate with a zero timeout",
            DELIBERATE,
            json!({
                "space_id": "spc_1",
                "subject_id": "subj_1",
                "target": {
                    "carrier": { "kind": "knowledge_entry", "namespace": "mindcore", "id": "ke_gate" },
                    "target_id": "prop_gate_closed",
                    "kind": "proposition"
                },
                "evidence": [{ "id": "ev_1", "text": "the north gate closed at dusk" }],
                "timeout_ms": 0
            }),
        ),
    ];

    for (case, capability_id, arguments) in cases {
        let fake = Arc::new(Fake::default());
        let reject = expect_reject(
            tools(fake)
                .await
                .call(capability_id, "peer-driver", arguments)
                .await,
            case,
        );
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{case}");
    }
}

#[tokio::test]
async fn unadmitted_peers_are_not_authorized() {
    let fake = Arc::new(Fake::default());
    let reject = expect_reject(
        tools(Arc::clone(&fake))
            .await
            .call(RECALL_CONTEXT, "peer-stranger", recall_arguments())
            .await,
        "stranger",
    );

    assert_eq!(reject.code, SpokeRejectCode::NotAuthorized);
    assert!(
        fake.seen().is_empty(),
        "no workflow runs for a peer the host does not admit"
    );
}

/// The cognition read over one store: a Mind holding a committed judgment answers its records and
/// the derived `MindState`; a Mind that has judged nothing answers `records: []` and a null
/// `mind_state`; and a Mind the caller holds no grant in answers the same target-free refusal as
/// a space that does not exist.
#[tokio::test]
async fn read_cognition_serves_a_judgment_or_a_null_state() {
    let tool = tools(Arc::new(Fake::default())).await;

    let committed = expect_ok(
        tool.call(
            READ_COGNITION,
            "peer-driver",
            cognition_read_arguments("spc_1"),
        )
        .await,
        "a Mind with a committed judgment",
    );
    assert_eq!(committed["carrier_revision"], 1);
    assert_eq!(
        committed["records"],
        json!([serde_json::to_value(cognition()).expect("the fixture serializes")]),
        "the committed record is served in carrier order"
    );
    assert!(
        committed["mind_state"].is_object(),
        "the derived MindState is served beside the judgment: {committed}"
    );

    let fresh = expect_ok(
        tool.call(
            READ_COGNITION,
            "peer-driver",
            cognition_read_arguments("spc_2"),
        )
        .await,
        "a Mind with no judgment yet",
    );
    assert_eq!(fresh["records"], json!([]));
    assert_eq!(
        fresh["mind_state"],
        Value::Null,
        "a Mind with no judgment answers a null state"
    );

    let unadmitted = expect_reject(
        tool.call(
            READ_COGNITION,
            "peer-driver",
            cognition_read_arguments("spc_3"),
        )
        .await,
        "a Mind the caller is not admitted to",
    );
    let absent = expect_reject(
        tool.call(
            READ_COGNITION,
            "peer-driver",
            cognition_read_arguments("spc_absent"),
        )
        .await,
        "a space that does not exist",
    );
    assert_eq!(unadmitted.code, SpokeRejectCode::NotAuthorized);
    assert_eq!(
        unadmitted.details, None,
        "an admission refusal discloses no details"
    );
    assert_eq!(
        unadmitted, absent,
        "an unadmitted Mind and an absent one are one answer"
    );
    assert_eq!(
        wire_refusal(&unadmitted),
        wire_refusal(&absent),
        "the refusal is byte-equal across an unadmitted and an absent Mind"
    );

    let uncovered = expect_reject(
        tool.call(
            READ_COGNITION,
            "peer-driver",
            cognition_read_arguments("spc_4"),
        )
        .await,
        "an admitted caller without knowledge_read",
    );
    assert_eq!(uncovered.code, SpokeRejectCode::NotAuthorized);
    assert!(
        uncovered.message.contains("knowledge_read"),
        "the coverage refusal names the capability the caller lacks: {uncovered:?}"
    );
    assert!(
        uncovered.message.contains("spc_4"),
        "the caller is admitted, so the refusal may name the Mind: {uncovered:?}"
    );
    assert_eq!(
        uncovered
            .details
            .as_ref()
            .and_then(|details| details.get("retry_class"))
            .and_then(Value::as_str),
        Some("terminal"),
        "a coverage gap cannot be retried away: {uncovered:?}"
    );
    assert_ne!(
        uncovered, unadmitted,
        "an admitted caller short of one capability is not an unadmitted caller"
    );
}

/// The served `deliberate` admits before the workflow and leaves the operation's own coverage to
/// it: a caller the Mind admits reaches the workflow even without `knowledge_read` (the subject
/// page and its revalidation answer first there), while an unadmitted Mind and an absent one
/// answer one byte-equal, detail-free admission refusal before any workflow runs.
#[tokio::test]
async fn deliberate_admits_before_the_workflow_and_its_coverage() {
    let fake = Arc::new(Fake::default());
    fake.reply_deliberate(Ok(DeliberateOutcome::NoChange {
        verdict: json!({}),
        judgment: judgment(),
    }));
    let tool = tools(Arc::clone(&fake)).await;

    let mut admitted_arguments = deliberate_arguments();
    admitted_arguments["space_id"] = json!("spc_4");
    let served = expect_ok(
        tool.call(DELIBERATE, "peer-driver", admitted_arguments)
            .await,
        "an admitted caller without knowledge_read reaches the workflow",
    );
    assert_eq!(served["status"], "no_change");
    assert_eq!(
        fake.seen().len(),
        1,
        "the workflow's own coverage is what answers a capability gap: {:?}",
        fake.seen()
    );

    let mut unadmitted_arguments = deliberate_arguments();
    unadmitted_arguments["space_id"] = json!("spc_3");
    let unadmitted = expect_reject(
        tool.call(DELIBERATE, "peer-driver", unadmitted_arguments)
            .await,
        "a Mind the caller is not admitted to",
    );
    let mut absent_arguments = deliberate_arguments();
    absent_arguments["space_id"] = json!("spc_absent");
    let absent = expect_reject(
        tool.call(DELIBERATE, "peer-driver", absent_arguments).await,
        "a space that does not exist",
    );
    assert_eq!(unadmitted.code, SpokeRejectCode::NotAuthorized);
    assert_eq!(
        unadmitted.details, None,
        "an admission refusal discloses no details"
    );
    assert_eq!(
        unadmitted, absent,
        "an unadmitted Mind and an absent one are one answer"
    );
    assert_eq!(
        fake.seen().len(),
        1,
        "neither refusal above reaches the workflow"
    );
}

/// The inline host runs the admission on its own thread, so a held store cannot hold the caller
/// past its deadline: the first call answers `deadline_exceeded` in time and the same route serves
/// once the lease is released.
#[tokio::test]
async fn an_inline_host_answers_a_held_admission_with_its_deadline() {
    let fake = Arc::new(Fake::default());
    fake.reply_deliberate(Ok(DeliberateOutcome::NoChange {
        verdict: json!({}),
        judgment: judgment(),
    }));
    let connection = registry_connection().await;
    let held = connection.acquire().await.expect("the held lease");
    let tool = tools_over(Arc::clone(&fake), connection.clone()).await;

    let mut arguments = deliberate_arguments();
    arguments["timeout_ms"] = json!(50);
    let began = std::time::Instant::now();
    let refused = expect_reject(
        tool.call(DELIBERATE, "peer-driver", arguments).await,
        "a held admission ends at the request deadline",
    );
    assert!(
        began.elapsed() < Duration::from_secs(2),
        "the deadline ended the wait: {:?}",
        began.elapsed()
    );
    assert_eq!(
        refused
            .details
            .as_ref()
            .and_then(|details| details.get("kind"))
            .and_then(Value::as_str),
        Some("deadline_exceeded"),
    );
    assert!(
        fake.seen().is_empty(),
        "a timed-out admission never reaches the workflow"
    );

    drop(held);
    let served = expect_ok(
        tool.call(DELIBERATE, "peer-driver", deliberate_arguments())
            .await,
        "the same route serves once the lease is free",
    );
    assert_eq!(served["status"], "no_change");
    assert_eq!(fake.seen().len(), 1, "the second call reached the workflow");
}

/// A mixed host — inline worker with an installed executor — still runs the admission off the
/// caller's thread: a held store cannot hold the deadline, and the route serves once it is free.
#[tokio::test]
async fn a_mixed_host_answers_a_held_admission_with_its_deadline() {
    use std::any::Any;
    use std::pin::Pin;

    use mindcore_spi::{BlockingJoin, Completion};

    struct ImmediateCompletion;

    impl Completion for ImmediateCompletion {
        fn complete(
            &self,
            task: Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>>,
        ) -> Result<(), BlockingJoin> {
            futures_executor::block_on(task);
            Ok(())
        }

        fn complete_erased(
            &self,
            task: Pin<Box<dyn std::future::Future<Output = Box<dyn Any + Send>> + Send + 'static>>,
        ) -> Result<Box<dyn Any + Send>, BlockingJoin> {
            Ok(futures_executor::block_on(task))
        }

        fn abandon(&self, cleanup: Box<dyn FnOnce() + Send + 'static>) {
            cleanup();
        }
    }

    let fake = Arc::new(Fake::default());
    fake.reply_deliberate(Ok(DeliberateOutcome::NoChange {
        verdict: json!({}),
        judgment: judgment(),
    }));
    let services = HostServices::single_threaded().with_completion(Arc::new(ImmediateCompletion));
    assert!(
        !services.completion_is_inline(),
        "the mixed host installed its own executor"
    );
    let connection = registry_connection().await;
    let held = connection.acquire().await.expect("the held lease");
    let tool = tools_over_services(Arc::clone(&fake), connection, services).await;

    let mut arguments = deliberate_arguments();
    arguments["timeout_ms"] = json!(50);
    let began = std::time::Instant::now();
    let refused = expect_reject(
        tool.call(DELIBERATE, "peer-driver", arguments).await,
        "a held admission ends at the request deadline",
    );
    assert!(
        began.elapsed() < Duration::from_secs(2),
        "the deadline ended the wait: {:?}",
        began.elapsed()
    );
    assert_eq!(
        refused
            .details
            .as_ref()
            .and_then(|details| details.get("kind"))
            .and_then(Value::as_str),
        Some("deadline_exceeded"),
    );
    assert!(
        fake.seen().is_empty(),
        "a timed-out admission never reaches the workflow"
    );

    drop(held);
    let served = expect_ok(
        tool.call(DELIBERATE, "peer-driver", deliberate_arguments())
            .await,
        "the same route serves once the lease is free",
    );
    assert_eq!(served["status"], "no_change");
    assert_eq!(fake.seen().len(), 1, "the second call reached the workflow");
}

/// A caller timeout on the admission stops only the wait: the admission's transaction finishes on
/// the host worker, so the same route still serves the next deliberate instead of refusing it with
/// the quarantined connection.
#[tokio::test]
async fn an_admission_timeout_leaves_the_route_serving() {
    use std::any::Any;
    use std::sync::atomic::{AtomicBool, Ordering};

    use mindcore_spi::{Blocking, BlockingJoin, BlockingOutcome, DeadlineTimer, Timer};

    /// The timer whose first deadline is already spent, so the first admission wait ends at once.
    #[derive(Default)]
    struct FirstDeadlineExpired {
        slept: AtomicBool,
    }

    impl Timer for FirstDeadlineExpired {
        fn sleep(&self, _duration: Duration) -> DeadlineTimer {
            if self.slept.swap(true, Ordering::SeqCst) {
                DeadlineTimer::new(Box::pin(std::future::pending()))
            } else {
                DeadlineTimer::new(Box::pin(std::future::ready(())))
            }
        }
    }

    /// One plain thread per job: the admission really is in flight when the caller times out.
    struct ThreadWorker;

    impl Blocking for ThreadWorker {
        fn call(
            &self,
            job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
        ) -> BlockingOutcome<Box<dyn Any + Send>> {
            let (send, recv) = tokio::sync::oneshot::channel();
            std::thread::spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                    .map_err(BlockingJoin::new);
                let _ = send.send(outcome);
            });
            BlockingOutcome::new(Box::pin(async move {
                match recv.await {
                    Ok(outcome) => outcome,
                    Err(_) => Err(BlockingJoin::new(Box::new(()))),
                }
            }))
        }
    }

    let fake = Arc::new(Fake::default());
    fake.reply_deliberate(Ok(DeliberateOutcome::NoChange {
        verdict: json!({}),
        judgment: judgment(),
    }));
    let services = HostServices::new(
        Arc::new(FirstDeadlineExpired::default()),
        Arc::new(ThreadWorker),
    );
    let tool = tools_over_services(Arc::clone(&fake), registry_connection().await, services).await;

    let refused = expect_reject(
        tool.call(DELIBERATE, "peer-driver", deliberate_arguments())
            .await,
        "the admission times out",
    );
    assert_eq!(
        refused
            .details
            .as_ref()
            .and_then(|details| details.get("kind"))
            .and_then(Value::as_str),
        Some("deadline_exceeded"),
    );
    assert!(
        fake.seen().is_empty(),
        "a timed-out admission never reaches the workflow"
    );

    let served = expect_ok(
        tool.call(DELIBERATE, "peer-driver", deliberate_arguments())
            .await,
        "the same route still serves after the admission timeout",
    );
    assert_eq!(served["status"], "no_change");
    assert_eq!(fake.seen().len(), 1, "the second call reached the workflow");
}

/// A worker that unwinds answers its own invocation: without the failure channel the wait stays
/// pending for the whole budget and the caller reads the retryable deadline while the store's
/// connection is in fact quarantined.
#[tokio::test]
async fn a_panicked_admission_worker_answers_uncertain_instead_of_the_deadline() {
    let fake = Arc::new(Fake::default());
    let tool = tools(Arc::clone(&fake)).await;

    let mut arguments = deliberate_arguments();
    arguments["space_id"] = json!(PANICKING_SPACE);
    arguments["timeout_ms"] = json!(MAX_DELIBERATE_BUDGET_MS);
    let began = Instant::now();
    let refused = expect_reject(
        tool.call(DELIBERATE, "peer-driver", arguments).await,
        "a panicked admission answers its own failure",
    );
    assert!(
        began.elapsed() < Duration::from_secs(2),
        "the failure answers at once, never at the budget's end: {:?}",
        began.elapsed()
    );
    assert_eq!(refused.code, SpokeRejectCode::OutcomeUncertain);
    let details = refused.details.expect("the refusal carries typed details");
    assert_eq!(
        details.get("kind"),
        Some(&json!("admission_worker_panicked"))
    );
    assert_eq!(details.get("retry_class"), Some(&json!("uncertain")));
    assert!(
        fake.seen().is_empty(),
        "a panicked admission never reaches the workflow"
    );
}

/// A worker the host refused a thread for is the terminal internal refusal, mapped through the
/// branch itself: simulating an OS thread refusal would be flaky, so the mapping is asserted here.
#[test]
fn a_worker_the_host_cannot_start_answers_the_internal_refusal() {
    let reject = admission_worker_refused(&std::io::Error::from(std::io::ErrorKind::WouldBlock));
    assert_eq!(reject.code, SpokeRejectCode::InternalError);
    let details = reject.details.expect("the refusal carries typed details");
    assert_eq!(
        details.get("kind"),
        Some(&json!("admission_worker_unavailable"))
    );
    assert_eq!(
        details.get("retry_class"),
        None,
        "a worker the host could not start is not handed back as retryable"
    );
}

/// The handler waits one declared ceiling, not the caller's budget: the deadline it arms is
/// [`MAX_DELIBERATE_BUDGET_MS`] for a value far above it, and that same number is the advertised
/// `timeout_ms` maximum, so the wire contract and the handler agree.
#[tokio::test]
async fn the_deliberation_budget_is_clamped_at_the_advertised_ceiling() {
    use std::any::Any;

    use mindcore_spi::{Blocking, BlockingOutcome, DeadlineTimer, Timer};

    /// Records the deadline the handler arms; it never fires, so the successful admission alone
    /// ends the wait and the recording is the whole budget the handler asked for.
    #[derive(Default)]
    struct RecordingTimer {
        asked: Mutex<Vec<Duration>>,
    }

    impl Timer for RecordingTimer {
        fn sleep(&self, duration: Duration) -> DeadlineTimer {
            self.asked.lock().expect("the recorded asks").push(duration);
            DeadlineTimer::new(Box::pin(std::future::pending()))
        }
    }

    /// The deliberate path submits nothing to the host's worker, so reaching it is a composition
    /// this test does not mean to exercise.
    struct UnusedWorker;

    impl Blocking for UnusedWorker {
        fn call(
            &self,
            _job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
        ) -> BlockingOutcome<Box<dyn Any + Send>> {
            panic!("the deliberate path submits no host job");
        }
    }

    let fake = Arc::new(Fake::default());
    fake.reply_deliberate(Ok(DeliberateOutcome::NoChange {
        verdict: json!({}),
        judgment: judgment(),
    }));
    let timer = Arc::new(RecordingTimer::default());
    let host_timer: Arc<dyn Timer> = timer.clone();
    let services = HostServices::new(host_timer, Arc::new(UnusedWorker));
    let tool = tools_over_services(Arc::clone(&fake), registry_connection().await, services).await;

    let mut arguments = deliberate_arguments();
    arguments["timeout_ms"] = json!(MAX_DELIBERATE_BUDGET_MS * 60);
    expect_ok(
        tool.call(DELIBERATE, "peer-driver", arguments).await,
        "the clamped budget still serves the call",
    );
    assert_eq!(
        timer.asked.lock().expect("the recorded asks").as_slice(),
        [Duration::from_millis(MAX_DELIBERATE_BUDGET_MS)],
        "the handler waits one declared ceiling"
    );

    let advertised = tool
        .descriptors()
        .into_iter()
        .find(|descriptor| descriptor.capability_id.as_str() == DELIBERATE)
        .expect("deliberate is advertised");
    let schema = Value::Object(advertised.input);
    assert_eq!(
        schema["properties"]["timeout_ms"]["maximum"],
        json!(MAX_DELIBERATE_BUDGET_MS),
        "the advertised maximum is the handler's ceiling"
    );
}

/// The pre-check is charged against the request's budget: the workflow gets the remainder, and a
/// budget the pre-check already spent starts nothing.
#[test]
fn the_deliberation_budget_covers_its_pre_check() {
    let budget = Duration::from_millis(5_000);
    assert_eq!(
        remaining_budget(budget, Duration::from_millis(1_500)),
        Some(Duration::from_millis(3_500))
    );
    assert_eq!(
        remaining_budget(budget, budget),
        None,
        "a spent budget has no remainder"
    );
    assert_eq!(
        remaining_budget(budget, Duration::from_millis(6_000)),
        None,
        "an overrun leaves nothing to start"
    );
}

#[tokio::test]
async fn settlement_refusals_keep_their_code_and_details() {
    let refusal = SpokeReject {
        code: SpokeRejectCode::RevisionConflict,
        message: "the record moved during provider work".into(),
        details: Some(Map::from_iter([("retry_after_ms".to_string(), json!(25))])),
    };
    let fake = Arc::new(Fake::default());
    fake.reply_absorb(Err(SpiError::Settlement(refusal.clone())));

    let reject = expect_reject(
        tools(fake)
            .await
            .call(ABSORB, "peer-driver", absorb_arguments())
            .await,
        "settlement refusal",
    );

    assert_eq!(reject, refusal);
}

#[tokio::test]
async fn workflow_failures_map_to_stable_reject_kinds() {
    let fake = Arc::new(Fake::default());
    fake.reply_recall(Err(SpiError::DeadlineExceeded));
    let reject = expect_reject(
        tools(fake)
            .await
            .call(RECALL_CONTEXT, "peer-driver", recall_arguments())
            .await,
        "deadline",
    );
    assert_eq!(reject.code, SpokeRejectCode::InternalError);
    assert_eq!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("kind"))
            .and_then(Value::as_str),
        Some("deadline_exceeded")
    );
    assert_eq!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("retry_class"))
            .and_then(Value::as_str),
        Some("retryable"),
        "a bounded timeout committed nothing, so the caller may repeat the call"
    );

    let internal_cases = [
        (SpiError::EmbeddingsUnavailable, "embeddings_unavailable"),
        (
            SpiError::EmbeddingFailed("provider 500".into()),
            "embedding_failed",
        ),
        (SpiError::ReasonerUnavailable, "reasoner_unavailable"),
        (SpiError::RouterUnavailable, "router_unavailable"),
        (
            SpiError::ReasonerFailed("socket closed".into()),
            "reasoner_failed",
        ),
        (
            SpiError::InvalidReasonerOutput("not json".into()),
            "invalid_reasoner_output",
        ),
    ];

    for (error, kind) in internal_cases {
        let fake = Arc::new(Fake::default());
        fake.reply_recall(Err(error));
        let reject = expect_reject(
            tools(fake)
                .await
                .call(RECALL_CONTEXT, "peer-driver", recall_arguments())
                .await,
            kind,
        );
        assert_eq!(reject.code, SpokeRejectCode::InternalError, "{kind}");
        assert_eq!(
            reject
                .details
                .as_ref()
                .and_then(|details| details.get("kind"))
                .and_then(Value::as_str),
            Some(kind)
        );
        assert!(
            !reject.message.contains("provider 500") && !reject.message.contains("socket closed"),
            "{kind}: provider internals stay off the wire"
        );
    }

    let fake = Arc::new(Fake::default());
    fake.reply_recall(Err(SpiError::PolicyRejected(
        "domain redline on the north gate".into(),
    )));
    let reject = expect_reject(
        tools(fake)
            .await
            .call(RECALL_CONTEXT, "peer-driver", recall_arguments())
            .await,
        "policy",
    );
    assert_eq!(
        reject.code,
        SpokeRejectCode::InvalidInput,
        "a policy veto is the proposal's refusal, not a lost admission"
    );
    assert_eq!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("kind"))
            .and_then(Value::as_str),
        Some("policy_rejected")
    );
    assert_eq!(
        reject.message, "domain redline on the north gate",
        "the host's reason reaches the caller"
    );

    let fake = Arc::new(Fake::default());
    fake.reply_recall(Err(SpiError::InvalidInput(
        "max_tokens is unsupported".into(),
    )));
    let reject = expect_reject(
        tools(fake)
            .await
            .call(RECALL_CONTEXT, "peer-driver", recall_arguments())
            .await,
        "invalid input",
    );
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(reject.message, "max_tokens is unsupported");
}

/// A blocking job the host worker could not finish answers the fixed retryable internal refusal:
/// the panic payload stays host-side and the projection the wire reads is unchanged.
#[tokio::test]
async fn a_blocking_join_failure_maps_to_the_retryable_internal_refusal() {
    let services = mindcore_spi::HostServices::single_threaded();
    let error = mindcore_spi::off_caller::<()>(&services, || panic!("the job panicked"))
        .await
        .expect_err("a panicking job answers a join failure");
    let reject = workflow_reject(error);
    assert_eq!(reject.code, SpokeRejectCode::InternalError);
    assert_eq!(
        reject.message, "the host blocking service failed to finish a job",
        "the refusal is the seam's fixed message, never the payload"
    );
    let details = reject.details.expect("the refusal carries typed details");
    assert_eq!(details.get("kind"), Some(&json!("blocking_join_failed")));
    assert_eq!(details.get("retry_class"), Some(&json!("retryable")));
}

/// The receipt output admits both the omitted-digest and supplied-digest answers: an omitted digest
/// is absent, never a null, and both shapes pass the advertised schema a peer validates against.
#[test]
fn the_receipt_output_admits_omitted_and_supplied_digests() {
    let schema = knowledge_write_receipt_output();
    for value in [
        json!({ "request_id": "req", "state": "unknown", "outcomes": [] }),
        json!({ "request_id": "req", "digest": "d", "state": "committed", "outcomes": [] }),
        json!({ "request_id": "req", "digest": "d", "state": "in_flight", "outcomes": [] }),
    ] {
        assert!(
            accepts(&schema, &schema, &value),
            "the advertised output admits {value}"
        );
    }
    assert!(
        !accepts(
            &schema,
            &schema,
            &json!({ "request_id": "req", "digest": null, "state": "unknown", "outcomes": [] })
        ),
        "a null digest is not a string and is never an answer"
    );

    let batch = knowledge_publish_batch_output();
    assert!(
        accepts(
            &batch,
            &batch,
            &json!({
                "batch_id": "b", "family": "documents", "mode": "gate", "n": 1,
                "item_list_digest": "d", "correction_round": 0,
                "committed": [], "incomplete": [], "skipped": [], "state": "committed",
            })
        ),
        "the advertised batch receipt output admits a committed receipt"
    );
}

/// The advertised ABI is the served ABI: an argument built only from the manifest decodes, and every
/// member the manifest requires is a member the handler requires.
#[tokio::test]
async fn advertised_input_schemas_match_the_decoded_arguments() {
    let fake = Arc::new(Fake::default());
    let tool = tools(Arc::clone(&fake)).await;

    for descriptor in tool.descriptors() {
        let capability_id = descriptor.capability_id.as_str();
        let input = Value::Object(descriptor.input.clone());
        assert_closed(&input, &input, &mut Vec::new());

        match capability_id {
            RECALL_CONTEXT => fake.reply_recall(Ok(ContextPack {
                records: Vec::new(),
                knowledge: Vec::new(),
                tokens_used: 0,
            })),
            ABSORB => fake.reply_absorb(Ok(Vec::new())),
            ABSORB_PENDING | CONSOLIDATE => {}
            DELIBERATE => fake.reply_deliberate(Ok(DeliberateOutcome::NoChange {
                verdict: json!({}),
                judgment: judgment(),
            })),
            READ_COGNITION => {}
            other => panic!("unadvertised tool {other}"),
        }

        let mut arguments = minimal(&input, &input);
        if matches!(capability_id, DELIBERATE | READ_COGNITION) {
            arguments["space_id"] = json!("spc_1");
        }
        if capability_id == DELIBERATE {
            arguments["timeout_ms"] = json!(30_000);
        }
        if matches!(capability_id, ABSORB_PENDING | CONSOLIDATE) {
            // The manifest's minimal argument decodes, then the absent served Mind refuses it:
            // an InvalidInput here would mean the advertised schema and the decoder disagree.
            let reject = expect_reject(
                tool.call(capability_id, "peer-driver", arguments.clone())
                    .await,
                &format!("{capability_id}: the manifest's own minimal argument"),
            );
            assert_eq!(
                reject.code,
                SpokeRejectCode::InternalError,
                "{capability_id}: {reject:?}"
            );
        } else {
            expect_ok(
                tool.call(capability_id, "peer-driver", arguments.clone())
                    .await,
                &format!("{capability_id}: the manifest's own minimal argument"),
            );
        }

        let required: Vec<String> = input["required"]
            .as_array()
            .expect("an advertised input lists its required members")
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        for member in required {
            let mut missing = arguments.clone();
            missing
                .as_object_mut()
                .expect("the advertised argument is an object")
                .remove(&member);

            match validate_tool_arguments(&descriptor, &missing) {
                SpokeResult::Reject(reject) => {
                    assert_eq!(
                        reject.code,
                        SpokeRejectCode::InvalidInput,
                        "{capability_id}: dropping {member}"
                    );
                    let named: Vec<&str> = reject
                        .details
                        .as_ref()
                        .and_then(|details| details.get("missing"))
                        .and_then(Value::as_array)
                        .expect("the structural gate names the missing members")
                        .iter()
                        .filter_map(Value::as_str)
                        .collect();
                    assert!(
                        named.contains(&member.as_str()),
                        "{capability_id}: dropping {member} names {named:?}"
                    );
                }
                SpokeResult::Ok(()) => panic!(
                    "{capability_id}: the advertised schema admits an argument without {member}"
                ),
            }

            let reject = expect_reject(
                tool.call(capability_id, "peer-driver", missing).await,
                &format!("{capability_id}: argument without {member}"),
            );
            assert_eq!(
                reject.code,
                SpokeRejectCode::InvalidInput,
                "{capability_id}: dropping {member}"
            );
        }
    }

    let recall = tool
        .descriptors()
        .into_iter()
        .find(|descriptor| descriptor.capability_id.as_str() == RECALL_CONTEXT)
        .expect("recall context is advertised");
    assert!(
        recall.input["properties"]["request"]["properties"]
            .get("cognition_filter")
            .is_none(),
        "a refused member is never advertised"
    );
}

/// The self-loop tools need a served Mind: a workflow-only assembly refuses them rather than
/// inventing one.
#[tokio::test]
async fn self_loop_tools_refuse_without_a_served_mind() {
    let tool = tools(Arc::new(Fake::default())).await;
    for capability_id in [ABSORB_PENDING, CONSOLIDATE] {
        let reject = expect_reject(
            tool.call(
                capability_id,
                "peer-driver",
                json!({
                    "space_id": "spc_1",
                    "subject_id": "subj_1",
                    "idempotency_key": "k",
                }),
            )
            .await,
            "a self-loop tool without a served Mind",
        );
        assert_eq!(reject.code, SpokeRejectCode::InternalError);
    }
}

/// The same response with the required `judgment` member removed: the schema must not accept it.
fn without_judgment(value: &Value) -> Value {
    let mut object = value.as_object().expect("a result is an object").clone();
    object.remove("judgment");
    Value::Object(object)
}

/// One advertised output, resolved against itself: the result ABI a manifest-only consumer reads.
fn output_of(tool: &WorkflowTools, capability_id: &str) -> Value {
    tool.descriptors()
        .into_iter()
        .find(|descriptor| descriptor.capability_id.as_str() == capability_id)
        .map(|descriptor| Value::Object(descriptor.output))
        .unwrap_or_else(|| panic!("{capability_id} is advertised"))
}

/// Whether `value` is admitted by the advertised `schema`, over the constructs these descriptors
/// use: branches, `const`/`enum`, the primitive types, closed objects and typed members.
fn accepts(schema: &Value, root: &Value, value: &Value) -> bool {
    let schema = resolve(schema, root);
    if let Some(branches) = schema.get("oneOf").and_then(Value::as_array) {
        return branches
            .iter()
            .filter(|branch| accepts(branch, root, value))
            .count()
            == 1;
    }
    if let Some(expected) = schema.get("const") {
        return value == expected;
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        return values.contains(value);
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("object") => {
            let Some(object) = value.as_object() else {
                return false;
            };
            let properties = schema.get("properties").and_then(Value::as_object);
            for name in schema
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if !object.contains_key(name) {
                    return false;
                }
            }
            object.iter().all(|(name, member)| {
                match properties.and_then(|properties| properties.get(name)) {
                    Some(property) => accepts(property, root, member),
                    None => schema.get("additionalProperties") != Some(&Value::Bool(false)),
                }
            })
        }
        Some("array") => value.as_array().is_some_and(|items| {
            items
                .iter()
                .all(|item| accepts(&schema["items"], root, item))
        }),
        Some("integer") => value.as_i64().is_some() || value.as_u64().is_some(),
        Some("number") => value.is_number(),
        Some("string") => value.is_string(),
        Some("boolean") => value.is_boolean(),
        Some("null") => value.is_null(),
        None => true,
        other => panic!("the advertised schema uses an unsupported type: {other:?}"),
    }
}

/// Resolve the local `#/…` references an advertised subschema uses against the advertised document.
fn resolve<'a>(schema: &'a Value, root: &'a Value) -> &'a Value {
    match schema.get("$ref").and_then(Value::as_str) {
        Some(reference) => root
            .pointer(&reference[1..])
            .unwrap_or_else(|| panic!("unresolvable $ref {reference}")),
        None => schema,
    }
}

/// Every object an advertised subschema describes is closed: an `{}` object cannot pass the manifest
/// and then fail decoding. Every `$ref` must resolve inside the manifest; a manifest-only client
/// never fetches a schema.
fn assert_closed(schema: &Value, root: &Value, seen: &mut Vec<String>) {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        assert!(
            reference.starts_with('#'),
            "an advertised $ref must stay inside the manifest: {reference}"
        );
        if seen.iter().any(|visited| visited == reference) {
            return;
        }
        seen.push(reference.to_string());
    }
    let schema = resolve(schema, root);

    for key in ["oneOf", "anyOf"] {
        for branch in schema
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            assert_closed(branch, root, seen);
        }
    }
    if let Some(nested) = schema.get("definitions").and_then(Value::as_object) {
        for definition in nested.values() {
            assert_closed(definition, root, seen);
        }
    }

    match schema.get("type").and_then(Value::as_str) {
        Some("object") => {
            assert!(
                schema
                    .get("additionalProperties")
                    .is_some_and(|closed| closed == &Value::Bool(false) || closed.is_object()),
                "an advertised object must be closed: {schema}"
            );
            let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
                return;
            };
            for property in properties.values() {
                assert_closed(property, root, seen);
            }
            for name in schema
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                assert!(
                    properties.contains_key(name),
                    "advertised required member {name} has no schema: {schema}"
                );
            }
        }
        Some("array") => assert_closed(
            schema
                .get("items")
                .expect("an advertised array names its items"),
            root,
            seen,
        ),
        _ => {}
    }
}

/// The smallest argument an advertised subschema admits — what a client reading only the manifest
/// would build. Strings are `x`-repeat, which satisfies every advertised `minLength` and pattern.
fn minimal(schema: &Value, root: &Value) -> Value {
    let schema = resolve(schema, root);
    if let Some(value) = schema.get("const") {
        return value.clone();
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        return values
            .first()
            .expect("an advertised enum has a member")
            .clone();
    }
    if let Some(branches) = schema
        .get("oneOf")
        .or_else(|| schema.get("anyOf"))
        .and_then(Value::as_array)
    {
        return minimal(&branches[0], root);
    }

    match schema.get("type").and_then(Value::as_str) {
        Some("object") => {
            let properties = schema.get("properties").and_then(Value::as_object);
            let mut object = Map::new();
            for name in schema
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                let member = properties
                    .and_then(|properties| properties.get(name))
                    .unwrap_or_else(|| panic!("advertised required member {name} has no schema"));
                object.insert(name.to_string(), minimal(member, root));
            }
            Value::Object(object)
        }
        Some("array") => {
            let items = schema
                .get("items")
                .expect("an advertised array names its items");
            let count = schema
                .get("minItems")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .max(1);
            Value::Array((0..count).map(|_| minimal(items, root)).collect())
        }
        Some("integer") => Value::from(schema.get("minimum").and_then(Value::as_i64).unwrap_or(1)),
        Some("number") => Value::from(schema.get("minimum").and_then(Value::as_f64).unwrap_or(1.0)),
        Some("boolean") => Value::Bool(false),
        Some("string") => {
            if schema.get("format").and_then(Value::as_str) == Some("date-time") {
                return Value::from("2026-01-01T00:00:00Z");
            }
            let length = schema
                .get("minLength")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .max(1);
            Value::from("x".repeat(length as usize))
        }
        other => {
            panic!("the advertised schema leaves a member unconstrained ({other:?}): {schema}")
        }
    }
}

#[test]
fn read_container_view_output_and_layer_nodes_name_node_kind() {
    use crate::spoke::{ContainerCard, ContainerChild, L0Card, NodeKind};

    let schema = read_container_view_output();
    let card_desc = schema["properties"]["card"]["description"]
        .as_str()
        .expect("card description");
    let children_desc = schema["properties"]["children"]["description"]
        .as_str()
        .expect("children description");
    assert!(card_desc.contains("node_kind"));
    assert!(card_desc.contains("\"collection\""));
    assert!(children_desc.contains("node_kind"));
    assert!(children_desc.contains("\"collection\""));
    assert!(children_desc.contains("\"document\""));

    let l0 = serde_json::to_value(L0Card {
        node_kind: NodeKind::Document,
        collection: "mind:spc_demo".into(),
        entry_id: "doc.1".into(),
        canonical_path: "docs/doc.1.md".into(),
        title: "Doc 1".into(),
        kind: None,
        tags: Vec::new(),
        summary: "summary".into(),
        version: 1,
        sections: 1,
        size: 10,
    })
    .unwrap();
    let container = serde_json::to_value(ContainerCard {
        node_kind: NodeKind::Collection,
        canonical_path: "docs".into(),
        parent: None,
        name: "docs".into(),
        depth: 1,
        summary: "docs: 1 document(s)".into(),
        kind: None,
        children: 1,
    })
    .unwrap();
    let child = serde_json::to_value(ContainerChild {
        node_kind: NodeKind::Document,
        entry_id: "doc.1".into(),
        canonical_path: "docs/doc.1.md".into(),
        kind: None,
        version: 1,
    })
    .unwrap();
    assert_eq!(l0["node_kind"], "document");
    assert_eq!(container["node_kind"], "collection");
    assert_eq!(child["node_kind"], "document");
}
