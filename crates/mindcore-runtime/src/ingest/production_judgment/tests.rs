//! The judgments leg over the real journal: two callers under one run id, bounded
//! current-judgment preparation, and review checkpoint revalidation.

use std::path::PathBuf;
use std::sync::Arc;

use mindcore_base::boundary::CallerId;
use mindcore_sqlite::ingest as journal;
use mindcore_sqlite::{MindStore, TenantDb};
use serde_json::{json, Value};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::Principal;
use tempfile::TempDir;

use crate::ingest::production_step::{
    IngestRole, IngestStatusView, IngestStep, ProductionStart, RoleReply, RoleRequest,
};
use crate::ingest::SourceDocumentInput;
use crate::minds::{self, CreateMind, ProfileInput};
use crate::{Mind, TenantAuthorities, TenantRepos};

const OWNER: &str = "caller_judgment";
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
        let store = MindStore::open(&authority.directory.join("authority.sqlite3"))
            .await
            .expect("the authority store");
        let caller = CallerId::new(OWNER);
        let created = ok(minds::create(
            &store,
            &CreateMind {
                mind_id: None,
                display_name: Some("Judgments".to_owned()),
                owner: caller.clone(),
            },
        )
        .await);
        ok(minds::save_profile(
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
            journal,
            handle,
        }
    }

    async fn reopen(&self) -> Mind {
        self.reopen_for(&self.principal).await
    }

    async fn reopen_for(&self, principal: &Principal) -> Mind {
        ok(Mind::open_authenticated(&self.store, principal.clone(), &self.mind, &self.repos).await)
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

    async fn peer(&self, peer: &str) -> (Mind, Principal) {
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
        let handle =
            ok(
                Mind::open_authenticated(&self.store, principal.clone(), &self.mind, &self.repos)
                    .await,
            )
            .with_journal_publisher(crate::journal_dir(self.journal.clone()));
        (handle, principal)
    }

    /// Reopen the journaled run as unfinished, as a restart after the batch set was stored.
    async fn restart(&self, run_id: &str) {
        sqlx::query(
            "UPDATE ingest_runs SET state = 'extracting' \
             WHERE space_id = ? AND requester = ? AND run_id = ?",
        )
        .bind(&self.mind)
        .bind(OWNER)
        .bind(run_id)
        .execute(
            &mut *self
                .authority
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the run restarts");
    }

    /// Corrupt one stored batch row's input digest.
    async fn tamper_input_digest(&self, run_id: &str, ordinal: u32) {
        sqlx::query(
            "UPDATE ingest_batches SET input_digest = ? \
             WHERE space_id = ? AND requester = ? AND run_id = ? AND ordinal = ?",
        )
        .bind("0".repeat(64))
        .bind(&self.mind)
        .bind(OWNER)
        .bind(run_id)
        .bind(i64::from(ordinal))
        .execute(
            &mut *self
                .authority
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the batch row is corrupted");
    }
}

fn payload(request: &RoleRequest) -> Value {
    serde_json::from_str(&request.payload).expect("a JSON payload")
}

async fn carrier_records_of(handle: &Mind) -> Vec<Value> {
    let carrier = ok(handle.knowledge_get(handle.carrier_entry_id(), None).await);
    mindcore_base::cognition::carrier_records(&carrier)
}

fn reference(kind: &str, id: &str) -> Value {
    json!({ "kind": kind, "namespace": "mindcore", "id": id })
}

/// One hand-written perspective judgment record, as the carrier would hold after a run.
fn seed_judgment(
    fixture: &Fixture,
    record_id: &str,
    target: &str,
    statement: &str,
    evidence: &[&str],
    supersedes: Option<&str>,
) -> Value {
    let carrier = fixture.handle.carrier_entry_id();
    let mut metadata = json!({
        "run_id": "run.seed",
        "batch": 0,
        "as_of": "10 月 22 日",
        "statement": statement,
        "carrier_revision": 1,
    });
    if let Some(supersedes) = supersedes {
        metadata["supersedes"] = json!(supersedes);
    }
    json!({
        "kind": "belief",
        "order": 1,
        "record_id": record_id,
        "holder": reference("knowledge_entry", carrier),
        "target": {
            "carrier": reference("knowledge_entry", carrier),
            "target_id": target,
            "kind": "proposition",
        },
        "assessor": reference("principal", OWNER),
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": evidence
                .iter()
                .map(|id| reference("memory_record", id))
                .collect::<Vec<_>>(),
        },
        "assessment_context": { "context_id": &fixture.mind },
        "assessed_at": "2026-12-14T00:00:00Z",
        "effective_at": "2026-12-14T00:00:00Z",
        "view": "current",
        "q": {
            "value": 1.0,
            "assertion": "belief_attribution",
            "method": "ingest_judgment",
            "calibration": "uncalibrated",
        },
        "extensions": { "mindcore": metadata },
    })
}

/// Append hand-written judgment records to the Mind's carrier in one write.
async fn seed_records(handle: &Mind, records: &[Value]) {
    let mut carrier = ok(handle.knowledge_get(handle.carrier_entry_id(), None).await);
    let revision = carrier.revision.expect("the carrier revision");
    for record in records {
        carrier = mindcore_base::cognition::append_cognition_record(&carrier, record.clone())
            .expect("the seeded record appends");
    }
    ok(handle
        .knowledge_put_carrier(carrier, Some(revision), "seed_judgments")
        .await);
}

/// The scripted host: a valid answer for every role, with the synthesis reply supplied per test.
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

/// Drive one run, scripting the synthesis reply from the batch it reads.
async fn drive(
    fixture: &Fixture,
    principal: &Principal,
    mut handle: Mind,
    run_id: &str,
    synthesis: impl Fn(&Value) -> Value,
) -> (Mind, IngestStatusView) {
    for _ in 0..100 {
        let step = ok(handle.ingest_step(run_id).await);
        handle = fixture.reopen_for(principal).await;
        match step {
            IngestStep::Finished(status) => return (handle, status),
            IngestStep::Needs(request) => {
                let reply = if request.role == IngestRole::Synthesis {
                    RoleReply::Output(synthesis(&payload(&request)))
                } else {
                    scripted(&request)
                };
                ok(handle.ingest_answer(run_id, &request.call_id, &reply).await);
                handle = fixture.reopen_for(principal).await;
            }
        }
    }
    panic!("the run did not finish inside the scripted bound");
}

#[tokio::test]
async fn a_second_caller_reuses_a_run_id_without_crossing_judgments() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.owner", &[DOC_A]).await;
    let handle = fixture.start("run.shared", &import).await;
    let (handle, status) = drive(
        &fixture,
        &fixture.principal,
        handle,
        "run.shared",
        |batch| {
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
        },
    )
    .await;
    assert_eq!(status.state, journal::STATE_COMPLETED);
    let owner_view = ok(handle.run_contributions("run.shared").await);
    assert_eq!(owner_view.cognition_append_seqs, [0]);
    let owner_record = carrier_records_of(&handle)
        .await
        .into_iter()
        .next()
        .expect("the owner's judgment");
    let owner_id = owner_record["record_id"]
        .as_str()
        .expect("a record id")
        .to_owned();

    // The same run id under another authorized caller is a different run. The owner's judgment
    // stays this Mind's current judgment for the target, and the peer revises it.
    let (peer, peer_principal) = fixture.peer("p_peer").await;
    let peer_import = ok(peer
        .import_source_documents(
            "batch.peer",
            &[SourceDocumentInput {
                bytes: DOC_B.to_owned(),
                path: None,
            }],
        )
        .await)
    .result;
    ok(peer
        .start_production(&ProductionStart {
            run_id: "run.shared".to_owned(),
            import: peer_import,
            source_note: None,
        })
        .await);
    let (peer, status) = drive(&fixture, &peer_principal, peer, "run.shared", |batch| {
        let current = batch["current_judgments"][0]["id"]
            .as_str()
            .expect("the owner's judgment is still current");
        assert_eq!(current, owner_id, "the peer reads the owner's judgment");
        let id = batch["batch_items"][0]["id"]
            .as_str()
            .expect("a batch item");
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

    let records = carrier_records_of(&peer).await;
    assert_eq!(records.len(), 2);
    assert_eq!(
        records[0], owner_record,
        "the owner's record stays byte-identical"
    );
    assert_eq!(
        records[1]["extensions"]["mindcore"]["supersedes"],
        json!(owner_id)
    );
    assert_eq!(
        records[1]["assessor"]["id"],
        json!("p_peer"),
        "the revision belongs to the caller that wrote it"
    );

    let owner_view = ok(handle.run_contributions("run.shared").await);
    assert_eq!(
        owner_view.cognition_append_seqs,
        [0],
        "the owner's run claims only its own record"
    );
    assert!(owner_view.revised_cognition_append_seqs.is_empty());
    let peer_view = ok(peer.run_contributions("run.shared").await);
    assert_eq!(
        peer_view.cognition_append_seqs,
        [1],
        "the peer's run claims only its own revision"
    );
    assert_eq!(peer_view.revised_cognition_append_seqs, [1]);
}

#[tokio::test]
async fn superseded_and_out_of_window_judgments_resolve_no_evidence() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.retained", &[DOC_A]).await;
    let handle = fixture.start("run.retained", &import).await;
    let (handle, status) = drive(
        &fixture,
        &fixture.principal,
        handle,
        "run.retained",
        |batch| {
            let id = batch["batch_items"][0]["id"]
                .as_str()
                .expect("a batch item");
            json!({ "judgments": [{
            "target": "retained_target",
            "statement": "北坡幼苗需要防鼠。",
            "as_of": "10 月 22 日",
            "supersedes": null,
            "evidence": [id],
        }] })
        },
    )
    .await;
    assert_eq!(status.state, journal::STATE_COMPLETED);
    let records = carrier_records_of(&handle).await;
    let item_id = records[0]["basis"]["evidence"][0]["id"]
        .as_str()
        .expect("the settled item")
        .to_owned();

    // History the next batch must not resolve: one unreadable current judgment older than the
    // 128 most recent, one unreadable superseded judgment, and 127 readable currents plus the
    // readable revision that supersedes the retired one.
    let mut seeds = vec![seed_judgment(
        &fixture,
        "seed_out_of_window",
        "seed_out_of_window",
        "older than the bound",
        &["ing_missing_out"],
        None,
    )];
    for index in 0..127 {
        seeds.push(seed_judgment(
            &fixture,
            &format!("seed_bulk_{index:03}"),
            &format!("seed_target_{index:03}"),
            "bulk current judgment",
            &[item_id.as_str()],
            None,
        ));
    }
    seeds.push(seed_judgment(
        &fixture,
        "seed_superseded",
        "seed_revision",
        "superseded judgment",
        &["ing_missing_superseded"],
        None,
    ));
    seeds.push(seed_judgment(
        &fixture,
        "seed_revision",
        "seed_revision",
        "revised judgment",
        &[item_id.as_str()],
        Some("seed_superseded"),
    ));
    seed_records(&handle, &seeds).await;

    let import = fixture.import("batch.after", &[DOC_B]).await;
    let mut handle = fixture.start("run.after", &import).await;
    let mut current: Option<Vec<Value>> = None;
    for _ in 0..100 {
        let step = ok(handle.ingest_step("run.after").await);
        handle = fixture.reopen().await;
        match step {
            IngestStep::Finished(status) => {
                assert_eq!(status.state, journal::STATE_COMPLETED);
                let current = current.expect("the synthesis payload was read");
                assert_eq!(current.len(), 128, "the newest 128 are kept");
                assert_eq!(current[0]["target"], json!("seed_target_000"));
                assert_eq!(current[127]["target"], json!("seed_revision"));
                return;
            }
            IngestStep::Needs(request) => {
                let reply = if request.role == IngestRole::Synthesis {
                    let payload = payload(&request);
                    current = Some(
                        payload["current_judgments"]
                            .as_array()
                            .cloned()
                            .expect("current judgments"),
                    );
                    RoleReply::Output(json!({ "judgments": [] }))
                } else {
                    scripted(&request)
                };
                ok(handle
                    .ingest_answer("run.after", &request.call_id, &reply)
                    .await);
                handle = fixture.reopen().await;
            }
        }
    }
    panic!("the run did not finish inside the scripted bound");
}

#[tokio::test]
async fn a_restart_refuses_a_corrupted_review_input_digest() {
    let fixture = Fixture::open().await;
    let import = fixture.import("batch.review", &[DOC_A]).await;
    let handle = fixture.start("run.review", &import).await;
    let (handle, status) = drive(
        &fixture,
        &fixture.principal,
        handle,
        "run.review",
        |_| json!({ "judgments": [] }),
    )
    .await;
    assert_eq!(status.state, journal::STATE_COMPLETED);

    // A legitimate restart reads the stored batches again and still closes the run.
    fixture.restart("run.review").await;
    match ok(handle.ingest_step("run.review").await) {
        IngestStep::Finished(status) => assert_eq!(status.state, journal::STATE_COMPLETED),
        IngestStep::Needs(_) => panic!("the settled run has no work left"),
    }

    // A corrupted review input digest fails closed, exactly like a corrupted synthesis input.
    fixture.restart("run.review").await;
    fixture.tamper_input_digest("run.review", 1).await;
    let refusal = refused(handle.ingest_step("run.review").await);
    assert_eq!(refusal.code, SpokeRejectCode::InternalError);
    assert!(
        refusal
            .message
            .contains("judgment review no longer matches its inputs"),
        "{}",
        refusal.message
    );
}
