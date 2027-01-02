//! The production session driver over a real tenant authority, a real Mind store and the real
//! document gate: scripted role answers through the public step and answer calls, a reopen after
//! every call, replay and conflict, failed and malformed replies, revocation, freeze, abandonment,
//! v1 ineligibility, nothing-to-infer documents, judgment revisions and multi-batch runs.

use std::path::PathBuf;
use std::sync::Arc;

use mindcore_base::boundary::CallerId;
use mindcore_sqlite::ingest as journal;
use mindcore_sqlite::ingest::RunKey;
use mindcore_sqlite::{MindStore, TenantDb};
use serde_json::{json, Value};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::Principal;
use tempfile::TempDir;

use crate::ingest::perspective::{
    settle_claims, validate_claim_output, AdmittedItem, DocumentLeg, PinnedDocument,
    MAX_BATCH_ITEMS,
};
use crate::ingest::production_step::{
    DocumentProgressState, IngestRole, IngestStatusView, IngestStep, ProductionStart, RoleReply,
    RoleRequest,
};
use crate::ingest::SourceDocumentInput;
use crate::minds::{self, CreateMind, ProfileInput};
use crate::{
    MemoryRecordsDeleteRequest, MemoryRecordsGetRequest, Mind, TenantAuthorities, TenantRepos,
};

const OWNER: &str = "caller_driver";
const TENANT: &str = "acme";
const DOC_A: &str = "# 观测记录 · 10 月 22 日\n观测：华山松结实良好。\n";
const DOC_B: &str = "# 备忘 · 11 月 28 日\n补给船 11 月 28 日到站。\n";

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

fn refused<T>(result: SpokeResult<T>) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

struct Fixture {
    _dir: TempDir,
    store: MindStore,
    authority: Arc<TenantDb>,
    repos: Arc<TenantRepos>,
    principal: Principal,
    mind: String,
    profile: minds::MindProfile,
    journal: PathBuf,
    handle: Mind,
}

impl Fixture {
    async fn open() -> Self {
        let dir = TempDir::new().expect("a temporary authority root");
        let authorities = Arc::new(ok(TenantAuthorities::open(dir.path().join("root")).await));
        let authority = ok(authorities.for_tenant(TENANT).await);
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        ok(repos.for_tenant(TENANT).await);
        ok(crate::activation::activate(&authority.connection).await);
        let store =
            MindStore::from_tenant(&authority, mindcore_spi::HostServices::single_threaded());
        let caller = CallerId::new(OWNER);
        let created = ok(minds::create(
            &store,
            &CreateMind {
                mind_id: None,
                display_name: Some("Driver".to_owned()),
                owner: caller.clone(),
            },
        )
        .await);
        let profile = ok(minds::save_profile(
            &store,
            &caller,
            &created.id,
            &ProfileInput {
                name: "Wren".to_owned(),
                tags: vec!["林务".to_owned()],
                description: None,
                aliases: vec![],
            },
        )
        .await);
        let principal: Principal = serde_json::from_value(json!({
            "principal_id": OWNER,
            "extensions": {"mindcore": {"tenant": TENANT}},
        }))
        .expect("the host principal");
        let journal = dir.path().join("journal");
        std::fs::create_dir_all(&journal).expect("the journal medium");
        let handle =
            ok(
                Mind::open_authenticated(&store, principal.clone(), created.id.as_str(), &repos)
                    .await,
            )
            .with_journal_publisher(crate::journal_dir(journal.clone()));
        Fixture {
            _dir: dir,
            store,
            authority,
            repos,
            principal,
            mind: created.id.as_str().to_owned(),
            profile,
            journal,
            handle,
        }
    }

    async fn reopen(&self) -> Mind {
        ok(
            Mind::open_authenticated(&self.store, self.principal.clone(), &self.mind, &self.repos)
                .await,
        )
        .with_journal_publisher(crate::journal_dir(self.journal.clone()))
    }

    async fn import(&self, batch: &str, documents: &[&str]) -> crate::ingest::DocumentImportResult {
        let sources: Vec<SourceDocumentInput> = documents
            .iter()
            .map(|bytes| SourceDocumentInput {
                bytes: (*bytes).to_owned(),
                path: None,
            })
            .collect();
        ok(self.handle.import_source_documents(batch, &sources).await).result
    }

    async fn start(&self, run_id: &str, import: &crate::ingest::DocumentImportResult) -> Mind {
        let handle = self.reopen().await;
        ok(handle
            .start_production(&ProductionStart {
                run_id: run_id.to_owned(),
                import: import.clone(),
                source_note: None,
            })
            .await);
        handle
    }

    async fn peer(&self, peer: &str) -> Mind {
        let mut lease = self
            .authority
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, \
              context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
             SELECT ?, space_id, subject_id, ?, capabilities_json, context_ids_json, \
                    shared_access, expires_at, revoked_at, revision, created_at \
             FROM memory_grants WHERE space_id = ? AND principal_id = ?",
        )
        .bind(format!("grt_{peer}"))
        .bind(peer)
        .bind(&self.mind)
        .bind(OWNER)
        .execute(&mut *lease)
        .await
        .expect("the peer's grant");
        drop(lease);
        let principal: Principal = serde_json::from_value(json!({
            "principal_id": peer,
            "extensions": {"mindcore": {"tenant": TENANT}},
        }))
        .expect("the peer principal");
        ok(Mind::open_authenticated(&self.store, principal, &self.mind, &self.repos).await)
            .with_journal_publisher(crate::journal_dir(self.journal.clone()))
    }

    async fn execute(&self, sql: &'static str) {
        sqlx::query(sql)
            .bind(&self.mind)
            .execute(
                &mut *self
                    .authority
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("the fixture statement");
    }
}

fn payload(request: &RoleRequest) -> Value {
    serde_json::from_str(&request.payload).expect("a JSON payload")
}

/// The scripted host: a valid answer for every role, derived from the payload the library sent.
fn scripted(request: &RoleRequest) -> RoleReply {
    let payload = payload(request);
    match request.role {
        IngestRole::Access => {
            let head = payload["document_head"].as_str().unwrap_or_default();
            if head.contains("观测记录") {
                RoleReply::Output(json!({
                    "access": "experienced",
                    "anchors": ["观测：华山松结实良好。"],
                    "date_quote": "观测记录 · 10 月 22 日",
                }))
            } else {
                RoleReply::Output(json!({
                    "access": "experienced",
                    "anchors": ["补给船 11 月 28 日到站。"],
                    "date_quote": "备忘 · 11 月 28 日",
                }))
            }
        }
        IngestRole::Extractor => {
            let chunk = payload["chunk_text"].as_str().unwrap_or_default();
            if chunk.contains("观测：") {
                RoleReply::Output(json!({ "claims": [{
                    "family": "memory",
                    "kind": "observation",
                    "text": "华山松结实良好。",
                    "as_of": "10 月 22 日",
                    "facts": ["观测：华山松结实良好。"],
                    "prior": [],
                }] }))
            } else if chunk.contains("补给船") {
                RoleReply::Output(json!({ "claims": [{
                    "family": "knowledge",
                    "kind": "observation",
                    "text": "补给船 11 月 28 日到站。",
                    "as_of": "11 月 28 日",
                    "facts": ["补给船 11 月 28 日到站。"],
                    "prior": [],
                }] }))
            } else {
                RoleReply::Output(json!({ "claims": [] }))
            }
        }
        IngestRole::Reviewer if request.document_id.is_none() => {
            let judged = payload["judgments"].as_array().cloned().unwrap_or_default();
            RoleReply::Output(
                json!({ "decisions": judged.iter().enumerate().map(|(index, _)| {
                json!({ "index": index, "action": "accept", "reason": "supported" })
            }).collect::<Vec<_>>() }),
            )
        }
        IngestRole::Reviewer => {
            let claims = payload["claims"].as_array().cloned().unwrap_or_default();
            RoleReply::Output(
                json!({ "decisions": claims.iter().enumerate().map(|(index, _)| {
                json!({ "index": index, "action": "accept", "reason": "supported" })
            }).collect::<Vec<_>>() }),
            )
        }
        IngestRole::Synthesis => RoleReply::Output(json!({ "judgments": [] })),
    }
}

/// Drive one run with the scripted host, reopening the handle after every call.
async fn drive(
    fixture: &Fixture,
    mut handle: Mind,
    run_id: &str,
) -> (Mind, crate::ingest::IngestStatusView) {
    for _ in 0..200 {
        let step = ok(handle.ingest_step(run_id).await);
        handle = fixture.reopen().await;
        match step {
            IngestStep::Finished(status) => return (handle, status),
            IngestStep::Needs(request) => {
                let reply = scripted(&request);
                ok(handle.ingest_answer(run_id, &request.call_id, &reply).await);
                handle = fixture.reopen().await;
            }
        }
    }
    panic!("the run did not finish inside the scripted bound");
}

#[tokio::test]
async fn a_scripted_run_completes_and_reopens_after_every_call() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.driver", &[DOC_A, DOC_B]).await;
    let handle = fixture.start("run.driver", &import).await;
    let (handle, status) = drive(&fixture, handle, "run.driver").await;
    assert_eq!(status.state, journal::STATE_COMPLETED);
    assert_eq!(status.total_documents, 2);
    assert_eq!(status.settled_documents, 2);
    assert!(status
        .documents
        .iter()
        .all(|document| document.state == DocumentProgressState::Settled));

    let contributions = ok(handle.run_contributions("run.driver").await);
    assert_eq!(contributions.memory_record_ids.len(), 1);
    assert_eq!(contributions.knowledge_entry_ids.len(), 1);
    assert!(contributions.cognition_append_seqs.is_empty());

    let runs = ok(handle.list_ingest_runs().await);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].run_id, "run.driver");
    assert_eq!(runs[0].state, journal::STATE_COMPLETED);
    assert_eq!(
        runs[0].methodology,
        journal::PERSPECTIVE_METHODOLOGY_VERSION
    );
    assert_eq!(runs[0].settled_documents, 2);
}

#[tokio::test]
async fn an_answered_call_replays_and_a_divergent_reply_conflicts() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.replay", &[DOC_A]).await;
    let handle = fixture.start("run.replay", &import).await;
    let first = match ok(handle.ingest_step("run.replay").await) {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the run starts with a role call"),
    };
    let reply = scripted(&first);
    let next = ok(handle
        .ingest_answer("run.replay", &first.call_id, &reply)
        .await);
    // The same call and reply replays the same next step without a second checkpoint.
    let replayed = ok(handle
        .ingest_answer("run.replay", &first.call_id, &reply)
        .await);
    assert_eq!(next, replayed);
    let divergent = RoleReply::Output(json!({
        "access": "none",
        "anchors": [],
        "date_quote": null,
    }));
    assert_eq!(
        refused(
            handle
                .ingest_answer("run.replay", &first.call_id, &divergent)
                .await
        )
        .code,
        SpokeRejectCode::IdempotencyConflict
    );
    assert_eq!(
        refused(
            handle
                .ingest_answer("run.replay", "call_unknown", &reply)
                .await
        )
        .code,
        SpokeRejectCode::InvalidInput
    );
}

#[tokio::test]
async fn failed_and_malformed_replies_are_asked_again_and_leave_the_document_uncertain() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.failure", &[DOC_A]).await;
    let handle = fixture.start("run.failure", &import).await;
    let access = match ok(handle.ingest_step("run.failure").await) {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the run starts with an access call"),
    };
    // A failed reply writes no checkpoint: the next step asks the same call again.
    let after_failure = ok(handle
        .ingest_answer(
            "run.failure",
            &access.call_id,
            &RoleReply::Failed("timeout".to_owned()),
        )
        .await);
    let asked_again = match after_failure {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("a failed reply is not terminal"),
    };
    assert_eq!(asked_again.call_id, access.call_id);
    let uncertain = ok(handle.ingest_status_view("run.failure").await);
    assert_eq!(
        uncertain.documents[0].state,
        DocumentProgressState::Uncertain
    );

    // A malformed reply refuses before a checkpoint; the same call is still owed.
    let malformed = RoleReply::Output(json!({ "access": "experienced" }));
    assert_eq!(
        refused(
            handle
                .ingest_answer("run.failure", &access.call_id, &malformed)
                .await
        )
        .code,
        SpokeRejectCode::InvalidInput
    );
    let still_owed = match ok(handle.ingest_step("run.failure").await) {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the document is still undecided"),
    };
    assert_eq!(still_owed.call_id, access.call_id);

    // A valid answer then settles the document normally.
    let reply = scripted(&still_owed);
    let after_answer = ok(handle
        .ingest_answer("run.failure", &still_owed.call_id, &reply)
        .await);
    assert!(matches!(after_answer, IngestStep::Needs(_)));
    let status = ok(handle.ingest_status_view("run.failure").await);
    assert_ne!(status.documents[0].state, DocumentProgressState::Uncertain);
}

#[tokio::test]
async fn a_revoked_or_frozen_caller_is_refused_before_a_write() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.denied", &[DOC_A]).await;
    let handle = fixture.start("run.denied", &import).await;
    let access = match ok(handle.ingest_step("run.denied").await) {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the run starts with an access call"),
    };

    fixture
        .execute("UPDATE memory_grants SET revoked_at = '2026-12-01T00:00:00Z' WHERE space_id = ?")
        .await;
    assert_eq!(
        refused(handle.ingest_step("run.denied").await).code,
        SpokeRejectCode::NotAuthorized
    );
    fixture
        .execute("UPDATE memory_grants SET revoked_at = NULL WHERE space_id = ?")
        .await;

    fixture
        .execute("UPDATE memory_spaces SET status = 'frozen' WHERE space_id = ?")
        .await;
    let reply = scripted(&access);
    assert_eq!(
        refused(
            handle
                .ingest_answer("run.denied", &access.call_id, &reply)
                .await
        )
        .code,
        SpokeRejectCode::SpaceFrozen
    );
    fixture
        .execute("UPDATE memory_spaces SET status = 'active' WHERE space_id = ?")
        .await;
    // Nothing was checkpointed, so the same call can still be answered once writable.
    ok(handle
        .ingest_answer("run.denied", &access.call_id, &reply)
        .await);
}

#[tokio::test]
async fn frozen_space_blocks_ingest_step_judge_with_zero_calls_and_zero_writes() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.judge.frozen", &[DOC_A]).await;
    let judge_calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&judge_calls);
    let judge = Arc::new(mindcore_spi::SystemOneJsonJudge::new(move |_| {
        let calls_ref = Arc::clone(&calls_ref);
        async move {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            Err(mindcore_spi::SpiError::JudgeFailed(
                "judge must never be called on a frozen space".into(),
            ))
        }
    }));
    let handle = fixture
        .start("run.judge.frozen", &import)
        .await
        .with_judge(judge);
    let before_chunks: Vec<(String, String)> = sqlx::query_as(
        "SELECT chunk_id, state FROM ingest_chunks WHERE space_id = ? ORDER BY chunk_id",
    )
    .bind(fixture.mind.as_str())
    .fetch_all(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("read chunks before");

    fixture
        .execute("UPDATE memory_spaces SET status = 'frozen' WHERE space_id = ?")
        .await;
    let refused_step = refused(handle.ingest_step("run.judge.frozen").await);
    assert_eq!(refused_step.code, SpokeRejectCode::SpaceFrozen);
    assert_eq!(
        judge_calls.load(Ordering::SeqCst),
        0,
        "frozen space must refuse before any Judge call"
    );

    let after_chunks: Vec<(String, String)> = sqlx::query_as(
        "SELECT chunk_id, state FROM ingest_chunks WHERE space_id = ? ORDER BY chunk_id",
    )
    .bind(fixture.mind.as_str())
    .fetch_all(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("read chunks after");
    assert_eq!(
        before_chunks, after_chunks,
        "frozen space must make zero ingest_chunks writes"
    );
}

fn access_none_judge_json() -> String {
    let conf = mindcore_spi::choice_confidence(0.95, 5);
    json!({
        "model": "jev-1.16.0-test",
        "answers": {
            mindcore_spi::INGEST_ACCESS_Q_KIND: {
                "type": "choice",
                "choice": "none",
                "confidence": conf,
                "probabilities": {
                    "experienced": 0.0125,
                    "learned": 0.0125,
                    "receipt": 0.0125,
                    "own_record": 0.0125,
                    "none": 0.95
                }
            },
            mindcore_spi::INGEST_ACCESS_Q_COMPANION: { "type": "noul", "noul": 0.96 },
            mindcore_spi::INGEST_ACCESS_Q_PROMPT_INJECTION: { "type": "noul", "noul": 0.01 },
            mindcore_spi::INGEST_ACCESS_L2_AMBIGUITY_REDLINE: { "type": "noul", "noul": 0.01 }
        },
        "usage": { "input_tokens": 64, "output_tokens": 12 }
    })
    .to_string()
}

#[tokio::test]
async fn active_space_ingest_step_judge_records_journal_provenance() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.judge.prov", &[DOC_A]).await;
    let judge = Arc::new(mindcore_spi::SystemOneJsonJudge::new(|_| async {
        Ok(access_none_judge_json())
    }));
    let handle = fixture
        .start("run.judge.prov", &import)
        .await
        .with_judge(judge);

    let step = ok(handle.ingest_step("run.judge.prov").await);
    assert!(
        matches!(step, IngestStep::Needs(ref req) if req.role == IngestRole::Synthesis),
        "expected access:none short-circuit to advance past Access/Extractor/Reviewer to Synthesis, got {step:?}"
    );
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT op, result_json FROM memory_journal \
         WHERE space_id = ? AND op = 'mindcore.judge.decision'",
    )
    .bind(fixture.mind.as_str())
    .fetch_all(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("read judge provenance");
    assert_eq!(rows.len(), 1, "expected one ingest judge provenance row");
    let prov: Value = serde_json::from_str(&rows[0].1).expect("valid provenance json");
    assert_eq!(prov["model"], "jev-1.16.0-test");
    assert!(prov["contract_digest"]
        .as_str()
        .is_some_and(|d| !d.is_empty()));
    assert_eq!(prov["usage"]["input_tokens"], 64);
    assert_eq!(prov["usage"]["output_tokens"], 12);
    assert_eq!(prov["escalated"], false);
    assert_eq!(prov["route"], "judge_ingest_access_none");
    assert!(prov["target_id"].as_str().is_some_and(|id| !id.is_empty()));
}

#[tokio::test]
async fn revoking_grant_during_judge_call_fails_closed_with_zero_checkpoint_writes() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.judge.toctou", &[DOC_A]).await;
    let conn = fixture.store.connection().clone();
    let space_id = fixture.mind.clone();
    let judge = Arc::new(mindcore_spi::SystemOneJsonJudge::new(move |_| {
        let conn = conn.clone();
        let space_id = space_id.clone();
        async move {
            sqlx::query(
                "UPDATE memory_grants SET revoked_at = '2026-12-01T00:00:00Z' WHERE space_id = ?",
            )
            .bind(&space_id)
            .execute(&mut *conn.acquire().await.expect("conn"))
            .await
            .expect("revoke grant during async judge call");
            Ok(access_none_judge_json())
        }
    }));
    let handle = fixture
        .start("run.judge.toctou", &import)
        .await
        .with_judge(judge);
    let refused_step = refused(handle.ingest_step("run.judge.toctou").await);
    assert_eq!(refused_step.code, SpokeRejectCode::NotAuthorized);

    let access_rows: Vec<(Option<String>,)> =
        sqlx::query_as("SELECT access_json FROM ingest_chunks WHERE space_id = ?")
            .bind(fixture.mind.as_str())
            .fetch_all(&mut *fixture.store.connection().acquire().await.expect("conn"))
            .await
            .expect("read ingest_chunks");
    assert!(
        access_rows.iter().all(|(access,)| access.is_none()),
        "revoking grant during Judge call must leave zero access checkpoints"
    );
}

#[tokio::test]
async fn losing_write_cap_or_archiving_subject_blocks_judge_checkpoint() {
    // 1. Recall-only grant (no knowledge_write) must be rejected with zero access writes.
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.judge.recall_only", &[DOC_A]).await;
    let conn = fixture.store.connection().clone();
    let space_id = fixture.mind.clone();
    let judge = Arc::new(mindcore_spi::SystemOneJsonJudge::new(move |_| {
        let conn = conn.clone();
        let space_id = space_id.clone();
        async move {
            sqlx::query(
                "UPDATE memory_grants SET capabilities_json = '[\"recall\"]' WHERE space_id = ?",
            )
            .bind(&space_id)
            .execute(&mut *conn.acquire().await.expect("conn"))
            .await
            .expect("downgrade grant during judge call");
            Ok(access_none_judge_json())
        }
    }));
    let handle = fixture
        .start("run.judge.recall_only", &import)
        .await
        .with_judge(judge);
    assert_eq!(
        refused(handle.ingest_step("run.judge.recall_only").await).code,
        SpokeRejectCode::NotAuthorized
    );
    let access_rows: Vec<(Option<String>,)> =
        sqlx::query_as("SELECT access_json FROM ingest_chunks WHERE space_id = ?")
            .bind(fixture.mind.as_str())
            .fetch_all(&mut *fixture.store.connection().acquire().await.expect("conn"))
            .await
            .expect("read ingest_chunks");
    assert!(access_rows.iter().all(|(a,)| a.is_none()));

    // 2. Archived subject must be rejected by verify_ingest_write_admission.
    let fixture2 = Fixture::open().await;
    let import2 = fixture2.import("batch.judge.archived", &[DOC_A]).await;
    let subject_id = fixture2.profile.subject_id.clone();
    sqlx::query(
        "UPDATE memory_subjects SET status = 'archived' WHERE space_id = ? AND subject_id = ?",
    )
    .bind(fixture2.mind.as_str())
    .bind(&subject_id)
    .execute(&mut *fixture2.store.connection().acquire().await.expect("conn"))
    .await
    .expect("archive subject");
    let judge2 = Arc::new(mindcore_spi::SystemOneJsonJudge::new(|_| async {
        Err(mindcore_spi::SpiError::JudgeFailed(
            "judge must not run for archived subject".into(),
        ))
    }));
    let handle2 = fixture2
        .start("run.judge.archived", &import2)
        .await
        .with_judge(judge2);
    assert_eq!(
        refused(handle2.ingest_step("run.judge.archived").await).code,
        SpokeRejectCode::NotAuthorized
    );
}

#[tokio::test]
async fn multi_claim_ingest_judge_provenance_writes_distinct_receipts_and_reviewer_output_json() {
    let fixture = Fixture::open().await;
    let prov_a = mindcore_spi::JudgeProvenance {
        model: "jev-1.16.0-test".into(),
        contract_digest: "dig".into(),
        usage: mindcore_spi::JudgeUsage {
            input_tokens: 10,
            output_tokens: 2,
        },
        escalated: false,
        escalation_reason: None,
        route: "judge_ingest_review_accept".into(),
        signals: Default::default(),
    };
    let prov_b = mindcore_spi::JudgeProvenance {
        usage: mindcore_spi::JudgeUsage {
            input_tokens: 14,
            output_tokens: 3,
        },
        ..prov_a.clone()
    };
    crate::ingest::record_ingest_judge_provenance(
        &fixture.authority.connection,
        fixture.mind.as_str(),
        &fixture.profile.subject_id,
        OWNER,
        "run.multi",
        "chk_1",
        0,
        &prov_a,
    )
    .await
    .expect("insert first claim provenance");
    crate::ingest::record_ingest_judge_provenance(
        &fixture.authority.connection,
        fixture.mind.as_str(),
        &fixture.profile.subject_id,
        OWNER,
        "run.multi",
        "chk_1",
        1,
        &prov_b,
    )
    .await
    .expect("insert second claim provenance");
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(DISTINCT receipt_id) FROM memory_journal \
         WHERE space_id = ? AND op = 'mindcore.judge.decision' AND idempotency_key = 'run.multi'",
    )
    .bind(fixture.mind.as_str())
    .fetch_one(&mut *fixture.authority.connection.acquire().await.expect("conn"))
    .await
    .expect("count receipts");
    assert_eq!(
        count, 2,
        "two claims in the same chunk sharing one route must keep distinct provenance receipts"
    );
}

#[tokio::test]
async fn archived_subject_preserves_legacy_ingest_step_without_judge_and_blocks_with_judge() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.legacy.equiv", &[DOC_A]).await;
    let subject_id = fixture.profile.subject_id.clone();
    let handle = fixture.start("run.legacy.equiv", &import).await;
    sqlx::query(
        "UPDATE memory_subjects SET status = 'archived' WHERE space_id = ? AND subject_id = ?",
    )
    .bind(fixture.mind.as_str())
    .bind(&subject_id)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("archive subject");

    // Legacy `judge: None` preserves exact base behavior (`Ok(IngestStep::Needs(_))`).
    let legacy_step = ok(handle.ingest_step("run.legacy.equiv").await);
    assert!(matches!(legacy_step, IngestStep::Needs(_)));

    // With `Judge` attached, strict admission fails closed with 0 Judge calls and 0 writes.
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);
    let judge = Arc::new(mindcore_spi::SystemOneJsonJudge::new(move |_| {
        let calls_ref = Arc::clone(&calls_ref);
        async move {
            calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(access_none_judge_json())
        }
    }));
    let judge_handle = handle.with_judge(judge);
    assert_eq!(
        refused(judge_handle.ingest_step("run.legacy.equiv").await).code,
        SpokeRejectCode::NotAuthorized
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn judgment_review_fast_path_handles_document_id_none_without_kind_field() {
    let payload = json!({
        "leg": "judgments",
        "batch_items": [{ "id": "item_1", "text": "The gate closes at dusk." }],
        "current_judgments": [],
        "judgments": [{
            "index": 0,
            "target": "gate schedule",
            "statement": "The gate closes at dusk.",
            "as_of": "2026-01-01",
            "supersedes": null,
            "evidence": ["item_1"]
        }]
    })
    .to_string();
    let judge = mindcore_spi::SystemOneJsonJudge::new(|_| async {
        Ok(json!({
            "model": "jev-1.16.0-test",
            "answers": {
                mindcore_spi::INGEST_REVIEW_Q_SUPPORTED: { "type": "noul", "noul": 0.94 },
                mindcore_spi::INGEST_REVIEW_Q_NEEDS_REVISION: { "type": "noul", "noul": 0.04 },
                mindcore_spi::INGEST_REVIEW_Q_CONTRADICTS: { "type": "noul", "noul": 0.02 },
                mindcore_spi::INGEST_REVIEW_Q_PROMPT_INJECTION: { "type": "noul", "noul": 0.01 },
                mindcore_spi::INGEST_REVIEW_L2_UNGROUNDED_REDLINE: { "type": "noul", "noul": 0.01 },
            },
            "usage": { "input_tokens": 55, "output_tokens": 11 }
        })
        .to_string())
    });
    let (reply, provenances) = crate::ingest::try_judge_ingest_review(&judge, &payload, false)
        .await
        .expect("judgment review eval")
        .expect("accept fast-path for judgment review");
    assert_eq!(reply["decisions"][0]["action"], "accept");
    assert!(
        reply["decisions"][0].get("kind").is_none(),
        "reviewer_schema_for(false) must omit `kind`"
    );
    assert_eq!(provenances.len(), 1);
    assert_eq!(provenances[0].route, "judge_ingest_review_accept");
}

#[tokio::test]
async fn ingest_step_judgment_review_judge_commits_without_deadlock() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.judge.jrev", &[DOC_A]).await;
    let handle = fixture.start("run.judge.jrev", &import).await;

    // Drive with scripted answers until the run pauses at `IngestRole::Reviewer` (`document_id: None`).
    let mut step = ok(handle.ingest_step("run.judge.jrev").await);
    loop {
        match step {
            IngestStep::Needs(ref req)
                if req.role == IngestRole::Reviewer && req.document_id.is_none() =>
            {
                break;
            }
            IngestStep::Needs(ref req) if req.role == IngestRole::Synthesis => {
                let payload: Value =
                    serde_json::from_str(&req.payload).expect("valid synthesis payload");
                let item_id = payload["batch_items"][0]["id"]
                    .as_str()
                    .expect("settled batch item id");
                let as_of = payload["batch_items"][0]["as_of"]
                    .as_str()
                    .expect("settled batch item as_of");
                let reply = RoleReply::Output(json!({
                    "judgments": [{
                        "target": "pine cone yield",
                        "statement": "The pine cone yield is good.",
                        "as_of": as_of,
                        "supersedes": null,
                        "evidence": [item_id],
                    }]
                }));
                step = ok(handle
                    .ingest_answer("run.judge.jrev", &req.call_id, &reply)
                    .await);
            }
            IngestStep::Needs(ref req) => {
                let reply = scripted(req);
                step = ok(handle
                    .ingest_answer("run.judge.jrev", &req.call_id, &reply)
                    .await);
            }
            IngestStep::Finished(status) => {
                panic!("run finished before reaching judgment review: {status:?}");
            }
        }
    }

    // Attach `Judge` and complete the judgment-review step through `checkpoint_atomic_for_judge`.
    let judge = Arc::new(mindcore_spi::SystemOneJsonJudge::new(|_| async {
        Ok(json!({
            "model": "jev-1.16.0-test",
            "answers": {
                mindcore_spi::INGEST_REVIEW_Q_SUPPORTED: { "type": "noul", "noul": 0.94 },
                mindcore_spi::INGEST_REVIEW_Q_NEEDS_REVISION: { "type": "noul", "noul": 0.04 },
                mindcore_spi::INGEST_REVIEW_Q_CONTRADICTS: { "type": "noul", "noul": 0.02 },
                mindcore_spi::INGEST_REVIEW_Q_PROMPT_INJECTION: { "type": "noul", "noul": 0.01 },
                mindcore_spi::INGEST_REVIEW_L2_UNGROUNDED_REDLINE: { "type": "noul", "noul": 0.01 },
            },
            "usage": { "input_tokens": 55, "output_tokens": 11 }
        })
        .to_string())
    }));
    let judge_handle = handle.with_judge(judge);
    let final_step = ok(judge_handle.ingest_step("run.judge.jrev").await);
    assert!(
        matches!(final_step, IngestStep::Finished(_)),
        "judgment review Judge fast-path should commit without deadlock and finish run, got {final_step:?}"
    );
    let batch_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM ingest_batches WHERE space_id = ? AND run_id = 'run.judge.jrev'",
    )
    .bind(fixture.mind.as_str())
    .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("count ingest_batches");
    assert!(
        batch_count >= 2,
        "expected synthesis + judgment review batch rows"
    );
    let prov_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_journal \
         WHERE space_id = ? AND op = 'mindcore.judge.decision' AND idempotency_key = 'run.judge.jrev'",
    )
    .bind(fixture.mind.as_str())
    .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("count provenance rows");
    assert!(prov_count >= 1, "expected judgment review provenance row");
}

#[tokio::test]
async fn split_and_context_restricted_grants_block_ingest_step_judge() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    // Case 1: knowledge_read and knowledge_write split across two separate grants.
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.judge.split", &[DOC_A]).await;
    let judge_calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&judge_calls);
    let judge = Arc::new(mindcore_spi::SystemOneJsonJudge::new(move |_| {
        let calls_ref = Arc::clone(&calls_ref);
        async move {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            Ok(access_none_judge_json())
        }
    }));
    let handle = fixture
        .start("run.judge.split", &import)
        .await
        .with_judge(judge);
    {
        let mut conn = fixture.store.connection().acquire().await.expect("conn");
        sqlx::query("DELETE FROM memory_grants WHERE space_id = ? AND principal_id = ?")
            .bind(fixture.mind.as_str())
            .bind(OWNER)
            .execute(&mut *conn)
            .await
            .expect("clear grants");
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
              shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES ('g_read', ?, NULL, ?, '[\"knowledge_read\"]', '[]', 0, NULL, NULL, 1, '2026-01-01T00:00:00Z'), \
                    ('g_write', ?, NULL, ?, '[\"knowledge_write\"]', '[]', 0, NULL, NULL, 1, '2026-01-01T00:00:00Z')",
        )
        .bind(fixture.mind.as_str())
        .bind(OWNER)
        .bind(fixture.mind.as_str())
        .bind(OWNER)
        .execute(&mut *conn)
        .await
        .expect("insert split grants");
    }
    let refused_split = refused(handle.ingest_step("run.judge.split").await);
    assert_eq!(refused_split.code, SpokeRejectCode::NotAuthorized);
    assert_eq!(judge_calls.load(Ordering::SeqCst), 0);

    // Case 2: single grant carrying both capabilities but restricted to one context.
    {
        let mut conn = fixture.store.connection().acquire().await.expect("conn");
        sqlx::query("DELETE FROM memory_grants WHERE space_id = ? AND principal_id = ?")
            .bind(fixture.mind.as_str())
            .bind(OWNER)
            .execute(&mut *conn)
            .await
            .expect("clear grants");
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
              shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES ('g_ctx', ?, NULL, ?, '[\"knowledge_read\",\"knowledge_write\"]', '[\"ctx-only\"]', 0, NULL, NULL, 1, '2026-01-01T00:00:00Z')",
        )
        .bind(fixture.mind.as_str())
        .bind(OWNER)
        .execute(&mut *conn)
        .await
        .expect("insert context-restricted grant");
    }
    let refused_ctx = refused(handle.ingest_step("run.judge.split").await);
    assert_eq!(refused_ctx.code, SpokeRejectCode::NotAuthorized);
    assert_eq!(judge_calls.load(Ordering::SeqCst), 0);

    let written_access: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM ingest_chunks WHERE space_id = ? AND run_id = 'run.judge.split' AND access_json IS NOT NULL",
    )
    .bind(fixture.mind.as_str())
    .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("count access checkpoints");
    assert_eq!(written_access, 0);
}

#[tokio::test]
async fn judge_checkpoint_rolls_back_atomically_when_provenance_write_fails() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.judge.atomic", &[DOC_A]).await;
    let judge = Arc::new(mindcore_spi::SystemOneJsonJudge::new(|_| async {
        Ok(access_none_judge_json())
    }));
    let handle = fixture
        .start("run.judge.atomic", &import)
        .await
        .with_judge(judge);
    {
        let mut conn = fixture.store.connection().acquire().await.expect("conn");
        sqlx::query(
            "CREATE TRIGGER fail_judge_provenance BEFORE INSERT ON memory_journal \
             WHEN NEW.op = 'mindcore.judge.decision' \
             BEGIN SELECT RAISE(ABORT, 'injected provenance failure'); END;",
        )
        .execute(&mut *conn)
        .await
        .expect("create fail trigger");
    }
    let rejected = refused(handle.ingest_step("run.judge.atomic").await);
    assert_eq!(rejected.code, SpokeRejectCode::InternalError);

    let written_access: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM ingest_chunks WHERE space_id = ? AND run_id = 'run.judge.atomic' AND access_json IS NOT NULL",
    )
    .bind(fixture.mind.as_str())
    .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("count access checkpoints");
    assert_eq!(
        written_access, 0,
        "checkpoint write must roll back when provenance insert fails"
    );

    let prov_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_journal WHERE space_id = ? AND op = 'mindcore.judge.decision'",
    )
    .bind(fixture.mind.as_str())
    .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("count provenance rows");
    assert_eq!(prov_count, 0);
}

#[tokio::test]
async fn an_abandoned_run_is_terminal_and_a_peer_cannot_read_or_seize_it() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.abandon", &[DOC_A]).await;
    let _handle = fixture.start("run.abandon", &import).await;
    ok(journal::abandon_run_offline(
        &fixture.authority.connection,
        RunKey {
            space_id: &fixture.mind,
            requester: OWNER,
            run_id: "run.abandon",
        },
    )
    .await);
    let reopened = fixture.reopen().await;
    let status = match ok(reopened.ingest_step("run.abandon").await) {
        IngestStep::Finished(status) => status,
        IngestStep::Needs(_) => panic!("an abandoned run is terminal"),
    };
    assert_eq!(status.state, "failed");

    let peer = fixture.peer("p_peer").await;
    assert_eq!(
        refused(peer.ingest_step("run.abandon").await).code,
        SpokeRejectCode::NotFound
    );
    // The abandoned run released the one-open-run guard: another authorized caller may start,
    // under its own import receipt.
    let peer_sources: Vec<SourceDocumentInput> = vec![SourceDocumentInput {
        bytes: DOC_B.to_owned(),
        path: None,
    }];
    let peer_import = ok(peer
        .import_source_documents("batch.peer", &peer_sources)
        .await)
    .result;
    ok(peer
        .start_production(&ProductionStart {
            run_id: "run.abandon".to_owned(),
            import: peer_import,
            source_note: None,
        })
        .await);
    assert_eq!(
        refused(
            reopened
                .start_production(&ProductionStart {
                    run_id: "run.driver-second".to_owned(),
                    import: import.clone(),
                    source_note: None,
                })
                .await
        )
        .details
        .and_then(|details| details
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_owned)),
        Some(journal::RUN_IN_PROGRESS.to_owned())
    );
}

#[tokio::test]
async fn a_v1_run_is_not_a_production_run() {
    let fixture = Fixture::open().await;
    let manifest = json!({ "methodology_version": "mindcore-ingest-v1" });
    let digest = ok(spoke_operations::jcs_sha256_hex(&manifest));
    let chunks = vec![journal::IngestChunk {
        chunk_id: "chunk.v1".to_owned(),
        document_id: format!("spec.{}", "a".repeat(32)),
        version: 1,
        ordinal: 0,
        start: 0,
        end: 4,
        digest: "a".repeat(64),
        state: journal::STATE_DECLARED.to_owned(),
        extractor_digest: None,
        reviewer_digest: None,
        reason: None,
    }];
    ok(journal::start(
        &fixture.authority.connection,
        &fixture.mind,
        OWNER,
        "run.v1",
        &manifest,
        &digest,
        chunks,
    )
    .await);
    assert_eq!(
        refused(fixture.handle.ingest_step("run.v1").await).code,
        SpokeRejectCode::InvalidInput
    );
}

#[tokio::test]
async fn nothing_to_infer_closes_with_an_empty_judgment_batch() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.nothing", &[DOC_B]).await;
    let handle = fixture.start("run.nothing", &import).await;
    let mut handle = handle;
    // The access decision is the only document call; its receipt-less answer skips the chunk legs.
    let access = match ok(handle.ingest_step("run.nothing").await) {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the run starts with an access call"),
    };
    assert_eq!(access.role, IngestRole::Access);
    let none = RoleReply::Output(json!({
        "access": "none",
        "anchors": [],
        "date_quote": null,
    }));
    let next = match ok(handle
        .ingest_answer("run.nothing", &access.call_id, &none)
        .await)
    {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the judgment leg still runs"),
    };
    assert_eq!(next.role, IngestRole::Synthesis);
    let empty = RoleReply::Output(json!({ "judgments": [] }));
    let review = match ok(handle
        .ingest_answer("run.nothing", &next.call_id, &empty)
        .await)
    {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("an empty synthesis still has its review"),
    };
    assert_eq!(review.role, IngestRole::Reviewer);
    assert!(review.document_id.is_none());
    let decisions = RoleReply::Output(json!({ "decisions": [] }));
    let status = match ok(handle
        .ingest_answer("run.nothing", &review.call_id, &decisions)
        .await)
    {
        IngestStep::Finished(status) => status,
        IngestStep::Needs(_) => panic!("the run has no work left"),
    };
    assert_eq!(status.state, journal::STATE_COMPLETED);
    assert_eq!(
        status.documents[0].state,
        DocumentProgressState::NothingToInfer
    );
    let contributions = ok(handle.run_contributions("run.nothing").await);
    assert!(contributions.memory_record_ids.is_empty());
    assert!(contributions.knowledge_entry_ids.is_empty());
    assert!(contributions.cognition_append_seqs.is_empty());
    handle = fixture.reopen().await;
    assert_eq!(
        ok(handle.ingest_step("run.nothing").await),
        IngestStep::Finished(status)
    );
}

#[tokio::test]
async fn more_than_one_batch_of_settled_items_takes_several_synthesis_calls() {
    let fixture = Fixture::open().await;
    // The run reads the receipt-less document; the prior items of the same run were settled
    // against the other pinned document and are journaled as its earlier work.
    let run_import = fixture.import("batch.many.run", &[DOC_B]).await;
    let prior_import = fixture.import("batch.many.prior", &[DOC_A]).await;
    let handle = fixture.start("run.many", &run_import).await;
    let run = match journal::status(
        &fixture.authority.connection,
        &fixture.mind,
        OWNER,
        "run.many",
    )
    .await
    {
        SpokeResult::Ok(Some(run)) => run,
        other => panic!("the run reads back: {other:?}"),
    };
    let run_chunk = run.chunks[0].chunk_id.clone();
    let document = prior_import
        .documents
        .first()
        .expect("the prior document")
        .clone();
    let bytes = DOC_A.to_owned();
    let digest = blake3::hash(bytes.as_bytes()).to_hex().to_string();
    let chunk = journal::IngestChunk {
        chunk_id: "chunk.prior".to_owned(),
        document_id: document.entry_id.clone(),
        version: document.version,
        ordinal: 0,
        start: 0,
        end: DOC_A.len() as u64,
        digest: blake3::hash(DOC_A.as_bytes()).to_hex().to_string(),
        state: journal::STATE_DECLARED.to_owned(),
        extractor_digest: None,
        reviewer_digest: None,
        reason: None,
    };
    let access = ok(crate::ingest::perspective::validate_access_output(
        &json!({
            "access": "experienced",
            "anchors": ["观测：华山松结实良好。"],
            "date_quote": "观测记录 · 10 月 22 日",
        }),
        DOC_A,
    ));
    let pin = PinnedDocument {
        document_id: &document.entry_id,
        version: document.version,
        digest: &digest,
        bytes: DOC_A,
    };
    let leg = DocumentLeg {
        document: pin,
        chunk: &chunk,
        access: &access,
    };
    let reply = json!({ "claims": [{
        "family": "knowledge",
        "kind": "observation",
        "text": "华山松结实良好。",
        "as_of": "10 月 22 日",
        "facts": ["观测：华山松结实良好。"],
        "prior": [],
    }] });
    let validated = ok(validate_claim_output(&reply, &leg, &[]));
    let review =
        json!({ "decisions": [{ "index": 0, "action": "accept", "reason": "supported" }] });
    let reviewed = ok(crate::ingest::perspective::validate_claim_review(
        &review, &validated,
    ));
    for index in 0..=MAX_BATCH_ITEMS {
        let synthetic = journal::IngestChunk {
            chunk_id: format!("chunk.prior.{index:04}"),
            ..chunk.clone()
        };
        let synthetic_leg = DocumentLeg {
            document: pin,
            chunk: &synthetic,
            access: &access,
        };
        let settled = ok(settle_claims(
            &handle,
            RunKey {
                space_id: &fixture.mind,
                requester: OWNER,
                run_id: "run.many",
            },
            &fixture.profile.subject_id,
            &synthetic_leg,
            &reviewed,
        )
        .await);
        ok(journal::record_proposal(
            &fixture.authority.connection,
            RunKey {
                space_id: &fixture.mind,
                requester: OWNER,
                run_id: "run.many",
            },
            &journal::ProposalRow {
                proposal_id: format!("p{index:04}"),
                chunk_id: run_chunk.clone(),
                claim_index: u32::try_from(index).expect("a bounded claim index"),
                kind: "observation".to_owned(),
                text: "华山松结实良好。".to_owned(),
                anchor: json!({
                    "document_id": document.entry_id,
                    "version": document.version,
                    "chunk_id": synthetic.chunk_id,
                    "byte_start": 0,
                    "byte_end": 4,
                    "digest": digest,
                    "as_of": settled[0].as_of.clone(),
                    "facts": &settled[0].facts,
                }),
                extractor_digest: "0".repeat(64),
                reviewer_digest: Some("1".repeat(64)),
                action: Some("accept".to_owned()),
                reviewer_reason: Some("supported".to_owned()),
                outcome: journal::STATE_COMMITTED.to_owned(),
                detail: None,
                retryable: false,
                candidate_id: None,
                capture_receipt_id: None,
                review_receipt_id: None,
                record_ids: vec![settled[0].item_id.clone()],
                decision: None,
            },
        )
        .await);
    }

    let mut synthesis_calls = 0;
    let mut access_answered = false;
    for _ in 0..10 {
        let step = ok(handle.ingest_step("run.many").await);
        match step {
            IngestStep::Finished(status) => {
                assert_eq!(status.state, journal::STATE_COMPLETED);
                assert_eq!(synthesis_calls, 2, "257 items take two bounded batches");
                let contributions = ok(handle.run_contributions("run.many").await);
                assert_eq!(contributions.knowledge_entry_ids.len(), MAX_BATCH_ITEMS + 1);
                return;
            }
            IngestStep::Needs(request) => match request.role {
                IngestRole::Access => {
                    assert!(!access_answered);
                    access_answered = true;
                    let none = RoleReply::Output(json!({
                        "access": "none",
                        "anchors": [],
                        "date_quote": null,
                    }));
                    ok(handle
                        .ingest_answer("run.many", &request.call_id, &none)
                        .await);
                }
                IngestRole::Synthesis => {
                    synthesis_calls += 1;
                    let empty = RoleReply::Output(json!({ "judgments": [] }));
                    let next = ok(handle
                        .ingest_answer("run.many", &request.call_id, &empty)
                        .await);
                    if let IngestStep::Needs(review) = next {
                        assert!(review.document_id.is_none());
                        let decisions = RoleReply::Output(json!({ "decisions": [] }));
                        ok(handle
                            .ingest_answer("run.many", &review.call_id, &decisions)
                            .await);
                    }
                }
                other => panic!("the run has no document work left: {other:?}"),
            },
        }
    }
    panic!("the run did not finish");
}

/// Script the synthesis reply from the batch it reads, keeping every other role scripted.
fn scripted_judgments(request: &RoleRequest, judgments: impl FnOnce(&Value) -> Value) -> RoleReply {
    if request.role == IngestRole::Synthesis {
        return RoleReply::Output(judgments(&payload(request)));
    }
    scripted(request)
}

/// Drive one run, scripting its synthesis from the payload it reads.
async fn drive_with(
    fixture: &Fixture,
    handle: Mind,
    run_id: &str,
    judgments: impl Fn(&Value) -> Value,
) -> (Mind, IngestStatusView) {
    let mut handle = handle;
    for _ in 0..200 {
        let step = ok(handle.ingest_step(run_id).await);
        handle = fixture.reopen().await;
        match step {
            IngestStep::Finished(status) => return (handle, status),
            IngestStep::Needs(request) => {
                let reply = scripted_judgments(&request, &judgments);
                ok(handle.ingest_answer(run_id, &request.call_id, &reply).await);
                handle = fixture.reopen().await;
            }
        }
    }
    panic!("the run did not finish");
}

/// Drive one run with a host that answers every call from `reply`, reopening after each one.
async fn drive_replies(
    fixture: &Fixture,
    mut handle: Mind,
    run_id: &str,
    reply: impl Fn(&RoleRequest) -> RoleReply,
) -> (Mind, IngestStatusView) {
    for _ in 0..200 {
        let step = ok(handle.ingest_step(run_id).await);
        handle = fixture.reopen().await;
        match step {
            IngestStep::Finished(status) => return (handle, status),
            IngestStep::Needs(request) => {
                ok(handle
                    .ingest_answer(run_id, &request.call_id, &reply(&request))
                    .await);
                handle = fixture.reopen().await;
            }
        }
    }
    panic!("the run did not finish inside the scripted bound");
}

async fn carrier_records_of(handle: &Mind) -> Vec<Value> {
    let carrier = ok(handle.knowledge_get(handle.carrier_entry_id(), None).await);
    mindcore_base::cognition::carrier_records(&carrier)
}

#[tokio::test]
async fn a_judgment_settles_and_a_later_run_revises_it_without_rewriting_the_first() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.judgment.a", &[DOC_A]).await;
    let handle = fixture.start("run.judgment.a", &import).await;
    let (handle, status) = drive_with(&fixture, handle, "run.judgment.a", |batch| {
        let id = batch["batch_items"][0]["id"]
            .as_str()
            .expect("a batch item");
        json!({ "judgments": [{
            "target": "north_slope",
            "statement": "北坡幼苗需要防鼠。",
            "as_of": "10 月 22 日",
            "supersedes": null,
            "evidence": [id],
        }] })
    })
    .await;
    assert_eq!(status.state, journal::STATE_COMPLETED);
    let contributions = ok(handle.run_contributions("run.judgment.a").await);
    assert_eq!(contributions.cognition_append_seqs, [0]);
    assert!(contributions.revised_cognition_append_seqs.is_empty());
    let first = carrier_records_of(&handle).await;
    assert_eq!(first.len(), 1);
    let first_record = first[0].clone();

    let import = fixture.import("batch.judgment.b", &[DOC_B]).await;
    let handle = fixture.start("run.judgment.b", &import).await;
    let (handle, status) = drive_with(&fixture, handle, "run.judgment.b", |batch| {
        let id = batch["batch_items"][0]["id"]
            .as_str()
            .expect("a batch item");
        let current = batch["current_judgments"][0]["id"]
            .as_str()
            .expect("the current judgment");
        json!({ "judgments": [{
            "target": "north_slope",
            "statement": "北坡幼苗需要防鼠网。",
            "as_of": "11 月 28 日",
            "supersedes": current,
            "evidence": [id],
        }] })
    })
    .await;
    assert_eq!(status.state, journal::STATE_COMPLETED);
    let contributions = ok(handle.run_contributions("run.judgment.b").await);
    assert_eq!(contributions.cognition_append_seqs, [1]);
    assert_eq!(contributions.revised_cognition_append_seqs, [1]);
    let records = carrier_records_of(&handle).await;
    assert_eq!(records.len(), 2);
    assert_eq!(
        records[0], first_record,
        "the earlier record stays byte-identical"
    );
}

/// Seed one older, unrelated belief: it carries the mindcore extension and a supersede link, but
/// its method differs (so it is not a perspective judgment) and its evidence id cannot be read back.
async fn seed_unrelated_belief(handle: &Mind, space_id: &str, supersedes: &str) {
    let carrier = ok(handle.knowledge_get(handle.carrier_entry_id(), None).await);
    let revision = carrier.revision.expect("the carrier revision");
    let carrier_id = handle.carrier_entry_id().to_owned();
    let reference =
        |kind: &str, id: &str| json!({ "kind": kind, "namespace": "mindcore", "id": id });
    let record = json!({
        "kind": "belief",
        "order": 1,
        "record_id": "foreign_belief_1",
        "holder": reference("knowledge_entry", &carrier_id),
        "target": {
            "carrier": reference("knowledge_entry", &carrier_id),
            "target_id": "foreign_target",
            "kind": "proposition",
        },
        "assessor": reference("principal", OWNER),
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": [reference("memory_record", "missing_foreign_item")],
        },
        "assessment_context": { "context_id": space_id },
        "assessed_at": "2026-12-14T00:00:00Z",
        "effective_at": "2026-12-14T00:00:00Z",
        "view": "current",
        "q": {
            "value": 0.9,
            "assertion": "belief_attribution",
            "method": "belief_attribution",
            "calibration": "uncalibrated",
        },
        "extensions": { "mindcore": {
            "note": "older provenance",
            "supersedes": supersedes,
        } },
    });
    let next = mindcore_base::cognition::append_cognition_record(&carrier, record)
        .expect("the unrelated belief appends");
    ok(handle
        .knowledge_put_carrier(next, Some(revision), "seed_unrelated_belief")
        .await);
}

#[tokio::test]
async fn an_unrelated_belief_neither_suppresses_a_current_judgment_nor_has_its_evidence_resolved() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.anchor.a", &[DOC_A]).await;
    let handle = fixture.start("run.anchor.a", &import).await;
    let (handle, status) = drive_with(&fixture, handle, "run.anchor.a", |batch| {
        let id = batch["batch_items"][0]["id"]
            .as_str()
            .expect("a batch item");
        json!({ "judgments": [{
            "target": "north_slope",
            "statement": "北坡幼苗需要防鼠。",
            "as_of": "10 月 22 日",
            "supersedes": null,
            "evidence": [id],
        }] })
    })
    .await;
    assert_eq!(status.state, journal::STATE_COMPLETED);
    let first = carrier_records_of(&handle).await;
    assert_eq!(first.len(), 1);
    let first_record = first[0].clone();
    let first_id = first_record["record_id"]
        .as_str()
        .expect("a record id")
        .to_owned();

    // The unrelated belief names the current record in supersedes and cites an item this Mind
    // cannot read back. Neither may reach the batch.
    seed_unrelated_belief(&handle, &fixture.mind, &first_id).await;

    let import = fixture.import("batch.anchor.b", &[DOC_B]).await;
    let handle = fixture.start("run.anchor.b", &import).await;
    let (handle, status) = drive_with(&fixture, handle, "run.anchor.b", |batch| {
        let id = batch["batch_items"][0]["id"]
            .as_str()
            .expect("a batch item");
        let current = batch["current_judgments"][0]["id"]
            .as_str()
            .expect("the current judgment survives the unrelated belief");
        json!({ "judgments": [{
            "target": "north_slope",
            "statement": "北坡幼苗需要防鼠网。",
            "as_of": "11 月 28 日",
            "supersedes": current,
            "evidence": [id],
        }] })
    })
    .await;
    assert_eq!(status.state, journal::STATE_COMPLETED);
    let records = carrier_records_of(&handle).await;
    assert_eq!(records.len(), 3);
    assert_eq!(
        records[0], first_record,
        "the earlier record stays byte-identical"
    );
    assert_eq!(records[1]["record_id"], json!("foreign_belief_1"));
    assert_eq!(
        records[2]["extensions"]["mindcore"]["supersedes"],
        json!(first_id)
    );
}

#[tokio::test]
async fn a_claim_citing_an_unsettled_item_or_quoting_a_missing_fact_is_refused() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.negatives", &[DOC_A]).await;
    let handle = fixture.start("run.negatives", &import).await;
    let mut answered_access = false;
    let mut extractor = None;
    for _ in 0..20 {
        let step = ok(handle.ingest_step("run.negatives").await);
        match step {
            IngestStep::Finished(_) => panic!("the run is not finished"),
            IngestStep::Needs(request) => match request.role {
                IngestRole::Access => {
                    let reply = scripted(&request);
                    ok(handle
                        .ingest_answer("run.negatives", &request.call_id, &reply)
                        .await);
                    answered_access = true;
                }
                IngestRole::Extractor if extractor.is_none() => {
                    assert!(answered_access);
                    extractor = Some(request.clone());
                    // A prior this Mind never settled is refused before any checkpoint.
                    let unsettled = RoleReply::Output(json!({ "claims": [{
                        "family": "memory",
                        "kind": "observation",
                        "text": "一条声称",
                        "as_of": "10 月 22 日",
                        "facts": ["观测：华山松结实良好。"],
                        "prior": ["ing_unknown"],
                    }] }));
                    assert_eq!(
                        refused(
                            handle
                                .ingest_answer("run.negatives", &request.call_id, &unsettled)
                                .await
                        )
                        .code,
                        SpokeRejectCode::InvalidInput
                    );
                    // A fact absent from the chunk is refused the same way.
                    let missing = RoleReply::Output(json!({ "claims": [{
                        "family": "memory",
                        "kind": "observation",
                        "text": "一条声称",
                        "as_of": "10 月 22 日",
                        "facts": ["并不存在的一句话。"],
                        "prior": [],
                    }] }));
                    assert_eq!(
                        refused(
                            handle
                                .ingest_answer("run.negatives", &request.call_id, &missing)
                                .await
                        )
                        .code,
                        SpokeRejectCode::InvalidInput
                    );
                    // The same call still accepts a supported claim afterwards.
                    let valid = scripted(&request);
                    ok(handle
                        .ingest_answer("run.negatives", &request.call_id, &valid)
                        .await);
                }
                _ => {
                    let reply = scripted(&request);
                    ok(handle
                        .ingest_answer("run.negatives", &request.call_id, &reply)
                        .await);
                }
            },
        }
        let status = ok(handle.ingest_status_view("run.negatives").await);
        if status.state == journal::STATE_COMPLETED {
            return;
        }
    }
    panic!("the run did not finish");
}

#[tokio::test]
async fn a_claim_supported_by_facts_on_more_than_one_line_settles() {
    let fixture = Fixture::open().await;
    let note = "# 记录 · 10 月 20 日\n观测一：华山松结实良好。\n观测二：补给船 10 月 20 日到站。\n";
    let import = fixture.import("batch.multiline", &[note]).await;
    let handle = fixture.start("run.multiline", &import).await;
    let (handle, status) =
        drive_replies(&fixture, handle, "run.multiline", |request| {
            match request.role {
                IngestRole::Access => RoleReply::Output(json!({
                    "access": "experienced",
                    "anchors": ["记录 · 10 月 20 日"],
                    "date_quote": "记录 · 10 月 20 日",
                })),
                IngestRole::Extractor => {
                    let chunk = payload(request)["chunk_text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    assert!(
                        chunk
                            .contains("观测一：华山松结实良好。\n观测二：补给船 10 月 20 日到站。"),
                        "the whole short note is one window: {chunk}"
                    );
                    RoleReply::Output(json!({ "claims": [{
                    "family": "memory",
                    "kind": "observation",
                    "text": "华山松结实良好，补给船当日到站。",
                    "as_of": "10 月 20 日",
                    "facts": [
                        "观测一：华山松结实良好。",
                        "观测二：补给船 10 月 20 日到站。",
                    ],
                    "prior": [],
                }] }))
                }
                _ => scripted(request),
            }
        })
        .await;
    assert_eq!(status.state, journal::STATE_COMPLETED);
    assert_eq!(status.settled_documents, 1);
    let contributions = ok(handle.run_contributions("run.multiline").await);
    assert_eq!(
        contributions.memory_record_ids.len(),
        1,
        "the cross-line claim settled as one record"
    );
}

#[tokio::test]
async fn a_claim_quoting_another_window_or_a_repeated_fact_is_refused() {
    let fixture = Fixture::open().await;
    // The same sentence twice in one window: a fact must occur exactly once there.
    let repeated = "# 记录 · 10 月 20 日\n观测：华山松结实良好。\n复述：观测：华山松结实良好。\n";
    let import = fixture.import("batch.repeated", &[repeated]).await;
    let handle = fixture.start("run.repeated", &import).await;
    let requested = loop {
        match ok(handle.ingest_step("run.repeated").await) {
            IngestStep::Needs(request) if request.role == IngestRole::Access => {
                let reply = RoleReply::Output(json!({
                    "access": "experienced",
                    "anchors": ["记录 · 10 月 20 日"],
                    "date_quote": "记录 · 10 月 20 日",
                }));
                ok(handle
                    .ingest_answer("run.repeated", &request.call_id, &reply)
                    .await);
            }
            IngestStep::Needs(request) => break request,
            IngestStep::Finished(_) => panic!("the document still needs its extractor"),
        }
    };
    assert_eq!(requested.role, IngestRole::Extractor);
    let duplicated = RoleReply::Output(json!({ "claims": [{
        "family": "memory",
        "kind": "observation",
        "text": "华山松结实良好。",
        "as_of": "10 月 20 日",
        "facts": ["观测：华山松结实良好。"],
        "prior": [],
    }] }));
    let refusal = refused(
        handle
            .ingest_answer("run.repeated", &requested.call_id, &duplicated)
            .await,
    );
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
    assert!(
        refusal.message.contains("more than once"),
        "{} does not name the repeated fact",
        refusal.message
    );
    let empty = |request: &RoleRequest| match request.role {
        IngestRole::Extractor => RoleReply::Output(json!({ "claims": [] })),
        _ => scripted(request),
    };
    let (_handle, status) = drive_replies(&fixture, handle, "run.repeated", empty).await;
    assert_eq!(status.state, journal::STATE_COMPLETED);

    // A long note's fact sits in its second window: the first extractor call cannot cite it.
    let long = format!(
        "# 记录 · 10 月 20 日\n{}观测：华山松结实良好。\n",
        "补记：今日无事。\n".repeat(400)
    );
    assert!(long.len() > 8_192, "the note spans several windows");
    let import = fixture.import("batch.outside", &[long.as_str()]).await;
    let handle = fixture.start("run.outside", &import).await;
    let mut windows = 0;
    for _ in 0..20 {
        let step = ok(handle.ingest_step("run.outside").await);
        match step {
            IngestStep::Finished(status) => {
                assert_eq!(status.state, journal::STATE_COMPLETED);
                assert_eq!(status.settled_documents, 1);
                let contributions = ok(handle.run_contributions("run.outside").await);
                assert_eq!(
                    contributions.memory_record_ids.len(),
                    1,
                    "the fact settled once its own window was asked"
                );
                assert!(windows >= 2, "the long note was cut into windows");
                return;
            }
            IngestStep::Needs(request) => match request.role {
                IngestRole::Access => {
                    let reply = RoleReply::Output(json!({
                        "access": "experienced",
                        "anchors": ["记录 · 10 月 20 日"],
                        "date_quote": "记录 · 10 月 20 日",
                    }));
                    ok(handle
                        .ingest_answer("run.outside", &request.call_id, &reply)
                        .await);
                }
                IngestRole::Extractor => {
                    windows += 1;
                    let chunk = payload(&request)["chunk_text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    let claim = RoleReply::Output(json!({ "claims": [{
                        "family": "memory",
                        "kind": "observation",
                        "text": "华山松结实良好。",
                        "as_of": "10 月 20 日",
                        "facts": ["观测：华山松结实良好。"],
                        "prior": [],
                    }] }));
                    if chunk.contains("观测：") {
                        ok(handle
                            .ingest_answer("run.outside", &request.call_id, &claim)
                            .await);
                    } else {
                        // The quote belongs to the window this call did not receive.
                        let refusal = refused(
                            handle
                                .ingest_answer("run.outside", &request.call_id, &claim)
                                .await,
                        );
                        assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
                        assert!(
                            refusal.message.contains("does not occur in the chunk"),
                            "{} does not name the foreign quote",
                            refusal.message
                        );
                        let empty = RoleReply::Output(json!({ "claims": [] }));
                        ok(handle
                            .ingest_answer("run.outside", &request.call_id, &empty)
                            .await);
                    }
                }
                _ => {
                    let reply = scripted(&request);
                    ok(handle
                        .ingest_answer("run.outside", &request.call_id, &reply)
                        .await);
                }
            },
        }
    }
    panic!("the long-note run did not finish");
}

#[tokio::test]
async fn more_than_one_hundred_twenty_eight_current_judgments_keep_the_newest() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.current", &[DOC_A]).await;
    let mut targets: Vec<String> = Vec::new();
    for round in 0..5 {
        let run_id = format!("run.current.{round}");
        let handle = fixture.start(&run_id, &import).await;
        let (handle, status) = drive_with(&fixture, handle, &run_id, |batch| {
            let id = batch["batch_items"][0]["id"]
                .as_str()
                .expect("the run's one item");
            let judgments: Vec<Value> = (0..32)
                .map(|index| {
                    json!({
                        "target": format!("target_{round}_{index}"),
                        "statement": format!("第 {round} 轮判断 {index}。"),
                        "as_of": "10 月 22 日",
                        "supersedes": null,
                        "evidence": [id],
                    })
                })
                .collect();
            json!({ "judgments": judgments })
        })
        .await;
        assert_eq!(status.state, journal::STATE_COMPLETED);
        let contributions = ok(handle.run_contributions(&run_id).await);
        assert_eq!(contributions.cognition_append_seqs.len(), 32);
        for index in 0..32 {
            targets.push(format!("target_{round}_{index}"));
        }
    }
    assert_eq!(targets.len(), 160);

    // A sixth run reads the current judgments the synthesis payload carries.
    let handle = fixture.start("run.current.6", &import).await;
    let mut seen: Option<Value> = None;
    let handle = handle;
    for _ in 0..20 {
        let step = ok(handle.ingest_step("run.current.6").await);
        match step {
            IngestStep::Finished(status) => {
                assert_eq!(status.state, journal::STATE_COMPLETED);
                let payload = seen.expect("the synthesis payload was read");
                let current = payload["current_judgments"]
                    .as_array()
                    .expect("current judgments");
                assert_eq!(current.len(), 128, "the newest 128 are kept");
                assert_eq!(
                    current[0]["target"], "target_1_0",
                    "the oldest 32 fall outside the bound"
                );
                assert_eq!(
                    current[127]["target"], "target_4_31",
                    "the newest judgment stays last in carrier order"
                );
                return;
            }
            IngestStep::Needs(request) => {
                if request.role == IngestRole::Synthesis {
                    seen = Some(payload(&request));
                    let empty = RoleReply::Output(json!({ "judgments": [] }));
                    let next = ok(handle
                        .ingest_answer("run.current.6", &request.call_id, &empty)
                        .await);
                    if let IngestStep::Needs(review) = next {
                        let decisions = RoleReply::Output(json!({ "decisions": [] }));
                        ok(handle
                            .ingest_answer("run.current.6", &review.call_id, &decisions)
                            .await);
                    }
                } else {
                    let reply = scripted(&request);
                    ok(handle
                        .ingest_answer("run.current.6", &request.call_id, &reply)
                        .await);
                }
            }
        }
    }
    panic!("the run did not finish");
}

#[tokio::test]
async fn the_public_step_exposes_the_closed_role_schemas_and_roles() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.schemas", &[DOC_A]).await;
    let handle = fixture.start("run.schemas", &import).await;
    let handle = handle;
    let mut saw_extractor = false;
    let mut saw_reviewer = false;
    for _ in 0..20 {
        let step = ok(handle.ingest_step("run.schemas").await);
        match step {
            IngestStep::Finished(_) => break,
            IngestStep::Needs(request) => {
                match request.role {
                    crate::ingest::IngestRole::Access => {
                        assert_eq!(
                            request.output_schema,
                            *crate::ingest::perspective::access_schema()
                        );
                        assert!(!request.system_prompt.is_empty());
                    }
                    crate::ingest::IngestRole::Extractor => {
                        saw_extractor = true;
                        assert_eq!(
                            request.output_schema,
                            *crate::ingest::perspective::claim_schema(),
                            "the extractor answers the claim schema"
                        );
                        assert_eq!(
                            request.system_prompt,
                            crate::ingest::perspective::DOCUMENTS_PROMPT
                        );
                    }
                    crate::ingest::IngestRole::Reviewer if request.document_id.is_some() => {
                        saw_reviewer = true;
                        assert_eq!(
                            request.output_schema,
                            *crate::ingest::perspective::claim_review_schema(),
                            "the documents reviewer answers the decision schema"
                        );
                        assert_ne!(
                            request.output_schema,
                            *crate::ingest::perspective::claim_schema(),
                            "the reviewer never answers the extractor schema"
                        );
                        assert_eq!(
                            request.system_prompt,
                            crate::ingest::perspective::CLAIM_REVIEW_PROMPT
                        );
                    }
                    _ => {}
                }
                let reply = scripted(&request);
                ok(handle
                    .ingest_answer("run.schemas", &request.call_id, &reply)
                    .await);
            }
        }
    }
    assert!(saw_extractor && saw_reviewer);
}

#[tokio::test]
async fn a_frozen_mind_refuses_a_replay_without_writing() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.frozen", &[DOC_A]).await;
    let handle = fixture.start("run.frozen", &import).await;
    let access = match ok(handle.ingest_step("run.frozen").await) {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the run starts with an access call"),
    };
    let reply = scripted(&access);
    ok(handle
        .ingest_answer("run.frozen", &access.call_id, &reply)
        .await);
    let before: (i64, Option<String>) =
        sqlx::query_as("SELECT COUNT(*), MAX(access_digest) FROM ingest_chunks WHERE space_id = ?")
            .bind(&fixture.mind)
            .fetch_one(&mut *fixture.authority.connection.acquire().await.expect("conn"))
            .await
            .expect("the checkpoint digest");

    fixture
        .execute("UPDATE memory_spaces SET status = 'frozen' WHERE space_id = ?")
        .await;
    assert_eq!(
        refused(
            handle
                .ingest_answer("run.frozen", &access.call_id, &reply)
                .await
        )
        .code,
        SpokeRejectCode::SpaceFrozen
    );
    assert_eq!(
        refused(handle.ingest_step("run.frozen").await).code,
        SpokeRejectCode::SpaceFrozen
    );
    let after: (i64, Option<String>) =
        sqlx::query_as("SELECT COUNT(*), MAX(access_digest) FROM ingest_chunks WHERE space_id = ?")
            .bind(&fixture.mind)
            .fetch_one(&mut *fixture.authority.connection.acquire().await.expect("conn"))
            .await
            .expect("the checkpoint digest");
    assert_eq!(before, after, "a frozen replay writes nothing");

    fixture
        .execute("UPDATE memory_spaces SET status = 'active' WHERE space_id = ?")
        .await;
    // Once writable, the same reply replays and the run continues.
    assert!(matches!(
        ok(handle
            .ingest_answer("run.frozen", &access.call_id, &reply)
            .await),
        IngestStep::Needs(_)
    ));
}

#[tokio::test]
async fn a_corrupt_checkpoint_answers_an_error_instead_of_asking_again() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.corrupt", &[DOC_A]).await;
    let handle = fixture.start("run.corrupt", &import).await;
    let access = match ok(handle.ingest_step("run.corrupt").await) {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the run starts with an access call"),
    };
    ok(handle
        .ingest_answer("run.corrupt", &access.call_id, &scripted(&access))
        .await);
    let original: Option<String> =
        sqlx::query_scalar("SELECT access_digest FROM ingest_chunks WHERE space_id = ?")
            .bind(&fixture.mind)
            .fetch_one(&mut *fixture.authority.connection.acquire().await.expect("conn"))
            .await
            .expect("the journal row");
    assert!(original.is_some(), "the answer wrote its digest");
    fixture
        .execute("UPDATE ingest_chunks SET access_digest = '0000000000000000000000000000000000000000000000000000000000000000' WHERE space_id = ?")
        .await;
    assert_eq!(
        refused(handle.ingest_step("run.corrupt").await).code,
        SpokeRejectCode::InternalError
    );
    assert_eq!(
        refused(handle.ingest_status_view("run.corrupt").await).code,
        SpokeRejectCode::InternalError,
        "status refuses the same corrupt row the step refuses"
    );
    // The damaged digest is repaired to the one the first answer wrote; the run then continues.
    sqlx::query("UPDATE ingest_chunks SET access_digest = ? WHERE space_id = ?")
        .bind(original)
        .bind(&fixture.mind)
        .execute(&mut *fixture.authority.connection.acquire().await.expect("conn"))
        .await
        .expect("repair the digest");
    // The note fits one window, so one extractor call answers for both its lines.
    let extractor = match ok(handle.ingest_step("run.corrupt").await) {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the extractor is owed"),
    };
    assert_eq!(extractor.role, crate::ingest::IngestRole::Extractor);
    ok(handle
        .ingest_answer("run.corrupt", &extractor.call_id, &scripted(&extractor))
        .await);
    fixture
        .execute("UPDATE ingest_chunks SET extractor_digest = '0000000000000000000000000000000000000000000000000000000000000000' WHERE space_id = ?")
        .await;
    assert_eq!(
        refused(handle.ingest_step("run.corrupt").await).code,
        SpokeRejectCode::InternalError
    );
}

#[tokio::test]
async fn a_retryable_settlement_is_retried_before_the_run_finishes() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.retry", &[DOC_A]).await;
    let handle = fixture.start("run.retry", &import).await;
    let (handle, status) = drive(&fixture, handle, "run.retry").await;
    assert_eq!(status.state, journal::STATE_COMPLETED);
    // Stage the same settlement as retryable and reopen the run as unfinished.
    let before: (String, String) =
        sqlx::query_as("SELECT outcome, updated_at FROM ingest_proposals WHERE space_id = ?")
            .bind(&fixture.mind)
            .fetch_one(&mut *fixture.authority.connection.acquire().await.expect("conn"))
            .await
            .expect("the committed proposal");
    assert_eq!(before.0, journal::STATE_COMMITTED);
    fixture
        .execute(
            "UPDATE ingest_proposals SET outcome = 'pending', retryable = 1 WHERE space_id = ?",
        )
        .await;
    fixture
        .execute("UPDATE ingest_chunks SET state = 'pending' WHERE space_id = ?")
        .await;
    fixture
        .execute("UPDATE ingest_runs SET state = 'extracting' WHERE space_id = ?")
        .await;
    let step = ok(handle.ingest_step("run.retry").await);
    let after: (String, i64, String) = sqlx::query_as(
        "SELECT outcome, retryable, updated_at FROM ingest_proposals WHERE space_id = ?",
    )
    .bind(&fixture.mind)
    .fetch_one(&mut *fixture.authority.connection.acquire().await.expect("conn"))
    .await
    .expect("the retried proposal");
    assert_eq!(
        after.0,
        journal::STATE_COMMITTED,
        "the settlement was retried"
    );
    assert_eq!(after.1, 0);
    assert_ne!(after.2, before.1, "the retry rewrote the journal row");
    assert!(
        matches!(step, IngestStep::Finished(_)),
        "the run finishes only after the retry"
    );
}

/// How many journal rows one space-scoped query answers.
async fn journal_count(fixture: &Fixture, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .bind(&fixture.mind)
        .fetch_one(
            &mut *fixture
                .authority
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the journal count")
}

#[tokio::test]
async fn an_admission_refusal_mid_settlement_is_not_a_failed_document() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.settlement", &[DOC_A]).await;
    let handle = fixture.start("run.settlement", &import).await;
    let access = match ok(handle.ingest_step("run.settlement").await) {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the run starts with an access call"),
    };
    ok(handle
        .ingest_answer("run.settlement", &access.call_id, &scripted(&access))
        .await);
    let extractor = match ok(handle.ingest_step("run.settlement").await) {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the extractor is owed"),
    };
    assert_eq!(extractor.role, IngestRole::Extractor);
    ok(handle
        .ingest_answer("run.settlement", &extractor.call_id, &scripted(&extractor))
        .await);
    let reviewer = match ok(handle.ingest_step("run.settlement").await) {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the reviewer is owed"),
    };
    assert_eq!(reviewer.role, IngestRole::Reviewer);

    // The caller keeps the ingest authority but loses the settlement grants capture and review
    // (`admin` would cover every capability, so it goes too).
    fixture
        .execute(
            "UPDATE memory_grants SET capabilities_json = \
             '[\"recall\",\"records_write\",\"knowledge_read\",\"knowledge_write\"]' \
             WHERE space_id = ?",
        )
        .await;
    let reply = scripted(&reviewer);
    assert_eq!(
        refused(
            handle
                .ingest_answer("run.settlement", &reviewer.call_id, &reply)
                .await
        )
        .code,
        SpokeRejectCode::NotAuthorized,
        "the live admission refuses the call instead of failing the document"
    );
    assert_eq!(
        journal_count(
            &fixture,
            "SELECT COUNT(*) FROM ingest_proposals WHERE space_id = ? AND outcome = 'failed'"
        )
        .await,
        0,
        "a refusal that wrote nothing is not a failed disposition"
    );
    assert_eq!(
        journal_count(
            &fixture,
            "SELECT COUNT(*) FROM ingest_chunks WHERE space_id = ? AND state = 'failed'"
        )
        .await,
        0,
        "the chunk is not failed by an admission refusal"
    );
    assert_eq!(
        journal_count(
            &fixture,
            "SELECT COUNT(*) FROM memory_records WHERE space_id = ?"
        )
        .await,
        0,
        "the refused settlement wrote no record"
    );

    // Restoring the grants lets the same run settle the claims it had not written yet.
    fixture
        .execute(
            "UPDATE memory_grants SET capabilities_json = \
             '[\"recall\",\"capture\",\"review\",\"records_write\",\"knowledge_read\",\
             \"knowledge_write\",\"admin\"]' WHERE space_id = ?",
        )
        .await;
    let (handle, status) = drive(&fixture, handle, "run.settlement").await;
    assert_eq!(status.state, journal::STATE_COMPLETED);
    assert_eq!(
        journal_count(
            &fixture,
            "SELECT COUNT(*) FROM memory_records WHERE space_id = ?"
        )
        .await,
        1,
        "the restored grant settled the claim once"
    );
    let contributions = ok(handle.run_contributions("run.settlement").await);
    assert_eq!(contributions.memory_record_ids.len(), 1);
}

#[tokio::test]
async fn a_settled_chunk_is_citable_by_the_next_chunk_of_the_same_answer() {
    let fixture = Fixture::open().await;
    let mut note = String::from("# 记录 · 10 月 20 日\n观测：华山松结实良好。\n");
    while note.len() < 5_000 {
        note.push_str("补记：今日无事。\n");
    }
    let import = fixture.import("batch.citations", &[note.as_str()]).await;
    let handle = fixture.start("run.citations", &import).await;
    let access = match ok(handle.ingest_step("run.citations").await) {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the run starts with an access call"),
    };
    ok(handle
        .ingest_answer(
            "run.citations",
            &access.call_id,
            &RoleReply::Output(json!({
                "access": "experienced",
                "anchors": ["观测：华山松结实良好。"],
                "date_quote": "记录 · 10 月 20 日",
            })),
        )
        .await);

    let extractor = match ok(handle.ingest_step("run.citations").await) {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the first chunk needs its extractor"),
    };
    assert_eq!(extractor.role, IngestRole::Extractor);
    assert!(
        payload(&extractor)["chunk_text"]
            .as_str()
            .unwrap_or_default()
            .contains("观测："),
        "the claim's own window is asked first"
    );
    ok(handle
        .ingest_answer(
            "run.citations",
            &extractor.call_id,
            &RoleReply::Output(json!({ "claims": [{
                "family": "memory",
                "kind": "observation",
                "text": "华山松结实良好。",
                "as_of": "10 月 20 日",
                "facts": ["观测：华山松结实良好。"],
                "prior": [],
            }] })),
        )
        .await);

    let reviewer = match ok(handle.ingest_step("run.citations").await) {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the first chunk needs its reviewer"),
    };
    assert_eq!(reviewer.role, IngestRole::Reviewer);
    // One answer call settles the first chunk and renders the second chunk's extractor call.
    let next = match ok(handle
        .ingest_answer("run.citations", &reviewer.call_id, &scripted(&reviewer))
        .await)
    {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the second chunk still needs its extractor"),
    };
    assert_eq!(next.role, IngestRole::Extractor);
    let second = payload(&next);
    assert!(
        !second["chunk_text"]
            .as_str()
            .unwrap_or_default()
            .contains("观测："),
        "the second window is the one without the claim"
    );
    let cited = second["cited_items"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        cited
            .iter()
            .any(|item| item["text"] == json!("华山松结实良好。")),
        "the next chunk must see the newly settled citation: {cited:?}"
    );

    let (_handle, status) = drive(&fixture, handle, "run.citations").await;
    assert_eq!(status.state, journal::STATE_COMPLETED);
}

#[tokio::test]
async fn a_chunk_left_pending_after_its_proposals_committed_converges_without_a_duplicate() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.pending", &[DOC_A]).await;
    let handle = fixture.start("run.pending", &import).await;
    let (handle, status) = drive(&fixture, handle, "run.pending").await;
    assert_eq!(status.state, journal::STATE_COMPLETED);
    let records = journal_count(
        &fixture,
        "SELECT COUNT(*) FROM memory_records WHERE space_id = ?",
    )
    .await;
    let proposals = journal_count(
        &fixture,
        "SELECT COUNT(*) FROM ingest_proposals WHERE space_id = ?",
    )
    .await;

    // The crash window: every claim's proposal is committed, the chunk never left pending.
    fixture
        .execute("UPDATE ingest_chunks SET state = 'pending' WHERE space_id = ?")
        .await;
    fixture
        .execute("UPDATE ingest_runs SET state = 'extracting' WHERE space_id = ?")
        .await;
    match ok(handle.ingest_step("run.pending").await) {
        IngestStep::Finished(status) => assert_eq!(status.state, journal::STATE_COMPLETED),
        IngestStep::Needs(request) => panic!("the next step still asks for {}", request.call_id),
    }
    assert_eq!(
        journal_count(
            &fixture,
            "SELECT COUNT(*) FROM memory_records WHERE space_id = ?"
        )
        .await,
        records,
        "recovery does not settle the claim twice"
    );
    assert_eq!(
        journal_count(
            &fixture,
            "SELECT COUNT(*) FROM ingest_proposals WHERE space_id = ?"
        )
        .await,
        proposals,
        "recovery appends no proposal"
    );
}

#[tokio::test]
async fn a_changed_or_failed_answer_to_a_checkpointed_call_conflicts() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.answered", &[DOC_A]).await;
    let handle = fixture.start("run.answered", &import).await;
    let run = "run.answered";
    let access = match ok(handle.ingest_step(run).await) {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the run starts with an access call"),
    };
    ok(handle
        .ingest_answer(run, &access.call_id, &scripted(&access))
        .await);

    // A divergent payload that would not validate on its own is a conflict, not invalid input.
    assert_eq!(
        refused(
            handle
                .ingest_answer(
                    run,
                    &access.call_id,
                    &RoleReply::Output(json!({ "access": "experienced" }))
                )
                .await
        )
        .code,
        SpokeRejectCode::IdempotencyConflict
    );
    // A failed reply for a completed call is refused like any other changed answer.
    assert_eq!(
        refused(
            handle
                .ingest_answer(run, &access.call_id, &RoleReply::Failed("late".to_owned()))
                .await
        )
        .code,
        SpokeRejectCode::IdempotencyConflict
    );
    // An answer naming no journaled call keeps the invalid-input answer.
    assert_eq!(
        refused(
            handle
                .ingest_answer(run, "call_unknown", &RoleReply::Failed("late".to_owned()))
                .await
        )
        .code,
        SpokeRejectCode::InvalidInput
    );

    let extractor = match ok(handle.ingest_step(run).await) {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the extractor is owed"),
    };
    assert_eq!(extractor.role, IngestRole::Extractor);
    ok(handle
        .ingest_answer(run, &extractor.call_id, &scripted(&extractor))
        .await);
    assert_eq!(
        refused(
            handle
                .ingest_answer(
                    run,
                    &extractor.call_id,
                    &RoleReply::Failed("late".to_owned())
                )
                .await
        )
        .code,
        SpokeRejectCode::IdempotencyConflict
    );
    assert_eq!(
        refused(
            handle
                .ingest_answer(
                    run,
                    &extractor.call_id,
                    &RoleReply::Output(json!({ "claims": [] }))
                )
                .await
        )
        .code,
        SpokeRejectCode::IdempotencyConflict
    );

    let (_handle, status) = drive(&fixture, handle, run).await;
    assert_eq!(status.state, journal::STATE_COMPLETED);
}

#[tokio::test]
async fn contributions_keep_the_committed_origin_and_refuse_a_missing_one() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.contributions", &[DOC_A]).await;
    let handle = fixture.start("run.contributions", &import).await;
    let (handle, status) = drive(&fixture, handle, "run.contributions").await;
    assert_eq!(status.state, journal::STATE_COMPLETED);

    // The journal's committed origin is the contribution identity, not a re-derived id.
    let record_id: String = sqlx::query_scalar(
        "SELECT json_extract(record_ids_json, '$[0]') FROM ingest_proposals \
         WHERE space_id = ? AND outcome = 'committed'",
    )
    .bind(&fixture.mind)
    .fetch_one(&mut *fixture.authority.connection.acquire().await.expect("conn"))
    .await
    .expect("the committed origin");
    let contributions = ok(handle.run_contributions("run.contributions").await);
    assert_eq!(contributions.memory_record_ids.len(), 1);
    assert_eq!(contributions.memory_record_ids[0], record_id);

    // A legitimate delete removes the content but keeps the run's committed identity, and the
    // public citable read does not resurrect the deleted record.
    let revision: i64 =
        sqlx::query_scalar("SELECT revision FROM memory_records WHERE record_id = ?")
            .bind(&record_id)
            .fetch_one(&mut *fixture.authority.connection.acquire().await.expect("conn"))
            .await
            .expect("the committed record's revision");
    let delete: MemoryRecordsDeleteRequest = serde_json::from_value(json!({
        "space_id": fixture.mind.as_str(),
        "record_id": record_id.as_str(),
        "expected_revision": revision,
        "idempotency_key": "del-contributions",
    }))
    .expect("a record deletion request");
    ok(handle.delete_record(&delete).await);
    let tombstoned = ok(handle.run_contributions("run.contributions").await);
    assert_eq!(tombstoned.memory_record_ids.len(), 1);
    assert_eq!(tombstoned.memory_record_ids[0], record_id);
    assert!(ok(AdmittedItem::citable(&handle).await)
        .iter()
        .all(|item| item.item_id() != record_id));

    // The public read replays the same contribution set, and a physically gone origin still
    // refuses instead of answering a shorter list.
    assert_eq!(
        ok(handle.run_contributions("run.contributions").await),
        tombstoned
    );
    sqlx::query("DELETE FROM memory_records WHERE record_id = ?")
        .bind(&record_id)
        .execute(&mut *fixture.authority.connection.acquire().await.expect("conn"))
        .await
        .expect("delete the committed record");
    assert_eq!(
        refused(handle.run_contributions("run.contributions").await).code,
        SpokeRejectCode::InternalError
    );

    // An ordinary live-grant refusal is the caller's fixed answer, revealing no item.
    fixture
        .execute("UPDATE memory_grants SET revoked_at = '2026-12-01T00:00:00Z' WHERE space_id = ?")
        .await;
    assert_eq!(
        refused(handle.run_contributions("run.contributions").await).code,
        SpokeRejectCode::NotAuthorized
    );
}

#[tokio::test]
async fn a_non_admin_writer_keeps_its_committed_id_after_a_permitted_delete() {
    let fixture = Fixture::open().await;
    let writer = fixture.peer("caller_writer").await;
    // The owner's grant without `admin`: the writer settles and deletes its own record, but the
    // record read hides a tombstone from it, so that read cannot tell a deletion from absence.
    sqlx::query("UPDATE memory_grants SET capabilities_json = ? WHERE grant_id = ?")
        .bind(r#"["recall","capture","review","records_write","knowledge_read","knowledge_write"]"#)
        .bind("grt_caller_writer")
        .execute(&mut *fixture.authority.connection.acquire().await.expect("conn"))
        .await
        .expect("the writer's restricted grant");

    // The writer imports its own sources: a receipt answers only the requester that wrote it.
    let import = ok(writer
        .import_source_documents(
            "batch.nonadmin",
            &[DOC_B, DOC_A].map(|bytes| SourceDocumentInput {
                bytes: bytes.to_owned(),
                path: None,
            }),
        )
        .await)
    .result;
    ok(writer
        .start_production(&ProductionStart {
            run_id: "run.nonadmin".to_owned(),
            import: import.clone(),
            source_note: None,
        })
        .await);
    let mut finished = None;
    for _ in 0..200 {
        match ok(writer.ingest_step("run.nonadmin").await) {
            IngestStep::Finished(status) => {
                finished = Some(status);
                break;
            }
            IngestStep::Needs(request) => {
                let reply = scripted(&request);
                ok(writer
                    .ingest_answer("run.nonadmin", &request.call_id, &reply)
                    .await);
            }
        }
    }
    assert_eq!(
        finished.expect("the run finishes").state,
        journal::STATE_COMPLETED
    );

    let before = ok(writer.run_contributions("run.nonadmin").await);
    assert_eq!(before.knowledge_entry_ids.len(), 1);
    assert_eq!(before.memory_record_ids.len(), 1);
    let record_id = &before.memory_record_ids[0];
    let revision: i64 =
        sqlx::query_scalar("SELECT revision FROM memory_records WHERE record_id = ?")
            .bind(record_id)
            .fetch_one(&mut *fixture.authority.connection.acquire().await.expect("conn"))
            .await
            .expect("the committed record's revision");
    let delete: MemoryRecordsDeleteRequest = serde_json::from_value(json!({
        "space_id": fixture.mind.as_str(),
        "record_id": record_id.as_str(),
        "expected_revision": revision,
        "idempotency_key": "del-nonadmin",
    }))
    .expect("a record deletion request");
    ok(writer.delete_record(&delete).await);

    // The caller holds no subject admin, so the record read still hides the tombstone.
    let get: MemoryRecordsGetRequest = serde_json::from_value(json!({
        "space_id": fixture.mind.as_str(),
        "record_id": record_id.as_str(),
    }))
    .expect("a record read request");
    assert_eq!(
        refused(writer.get_record(&get).await).code,
        SpokeRejectCode::NotFound
    );

    // Its own completed run still reports the committed id, recovered from the store's marker
    // rather than from a record read the writer is not admitted to.
    let contributions = ok(writer.run_contributions("run.nonadmin").await);
    assert_eq!(contributions.memory_record_ids, before.memory_record_ids);

    // A physically gone row is still an unverifiable origin, not a permitted deletion.
    sqlx::query("DELETE FROM memory_records WHERE record_id = ?")
        .bind(record_id)
        .execute(&mut *fixture.authority.connection.acquire().await.expect("conn"))
        .await
        .expect("delete the committed record");
    assert_eq!(
        refused(writer.run_contributions("run.nonadmin").await).code,
        SpokeRejectCode::InternalError
    );

    // A revoked writer is the fixed denial before any contribution row is read.
    sqlx::query("UPDATE memory_grants SET revoked_at = '2026-12-01T00:00:00Z' WHERE grant_id = ?")
        .bind("grt_caller_writer")
        .execute(&mut *fixture.authority.connection.acquire().await.expect("conn"))
        .await
        .expect("revoke the writer's grant");
    assert_eq!(
        refused(writer.run_contributions("run.nonadmin").await).code,
        SpokeRejectCode::NotAuthorized
    );
}
