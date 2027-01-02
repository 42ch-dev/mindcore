// The one serving assertion and its fixture compile only with `serving`; the rest stay default.
#![cfg_attr(not(feature = "serving"), allow(dead_code))]
//! The Mind handle `mindcore_runtime::Mind`: `open` through the registry under the caller's
//! live grants, the registry's own `NotFound` for a Mind the caller cannot see, and a frozen
//! Mind opening because the handle acts on no status from the row.

use chrono::Utc;
use mindcore_base::boundary::CallerId;
use mindcore_base::ids::SubjectId;
use mindcore_base::ids::{mint, MindId, SpaceId};
use mindcore_base::ir::MemoryRepository;
use mindcore_base::ir::{MemoryGrantRow, MemoryJournalRow};
use mindcore_base::knowledge::{KnowledgeScope, SOURCE_ANCHOR_REQUIRED};
use mindcore_runtime::journal_dir;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{AbsorbCandidateOutcome, ContextPack, Embedder, EmbeddingIdentity};
use mindcore_runtime::{
    Capture, Deliberation, KnowledgeReadPlan, MemoryCandidatesDismissRequest,
    MemoryCandidatesGetRequest, MemoryCandidatesListRequest, MemoryGrantsGrantRequest,
    MemoryGrantsListRequest, MemoryGrantsRevokeRequest, MemoryRecordsCreateRequest,
    MemoryRecordsDeleteRequest, MemoryRecordsGetRequest, MemoryRecordsListRequest,
    MemoryRecordsPromoteRequest, MemoryRecordsUpdateRequest, MemorySpacesFreezeRequest,
    MemorySpacesUnfreezeRequest, MemorySubjectsEnsureRequest, MemorySubjectsFenceRequest,
    MemorySubjectsGetRequest, Mind, MindProviders, Recall,
};
use mindcore_spi::SpiError;
use mindcore_sqlite::{ConnectionHandle, MindStore, SqliteMemoryRepository};
use serde_json::{json, Map, Number, Value};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::data::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
use spoke_schemas::memory_candidates_review_request::Decision;
use spoke_schemas::KnowledgeEntry;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use tempfile::TempDir;

const OWNER: &str = "caller_wren";
const CELL: &str = "cell_context";

fn request(owner: &str) -> CreateMind {
    CreateMind {
        mind_id: None,
        display_name: Some("Wren".to_string()),
        owner: CallerId::new(owner),
    }
}

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

fn reject_code<T>(result: SpokeResult<T>) -> SpokeRejectCode {
    match result {
        SpokeResult::Reject(reject) => reject.code,
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

async fn fixture() -> (TempDir, MindStore) {
    let dir = TempDir::new().expect("temporary directory");
    let store = MindStore::open(&dir.path().join("minds.db"))
        .await
        .expect("open store");
    (dir, store)
}

async fn freeze_space(store: &MindStore, space_id: &str) {
    let repo = SqliteMemoryRepository;
    let mut lease = store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin");
    let mut space = repo
        .space(&mut tx, &SpaceId::new(space_id))
        .await
        .expect("read space")
        .expect("the space row exists");
    let observed = space.revision.clone();
    space.status = "frozen".to_string();
    space.revision = Number::from(space.revision.as_i64().unwrap_or(0) + 1);
    assert!(
        repo.update_space(&mut tx, &space, &observed)
            .await
            .expect("freeze the space"),
        "the freeze applies"
    );
    tx.commit().await.expect("commit");
    drop(lease);
}

#[tokio::test]
async fn open_returns_the_handle_of_the_mind_the_caller_may_see() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);

    let handle = ok(Mind::open(&store, &owner, &created.id).await);
    assert_eq!(handle.row(), &created, "the handle keeps the row open read");
    assert_eq!(
        handle.carrier_entry_id(),
        created.carrier_entry_id,
        "the carrier the row names"
    );
    assert!(
        !handle.carrier_entry_id().is_empty(),
        "a carrier coordinate, never `ke_carrier` re-derived here"
    );
}

#[tokio::test]
async fn authenticated_open_binds_the_registry_caller_and_requires_a_tenant() {
    let (dir, _host_store) = fixture().await;
    let authorities = Arc::new(ok(mindcore_sqlite::TenantAuthorities::open(
        dir.path().join("tenants"),
    )
    .await));
    let authority = ok(authorities.for_tenant("acme").await);
    let store = MindStore::from_tenant(
        &authority,
        mindcore_runtime::HostServices::single_threaded(),
    );
    let foreign_authority = ok(authorities.for_tenant("other").await);
    let foreign_store = MindStore::from_tenant(
        &foreign_authority,
        mindcore_runtime::HostServices::single_threaded(),
    );
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let foreign = ok(minds::create(&foreign_store, &request(OWNER)).await);
    let repos = Arc::new(mindcore_runtime::spoke::entry::TenantRepos::new(
        authorities,
    ));
    let principal = serde_json::from_value(json!({
        "principal_id": OWNER, "extensions": {"mindcore": {"tenant": "acme"}}
    }))
    .unwrap();
    let handle = ok(Mind::open_authenticated(&store, principal, created.id.as_str(), &repos).await);
    assert_eq!(handle.row(), &created);
    let principal = serde_json::from_value(json!({
        "principal_id": OWNER, "extensions": {"mindcore": {"tenant": "acme"}}
    }))
    .unwrap();
    assert_eq!(
        reject_code(
            Mind::open_authenticated(&foreign_store, principal, foreign.id.as_str(), &repos).await
        ),
        SpokeRejectCode::NotAuthorized
    );
    let bare = serde_json::from_value(json!({"principal_id": OWNER, "extensions": {}})).unwrap();
    assert_eq!(
        reject_code(Mind::open_authenticated(&store, bare, created.id.as_str(), &repos).await),
        SpokeRejectCode::NotAuthorized
    );
    let outsider = serde_json::from_value(json!({
        "principal_id": "outsider", "extensions": {"mindcore": {"tenant": "acme"}}
    }))
    .unwrap();
    assert_eq!(
        reject_code(Mind::open_authenticated(&store, outsider, created.id.as_str(), &repos).await),
        SpokeRejectCode::NotFound
    );
}

#[tokio::test]
async fn a_foreign_mind_refuses_the_registry_not_found() {
    let (_dir, store) = fixture().await;
    let created = ok(minds::create(&store, &request(OWNER)).await);

    let outsider = CallerId::new("caller_else");
    assert_eq!(
        reject_code(Mind::open(&store, &outsider, &created.id).await),
        SpokeRejectCode::NotFound,
        "a Mind the caller cannot see answers the registry's own refusal"
    );

    let owner = CallerId::new(OWNER);
    let never = MindId::new("spc_never_created");
    assert_eq!(
        reject_code(Mind::open(&store, &owner, &never).await),
        SpokeRejectCode::NotFound
    );
}

#[tokio::test]
async fn a_frozen_mind_opens_with_no_status_acted_on() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);

    freeze_space(&store, created.id.as_str()).await;

    let handle = ok(Mind::open(&store, &owner, &created.id).await);
    assert_eq!(
        handle.row().status,
        mindcore_runtime::minds::MindStatus::Frozen,
        "the row carries the frozen status and open still answers the handle"
    );
    assert_eq!(handle.carrier_entry_id(), created.carrier_entry_id);
}

const SUBJECT: &str = "subj_wren";

fn capture(key: &str, text: &str) -> Capture<'static> {
    Capture {
        subject: SUBJECT,
        context: None,
        content: Box::leak(Box::new(json!({ "text": text }))),
        occurred_at: None,
        kind_hint: None,
        idempotency_key: Box::leak(key.to_string().into_boxed_str()),
        extensions: Some(Box::leak(Box::new(json!({
            "mindcore": {
                "source_id": format!("docs/{key}"),
                "quote_span": { "start": 0, "end": text.len() },
            }
        })))),
    }
}

fn recall_all() -> (Recall<'static>, Value) {
    let selection = Box::leak(Box::new(json!({ "mode": "subject_all" })));
    (
        Recall {
            subject: SUBJECT,
            selection,
            max_items: 10,
            max_bytes: None,
            query: None,
            cursor: None,
        },
        selection.clone(),
    )
}

fn promote() -> spoke_schemas::memory_candidates_review_request::Decision {
    serde_json::from_value(json!({ "action": "promote" })).expect("promote decision")
}

fn value_of<T: serde::Serialize>(response: &T) -> Value {
    serde_json::to_value(response).expect("response serializes")
}

fn retry_class(reject: &SpokeReject) -> &str {
    reject
        .details
        .as_ref()
        .and_then(|details| details.get("retry_class"))
        .and_then(Value::as_str)
        .expect("a retry class")
}

fn reject_of<T>(result: SpokeResult<T>) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

/// Capture one candidate through the handle and answer its id.
async fn capture_candidate(handle: &Mind, key: &str, text: &str) -> String {
    let response = ok(handle.capture(&capture(key, text)).await);
    let body = value_of(&response);
    assert_eq!(
        body["status"], "committed",
        "the capture commits its receipt"
    );
    body["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_string()
}

/// Register the test subject on the Mind's space, as the embedding host does before capture.
async fn ensure_subject(store: &MindStore, space_id: &str) {
    let adapter = mindcore_runtime::spoke::MemoryAdapter::new(false);
    let caller: spoke_schemas::Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": {},
    }))
    .expect("principal");
    let mut lease = store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin the subject write");
    let stage = adapter
        .ensure_subject(
            &mut tx,
            &caller,
            json!({ "space_id": space_id, "subject_id": SUBJECT }),
        )
        .await;
    assert!(stage.is_ok(), "the subject registers: {stage:?}");
    tx.commit().await.expect("commit the subject");
    drop(lease);
}

async fn count_records(connection: &ConnectionHandle) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memory_records")
        .fetch_one(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("count record rows")
}

async fn count_intents(connection: &ConnectionHandle) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memory_journal")
        .fetch_one(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("count intent rows")
}

async fn intent_states(connection: &ConnectionHandle) -> Vec<String> {
    sqlx::query_scalar::<_, String>("SELECT state FROM memory_journal")
        .fetch_all(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("intent states")
}

#[tokio::test]
async fn capture_review_then_recall_returns_the_record_for_the_named_subject() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));

    let candidate_id = capture_candidate(&handle, "cap-facade-recall", "the gate is shut").await;
    let reviewed = ok(handle
        .review(&candidate_id, &promote(), "rev-facade-recall")
        .await);
    let receipt = value_of(&reviewed);
    assert_eq!(
        receipt["status"], "committed",
        "review answers a settled receipt"
    );
    let record_id = receipt["result"]["record_ids"][0]
        .as_str()
        .expect("a retained record id")
        .to_string();

    let (recall, _) = recall_all();
    let page = value_of(&ok(handle.recall(&recall).await));
    let records = page["records"].as_array().expect("a records page");
    assert!(
        records
            .iter()
            .any(|record| record["record_id"] == record_id),
        "recall after capture and review returns the record: {page}"
    );

    let other = Recall {
        subject: "subj_someone_else",
        ..recall_all().0
    };
    let other_page = value_of(&ok(handle.recall(&other).await));
    assert_eq!(
        other_page["records"].as_array().expect("records").len(),
        0,
        "nothing leaks onto another subject"
    );
    let subject: String =
        sqlx::query_scalar("SELECT subject_id FROM memory_records WHERE record_id = ?")
            .bind(&record_id)
            .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
            .await
            .expect("the record's subject row");
    assert_eq!(subject, SUBJECT);

    let published = dir.path().join("records").join(format!("{record_id}.md"));
    assert!(
        published.exists(),
        "the record projection was published under the journal root"
    );
}

#[tokio::test]
async fn a_recall_with_only_max_items_and_no_other_budget_fields_is_a_valid_wire_request() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    for (cap_key, rev_key, text) in [
        ("cap-min-budget", "rev-min-budget-one", "a plain note"),
        ("cap-min-budget-two", "rev-min-budget-two", "a second note"),
    ] {
        let candidate = capture_candidate(&handle, cap_key, text).await;
        let reviewed = ok(handle.review(&candidate, &promote(), rev_key).await);
        assert_eq!(
            value_of(&reviewed)["result"]["record_ids"]
                .as_array()
                .expect("record ids")
                .len(),
            1,
            "each promoted candidate seeds one live record"
        );
    }

    let (minimal, _) = recall_all();
    let page = value_of(&ok(handle.recall(&minimal).await));
    let records = page["records"].as_array().expect("a records page");
    assert_eq!(records.len(), 2, "both promoted records are recalled");

    let bounded = Recall {
        max_items: 1,
        ..recall_all().0
    };
    let page = value_of(&ok(handle.recall(&bounded).await));
    let records = page["records"].as_array().expect("a records page");
    assert_eq!(records.len(), 1, "max_items bounds the page to one record");
    let cursor = page["next_cursor"]
        .as_str()
        .expect("the bounded page carries a resumable cursor");
    let continued = Recall {
        cursor: Some(cursor),
        ..bounded
    };
    let next = value_of(&ok(handle.recall(&continued).await));
    let next_records = next["records"].as_array().expect("a records page");
    assert_eq!(next_records.len(), 1, "the cursor resumes the other record");
    assert_ne!(
        records[0]["record_id"], next_records[0]["record_id"],
        "the cursor page returns the remaining record"
    );
}

#[tokio::test]
async fn a_refused_publication_leaves_nothing_staged_and_the_same_key_then_settles() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let candidate_id = {
        let handle = ok(Mind::open(&store, &owner, &created.id).await)
            .with_journal_publisher(journal_dir(dir.path()));
        capture_candidate(&handle, "cap-refused-publish", "a note to refuse").await
    };

    let refused = SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: "the medium is full".to_string(),
        details: Some(serde_json::Map::from_iter([(
            "retry_class".to_string(),
            Value::String("retryable".to_string()),
        )])),
    };
    let expected = refused.clone();
    let failing = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(move |_| Err(SpiError::Settlement(expected.clone())));
    let reject = reject_of(
        failing
            .review(&candidate_id, &promote(), "rev-refused-publish")
            .await,
    );
    assert_eq!(
        reject, refused,
        "the publisher's Settlement refusal travels unchanged"
    );

    assert_eq!(count_records(&store.connection()).await, 0, "no record row");
    assert_eq!(count_intents(&store.connection()).await, 0, "no intent");
    let status: String =
        sqlx::query_scalar("SELECT status FROM memory_candidates WHERE candidate_id = ?")
            .bind(&candidate_id)
            .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
            .await
            .expect("the candidate row");
    assert_eq!(status, "pending", "the candidate stays pending");

    let io_failing = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(move |_| Err(SpiError::EmbeddingFailed("disk gone".to_string())));
    let reject = reject_of(
        io_failing
            .review(&candidate_id, &promote(), "rev-refused-publish")
            .await,
    );
    assert_eq!(reject.code, SpokeRejectCode::InternalError);
    assert_eq!(retry_class(&reject), "retryable");
    assert_eq!(
        count_records(&store.connection()).await,
        0,
        "still no record row"
    );
    assert_eq!(
        count_intents(&store.connection()).await,
        0,
        "still no intent"
    );

    let working = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    let reviewed = ok(working
        .review(&candidate_id, &promote(), "rev-refused-publish")
        .await);
    assert_eq!(
        value_of(&reviewed)["status"],
        "committed",
        "the same key settles after the refused publication"
    );
    assert_eq!(
        count_records(&store.connection()).await,
        1,
        "one record row"
    );

    let candidate_revision: i64 =
        sqlx::query_scalar("SELECT revision FROM memory_candidates WHERE candidate_id = ?")
            .bind(&candidate_id)
            .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
            .await
            .expect("the consumed candidate row");
    assert_eq!(
        candidate_revision, 2,
        "consumption moved the stored revision"
    );
    let replayed = ok(working
        .review(&candidate_id, &promote(), "rev-refused-publish")
        .await);
    assert_eq!(
        value_of(&replayed),
        value_of(&reviewed),
        "an identical review replays the recorded receipt"
    );
    assert_eq!(
        count_records(&store.connection()).await,
        1,
        "a replay writes no second record"
    );
    assert_eq!(
        count_intents(&store.connection()).await,
        1,
        "a replay stages no second intent"
    );

    let different =
        serde_json::from_value::<Decision>(json!({ "action": "drop" })).expect("drop decision");
    let conflict = reject_of(
        working
            .review(&candidate_id, &different, "rev-refused-publish")
            .await,
    );
    assert_eq!(
        conflict.code,
        SpokeRejectCode::IdempotencyConflict,
        "a different payload under one key is refused"
    );
}

/// Q01-AC3 under R1's refusal fidelity: a journal publication whose worker does not finish never
/// ran its staging, so fresh versus retained is unknowable. The answer is uncertainty carrying the
/// publication's join message and the host's own `blocking_join_failed`/`retryable` details, and it
/// commits nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_journal_worker_answers_the_frozen_refusal() {
    let (dir, store) = fixture().await;
    let store = store.with_host_services(mindcore_spi::HostServices::new(
        Arc::new(TokioTimer),
        Arc::new(FailingWorker),
    ));
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let candidate_id = {
        let handle = ok(Mind::open(&store, &owner, &created.id).await)
            .with_journal_publisher(journal_dir(dir.path()));
        capture_candidate(&handle, "cap-join-publish", "the gate is shut").await
    };

    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    let reject = reject_of(
        handle
            .review(&candidate_id, &promote(), "rev-join-publish")
            .await,
    );
    assert_eq!(reject.code, SpokeRejectCode::OutcomeUncertain);
    assert!(
        reject
            .message
            .contains("the publication task failed to join"),
        "the refusal names the join: {}",
        reject.message
    );
    let details = reject.details.expect("the frozen details");
    assert_eq!(
        details.get("kind").and_then(|value| value.as_str()),
        Some("blocking_join_failed")
    );
    assert_eq!(
        details.get("retry_class").and_then(|value| value.as_str()),
        Some("retryable")
    );
    assert_eq!(
        count_records(&store.connection()).await,
        0,
        "a failed publication commits nothing"
    );
}

/// Q01-AC2: the journal publication is finite blocking work, so the handle's worker owns it and
/// the task that awaits the settlement never runs the publisher itself. The receipt it answers is
/// the same one an inline composition answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_journal_publication_runs_on_the_host_worker() {
    let (dir, store) = fixture().await;
    let store = store.with_host_services(mindcore_spi::HostServices::new(
        Arc::new(TokioTimer),
        Arc::new(BlockingWorker),
    ));
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let candidate_id = {
        let handle = ok(Mind::open(&store, &owner, &created.id).await)
            .with_journal_publisher(journal_dir(dir.path()));
        capture_candidate(&handle, "cap-worker-publish", "the gate is shut").await
    };

    let journal = journal_dir(dir.path());
    let published_on = Arc::new(std::sync::Mutex::new(None));
    let record = Arc::clone(&published_on);
    let awaiting = std::thread::current().id();
    let handle =
        ok(Mind::open(&store, &owner, &created.id).await).with_journal_publisher(move |targets| {
            *record.lock().expect("publication record") = Some(std::thread::current().id());
            journal(targets)
        });
    let reviewed = ok(handle
        .review(&candidate_id, &promote(), "rev-worker-publish")
        .await);
    assert_eq!(
        value_of(&reviewed)["status"],
        "committed",
        "the composed worker answers the same receipt an inline composition does"
    );
    assert_eq!(
        count_records(&store.connection()).await,
        1,
        "one record row"
    );
    let ran_on = published_on
        .lock()
        .expect("publication record")
        .expect("the publisher ran");
    assert_ne!(
        ran_on, awaiting,
        "the publication runs on the host's worker, not on the task that awaits it"
    );
}

/// Q01-AC24: the served promote path — the workflow binding the served face drives, staging then
/// publishing — runs its journal publication on the host's worker, after the staging commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_served_promote_publication_runs_on_the_host_worker() {
    use mindcore_runtime::spoke::MemoryWorkflowBinding;
    use mindcore_spi::WorkflowBinding;
    use spoke_schemas::Principal;

    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let candidate_id = {
        let handle = ok(Mind::open(&store, &owner, &created.id).await)
            .with_journal_publisher(journal_dir(dir.path()));
        capture_candidate(&handle, "cap-served-promote", "the gate is shut").await
    };

    let published_on = Arc::new(std::sync::Mutex::new(None));
    let record = Arc::clone(&published_on);
    let awaiting = std::thread::current().id();
    let journal_root = dir.path().to_path_buf();
    let services = mindcore_spi::HostServices::new(Arc::new(TokioTimer), Arc::new(BlockingWorker));
    let binding = MemoryWorkflowBinding::new(store.connection(), false)
        .with_publisher(move |targets| {
            *record.lock().expect("publication record") = Some(std::thread::current().id());
            journal_dir(&journal_root)(targets)
        })
        .with_host_services(services);
    let principal: Principal =
        serde_json::from_value(json!({ "principal_id": OWNER, "extensions": {} }))
            .expect("a principal");
    let reviewed = binding
        .review_candidate(
            &principal,
            &serde_json::from_value(json!({
                "space_id": created.id.as_str(),
                "candidate_id": candidate_id,
                "expected_revision": 1,
                "decision": {"action": "promote"},
                "idempotency_key": "rev-served-promote",
            }))
            .expect("a review request"),
            &[],
        )
        .await;
    assert!(reviewed.is_ok(), "the served promote settles: {reviewed:?}");
    let ran_on = published_on
        .lock()
        .expect("publication record")
        .expect("the publisher ran");
    assert_ne!(
        ran_on, awaiting,
        "the served promote's journal publication runs on the host's worker"
    );
}

/// Q01-AC24/AC14: a served promote whose publication worker does not finish answers
/// `OutcomeUncertain` with the retained-receipt message and the exact join details, after its
/// staging committed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_served_promote_join_failure_is_uncertain_after_staging() {
    use mindcore_runtime::spoke::MemoryWorkflowBinding;
    use mindcore_spi::WorkflowBinding;
    use spoke_schemas::Principal;

    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let candidate_id = {
        let handle = ok(Mind::open(&store, &owner, &created.id).await)
            .with_journal_publisher(journal_dir(dir.path()));
        capture_candidate(&handle, "cap-served-join", "the gate is shut").await
    };

    let refuse = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let services = mindcore_spi::HostServices::new(
        Arc::new(TokioTimer),
        Arc::new(SwitchWorker {
            refuse: Arc::clone(&refuse),
        }),
    );
    let journal_root = dir.path().to_path_buf();
    let binding = MemoryWorkflowBinding::new(store.connection(), false)
        .with_publisher(move |targets| journal_dir(&journal_root)(targets))
        .with_host_services(services);
    let principal: Principal =
        serde_json::from_value(json!({ "principal_id": OWNER, "extensions": {} }))
            .expect("a principal");
    let reviewed = binding
        .review_candidate(
            &principal,
            &serde_json::from_value(json!({
                "space_id": created.id.as_str(),
                "candidate_id": candidate_id,
                "expected_revision": 1,
                "decision": {"action": "promote"},
                "idempotency_key": "rev-served-join",
            }))
            .expect("a review request"),
            &[],
        )
        .await;
    let SpiError::Settlement(reject) = reviewed.expect_err("the worker refuses") else {
        panic!("a failed publication is a settlement refusal");
    };
    assert_eq!(
        reject.code,
        SpokeRejectCode::OutcomeUncertain,
        "durable staging answers an uncertain outcome: {reject:?}"
    );
    assert!(
        reject.message.contains("staged"),
        "the message names the staged receipts: {reject:?}"
    );
    let details = reject.details.expect("the join details");
    assert_eq!(
        details.get("kind").and_then(|value| value.as_str()),
        Some("blocking_join_failed")
    );
    assert_eq!(
        details.get("retry_class").and_then(|value| value.as_str()),
        Some("retryable")
    );
    assert!(
        count_intents(&store.connection()).await > 0,
        "the promote's staging is durable despite the failed publication"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_settle_answers_outcome_uncertain_and_leaves_the_intent_pending() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let connection = store.connection();
    let journal_root = dir.path().to_path_buf();
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(&journal_root));
    let candidate_id = capture_candidate(
        &handle,
        "cap-refused-settle",
        "a note whose settlement fails",
    )
    .await;

    let interference_connection = connection.clone();
    let handle =
        ok(Mind::open(&store, &owner, &created.id).await).with_journal_publisher(move |targets| {
            journal_dir(&journal_root)(targets)?;
            let interference_connection = interference_connection.clone();
            let (registered, is_registered) = mpsc::channel::<()>();
            tokio::spawn(async move {
                let acquire = interference_connection.acquire();
                tokio::pin!(acquire);
                std::future::poll_fn(|cx| {
                    let polled = std::future::Future::poll(acquire.as_mut(), cx);
                    assert!(
                        polled.is_pending(),
                        "the one connection is still checked out"
                    );
                    std::task::Poll::Ready(())
                })
                .await;
                registered.send(()).expect("signal the registration");
                let mut connection = acquire.await.expect("the one connection");
                sqlx::query("UPDATE memory_journal SET state = 'deferred'")
                    .execute(&mut *connection)
                    .await
                    .expect("move the intent out of pending");
            });
            is_registered
                .recv()
                .expect("the interference task registered its acquisition");
            Ok(())
        });

    let reject = reject_of(
        handle
            .review(&candidate_id, &promote(), "rev-refused-settle")
            .await,
    );
    assert_eq!(
        reject.code,
        SpokeRejectCode::OutcomeUncertain,
        "a refused settle answers OUTCOME_UNCERTAIN: {reject:?}"
    );
    assert_eq!(retry_class(&reject), "uncertain");
    assert_eq!(
        intent_states(&connection).await,
        vec!["deferred".to_string()],
        "the intent is left unsettled, never silently applied"
    );
    assert_eq!(
        count_records(&connection).await,
        1,
        "the staged record is durable"
    );
}

/// The `OUTCOME_UNCERTAIN` recovery contract: a failure after the staging commit answers the
/// uncertain outcome once, and a same-key repeat continues through the fold — publish, then
/// settle — instead of answering the uncertain outcome again. The repeat settles the intent,
/// the record stays exactly the one the first attempt staged, and the receipt answers
/// committed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeat_after_outcome_uncertain_continues_the_fold_and_settles() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let connection = store.connection();
    let journal_root = dir.path().to_path_buf();
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(&journal_root));
    let candidate_id = capture_candidate(
        &handle,
        "cap-uncertain-recovery",
        "a note whose first settlement fails",
    )
    .await;

    let interference_connection = connection.clone();
    let blocking =
        ok(Mind::open(&store, &owner, &created.id).await).with_journal_publisher(move |targets| {
            journal_dir(&journal_root)(targets)?;
            let interference_connection = interference_connection.clone();
            let (registered, is_registered) = mpsc::channel::<()>();
            tokio::spawn(async move {
                let acquire = interference_connection.acquire();
                tokio::pin!(acquire);
                std::future::poll_fn(|cx| {
                    let polled = std::future::Future::poll(acquire.as_mut(), cx);
                    assert!(
                        polled.is_pending(),
                        "the one connection is still checked out"
                    );
                    std::task::Poll::Ready(())
                })
                .await;
                registered.send(()).expect("signal the registration");
                let mut connection = acquire.await.expect("the one connection");
                sqlx::query("UPDATE memory_journal SET state = 'deferred'")
                    .execute(&mut *connection)
                    .await
                    .expect("move the intent out of pending");
            });
            is_registered
                .recv()
                .expect("the interference task registered its acquisition");
            Ok(())
        });

    let first = reject_of(
        blocking
            .review(&candidate_id, &promote(), "rev-uncertain-recovery")
            .await,
    );
    assert_eq!(
        first.code,
        SpokeRejectCode::OutcomeUncertain,
        "the refused settle answers OUTCOME_UNCERTAIN"
    );

    sqlx::query("UPDATE memory_journal SET state = 'pending'")
        .execute(&mut *store.connection().acquire().await.expect("conn"))
        .await
        .expect("restore the intent to pending");
    let working = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    let recovered = ok(working
        .review(&candidate_id, &promote(), "rev-uncertain-recovery")
        .await);
    assert_eq!(
        value_of(&recovered)["status"],
        "committed",
        "the same-key repeat continues the fold and settles"
    );
    assert_eq!(
        count_records(&connection).await,
        1,
        "the record is exactly the one the first attempt staged"
    );
    assert_eq!(
        intent_states(&connection).await,
        vec!["applied".to_string()],
        "the intent is settled, never re-staged"
    );

    let replayed = ok(working
        .review(&candidate_id, &promote(), "rev-uncertain-recovery")
        .await);
    assert_eq!(
        value_of(&replayed),
        value_of(&recovered),
        "a settled key replays the committed receipt"
    );
}

/// The plan's step 1 is a real read of the candidate: a pending candidate imported at a
/// non-1 revision stages at that revision, and its settled same-key replay still reaches the
/// recorded receipt. A constant `expected_revision` would refuse the first call with
/// `RevisionConflict`.
#[tokio::test]
async fn a_pending_candidate_at_a_non_one_revision_reviews_and_replays() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    let candidate_id =
        capture_candidate(&handle, "cap-imported-revision", "imported at five").await;

    sqlx::query("UPDATE memory_candidates SET revision = 5 WHERE candidate_id = ?")
        .bind(&candidate_id)
        .execute(&mut *store.connection().acquire().await.expect("conn"))
        .await
        .expect("raise the pending candidate revision");

    let reviewed = ok(handle
        .review(&candidate_id, &promote(), "rev-imported-revision")
        .await);
    let receipt = value_of(&reviewed);
    assert_eq!(
        receipt["status"], "committed",
        "revision 5 stages and settles"
    );
    let stored: i64 =
        sqlx::query_scalar("SELECT revision FROM memory_candidates WHERE candidate_id = ?")
            .bind(&candidate_id)
            .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
            .await
            .expect("the consumed candidate row");
    assert_eq!(stored, 6, "consumption bumped the imported revision");

    let replayed = ok(handle
        .review(&candidate_id, &promote(), "rev-imported-revision")
        .await);
    assert_eq!(
        value_of(&replayed),
        receipt,
        "the same key replays the recorded receipt after a non-1 revision"
    );
    let different =
        serde_json::from_value::<Decision>(json!({ "action": "drop" })).expect("drop decision");
    let conflict = reject_of(
        handle
            .review(&candidate_id, &different, "rev-imported-revision")
            .await,
    );
    assert_eq!(
        conflict.code,
        SpokeRejectCode::IdempotencyConflict,
        "a different decision under one key still refuses"
    );
}

/// The root is the host's: the publisher never creates it. A missing root is refused with the
/// requirement named, and nothing is created anywhere.
#[tokio::test]
async fn the_public_publisher_refuses_a_root_that_does_not_exist() {
    let dir = TempDir::new().expect("temporary directory");
    let root = dir.path().join("nested/publish/root");
    assert!(!root.exists(), "the root starts absent");
    let publisher = mindcore_runtime::journal_dir(&root);
    let published = publisher(&[json!({
        "path": "records/rec_nested.md",
        "content": "exact published bytes",
    })]);
    let error = published.expect_err("a missing root is refused");
    let message = format!("{error:?}");
    assert!(
        message.contains("does not exist"),
        "the refusal names the missing root requirement: {message}"
    );
    assert!(
        !dir.path().join("nested").exists(),
        "the publisher created nothing"
    );
}

/// A root the host created receives a nested subtree beneath it: the publisher creates the
/// directories between the root and the target and lands the exact bytes at the target's own
/// path.
#[tokio::test]
async fn the_public_publisher_publishes_a_nested_subtree_under_an_existing_root() {
    let dir = TempDir::new().expect("temporary directory");
    let root = dir.path().join("journal");
    std::fs::create_dir_all(&root).expect("the host creates the root");
    let publisher = mindcore_runtime::journal_dir(&root);
    publisher(&[json!({
        "path": "deeply/nested/records/rec_nested.md",
        "content": "exact published bytes",
    })])
    .expect("publish beneath an existing root");
    assert_eq!(
        std::fs::read_to_string(
            root.join("deeply")
                .join("nested")
                .join("records")
                .join("rec_nested.md")
        )
        .expect("the published target"),
        "exact published bytes"
    );
}

/// The publisher's compare-and-swap: a target naming a `prior` digest it does not find at the
/// path is refused, and the file already there keeps its bytes. Without it a stale recovery
/// would republish pre-deletion bytes over a tombstone.
#[tokio::test]
async fn the_public_publisher_refuses_to_replace_bytes_that_moved_past_its_prior_digest() {
    let dir = TempDir::new().expect("temporary directory");
    let root = dir.path().join("journal");
    std::fs::create_dir_all(&root).expect("the host creates the root");
    let publisher = mindcore_runtime::journal_dir(&root);
    let path = "records/rec_target.md";
    let target = root.join(path);
    std::fs::create_dir_all(target.parent().expect("a parent")).expect("the target directory");
    std::fs::write(&target, "the tombstoned projection").expect("the current projection");
    let stale_prior = mindcore_runtime::spoke::content_digest("a superseded correction")
        .expect("the prior projection digests");

    let refused = publisher(&[json!({
        "path": path,
        "content": "pre-deletion bytes",
        "prior": stale_prior,
    })]);
    let message = format!("{refused:?}");
    assert!(
        message.contains("refusing to replace newer bytes"),
        "the prior mismatch is refused: {message}"
    );
    assert_eq!(
        std::fs::read_to_string(&target).expect("the retained projection"),
        "the tombstoned projection",
        "the refusal left the newer bytes in place"
    );
    assert!(
        !std::fs::read_dir(target.parent().expect("a parent"))
            .expect("the target directory")
            .any(|entry| entry
                .expect("a dir entry")
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")),
        "no temporary file survived the refusal"
    );

    // A required prior under an absent target is a refusal too, not a fresh write.
    let absent = publisher(&[json!({
        "path": "records/rec_absent.md",
        "content": "older bytes",
        "prior": stale_prior,
    })]);
    assert!(
        format!("{absent:?}").contains("is absent"),
        "a missing target under a required prior is refused: {absent:?}"
    );
    assert!(
        !root.join("records/rec_absent.md").exists(),
        "nothing was created"
    );

    // The matching prior swaps the file, and a repeat of the same target (its bytes already
    // landed) republishes idempotently for a retained retry.
    let current = std::fs::read_to_string(&target).expect("the current projection");
    let matching = mindcore_runtime::spoke::content_digest(&current).expect("the current digest");
    publisher(&[json!({
        "path": path,
        "content": "a newer projection",
        "prior": matching,
    })])
    .expect("a matching prior replaces the projection");
    assert_eq!(
        std::fs::read_to_string(&target).expect("the replaced projection"),
        "a newer projection"
    );
    publisher(&[json!({
        "path": path,
        "content": "a newer projection",
        "prior": matching,
    })])
    .expect("a retained retry of bytes that already landed is not a stale overwrite");
}

/// A `prior`-bearing target whose final component is a symlink is refused before the read: the
/// referent outside the root is never digested, its existence cannot decide the swap, and neither
/// the referent nor the link is written through.
#[tokio::test]
async fn the_public_publisher_refuses_a_prior_bearing_target_symlink() {
    let dir = TempDir::new().expect("temporary directory");
    let root = dir.path().join("journal");
    std::fs::create_dir_all(root.join("records")).expect("the host creates the root");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).expect("create the escape destination");
    let victim = outside.join("victim.md");
    std::fs::write(&victim, "bytes outside the journal root").expect("the outside referent");
    let publisher = mindcore_runtime::journal_dir(&root);
    let path = "records/rec_escape.md";
    let link = root.join(path);
    std::os::unix::fs::symlink(&victim, &link).expect("swap in the target symlink");
    let prior = mindcore_runtime::spoke::content_digest("bytes outside the journal root")
        .expect("the referent digests");

    // The prior matches the referent exactly, so only the symlink itself can refuse the read.
    let refused = publisher(&[json!({
        "path": path,
        "content": "publication bytes",
        "prior": prior,
    })]);
    assert!(
        format!("{refused:?}").contains("is not a regular file"),
        "a prior-bearing target symlink is refused: {refused:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&victim).expect("the untouched referent"),
        "bytes outside the journal root",
        "the referent outside the root was never replaced"
    );
    assert!(
        std::fs::symlink_metadata(&link)
            .expect("the target entry")
            .file_type()
            .is_symlink(),
        "the refusal left the target entry as the symlink it was"
    );
}

/// One plain entry the test writes; the store assigns and checks the revision.
fn entry(entry_id: &str, name: &str) -> KnowledgeEntry {
    KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody::default(),
        canonical_name: KnowledgeEntryCanonicalName::try_from(name.to_string())
            .expect("a valid canonical name"),
        created_at: None,
        disclosure: None,
        entry_id: entry_id.to_string(),
        entry_type: "character".to_string(),
        extensions: std::collections::HashMap::new(),
        modules: std::collections::HashMap::new(),
        owner: None,
        revision: Some(1),
        // SAFETY: the wire baseline is one; see .agents/specs/architecture/mind-model.md
        schema_version: unsafe { std::num::NonZeroU64::new_unchecked(1) },
        source_anchor: Some(
            serde_json::from_value(json!({
                "schema_version": 1,
                "source_id": format!("docs/{entry_id}"),
                "extensions": {"mindcore": {}},
            }))
            .expect("a valid Fact source anchor"),
        ),
        status: "confirmed".to_string(),
        updated_at: None,
    }
}

/// One extra live grant row for `principal` in the Mind's space, carrying only
/// `capabilities` — the limited callers of the refusal tests.
async fn grant(store: &MindStore, space_id: &str, principal: &str, capabilities: &[&str]) {
    let row = MemoryGrantRow {
        grant_id: mint("grt"),
        space_id: SpaceId::new(space_id),
        subject_id: None,
        principal_id: CallerId::new(principal),
        capabilities: capabilities
            .iter()
            .map(|capability| capability.to_string())
            .collect(),
        context_ids: Vec::new(),
        shared_access: false,
        expires_at: None,
        revoked_at: None,
        revision: Number::from(1),
        created_at: Utc::now().to_rfc3339(),
        extensions: Map::new(),
    };
    let mut lease = store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin the grant write");
    SqliteMemoryRepository
        .insert_grant(&mut tx, &row)
        .await
        .expect("insert the grant");
    tx.commit().await.expect("commit the grant");
    drop(lease);
}

#[tokio::test]
async fn knowledge_write_then_read_by_revision_answers_the_stored_entry() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    let written = ok(handle
        .knowledge_put(entry("ke_fact", "fact one"), None, "kp-create")
        .await);
    assert_eq!(
        written.entry.revision,
        Some(1),
        "the create assigns revision 1"
    );
    assert!(!written.replayed, "a fresh key writes");

    let current = ok(handle.knowledge_get("ke_fact", None).await);
    assert_eq!(current.entry_id, "ke_fact");
    assert_eq!(current.revision, Some(1));

    let at_revision = ok(handle.knowledge_get("ke_fact", Some(1)).await);
    assert_eq!(
        at_revision.entry_id, "ke_fact",
        "the revision read answers the stored entry"
    );
    assert_eq!(at_revision.revision, Some(1));

    let listed = ok(handle.knowledge_list().await);
    assert!(
        listed.iter().any(|entry| entry.entry_id == "ke_fact"),
        "the list carries the written entry beside the carrier"
    );
    assert!(
        listed
            .iter()
            .any(|entry| entry.entry_id == created.carrier_entry_id),
        "the list reads the Mind's own collection, carrier included"
    );
}

#[tokio::test]
async fn a_stale_revision_refuses_stored_revision_stale() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    ok(handle
        .knowledge_put(entry("ke_fact", "fact one"), None, "kp-first")
        .await);
    ok(handle
        .knowledge_put(entry("ke_fact", "fact two"), Some(1), "kp-second")
        .await);

    assert_eq!(
        reject_code(
            handle
                .knowledge_put(entry("ke_fact", "fact three"), Some(1), "kp-stale")
                .await
        ),
        SpokeRejectCode::StoredRevisionStale,
        "a put against a moved revision refuses the store's own stale refusal"
    );
    let current = ok(handle.knowledge_get("ke_fact", None).await);
    assert_eq!(current.revision, Some(2), "the refused write never landed");
}

#[tokio::test]
async fn a_caller_without_knowledge_write_is_refused_and_the_row_is_untouched() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let owner_handle = ok(Mind::open(&store, &owner, &created.id).await);
    ok(owner_handle
        .knowledge_put(entry("ke_fact", "fact one"), None, "kp-owner")
        .await);

    let reader = CallerId::new("caller_reader");
    grant(
        &store,
        created.id.as_str(),
        "caller_reader",
        &["knowledge_read"],
    )
    .await;
    let reader_handle = ok(Mind::open(&store, &reader, &created.id).await);

    let refuse = reject_of(
        reader_handle
            .knowledge_put(entry("ke_fact", "defaced"), Some(1), "kp-reader")
            .await,
    );
    assert_eq!(
        refuse.code,
        SpokeRejectCode::NotAuthorized,
        "a caller without knowledge_write is refused"
    );

    let after = ok(owner_handle.knowledge_get("ke_fact", None).await);
    assert_eq!(after.revision, Some(1), "the row is untouched");
    assert_eq!(
        after.canonical_name.as_str(),
        "fact one",
        "the payload the refused caller targeted is unchanged"
    );
}

#[tokio::test]
async fn a_caller_without_knowledge_read_reads_nothing() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let owner_handle = ok(Mind::open(&store, &owner, &created.id).await);
    ok(owner_handle
        .knowledge_put(entry("ke_fact", "fact one"), None, "kp-owner")
        .await);

    let writer = CallerId::new("caller_writer");
    grant(
        &store,
        created.id.as_str(),
        "caller_writer",
        &["knowledge_write"],
    )
    .await;
    let writer_handle = ok(Mind::open(&store, &writer, &created.id).await);

    assert_eq!(
        reject_code(writer_handle.knowledge_get("ke_fact", None).await),
        SpokeRejectCode::NotAuthorized,
        "a caller without knowledge_read reads no entry"
    );
    assert_eq!(
        reject_code(writer_handle.knowledge_list().await),
        SpokeRejectCode::NotAuthorized,
        "a caller without knowledge_read reads no list"
    );
}

/// The reason member a refusal carries, when it names one.
fn reason(reject: &SpokeReject) -> Option<&str> {
    reject
        .details
        .as_ref()
        .and_then(|details| details.get("reason"))
        .and_then(Value::as_str)
}

/// A repeated key replays the stored entry and the original receipt: one row, one revision, one
/// receipt, and the second answer is marked `replayed`.
#[tokio::test]
async fn a_repeated_knowledge_key_replays_the_entry_and_its_receipt() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    let first = ok(handle
        .knowledge_put(entry("ke_fact", "fact one"), None, "kp-replay")
        .await);
    assert!(!first.replayed, "a fresh key writes");
    let replay = ok(handle
        .knowledge_put(entry("ke_fact", "fact one"), None, "kp-replay")
        .await);
    assert!(replay.replayed, "the repeated key replays");
    assert_eq!(
        replay.entry.revision, first.entry.revision,
        "the replay answers the original revision"
    );
    assert_eq!(
        replay.receipt.receipt_id, first.receipt.receipt_id,
        "one receipt answers both calls"
    );
    assert_eq!(
        replay.receipt.request_digest, first.receipt.request_digest,
        "the replay binds the same request digest"
    );

    let current = ok(handle.knowledge_get("ke_fact", None).await);
    assert_eq!(current.revision, Some(1), "the replay wrote no revision");
    let receipts: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_receipts WHERE space_id = ? AND op = 'knowledge.put'",
    )
    .bind(created.id.as_str())
    .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("count the receipts");
    assert_eq!(receipts, 1, "one receipt is filed under the key");
}

/// The same key carrying a different request is a conflict, and it writes nothing.
#[tokio::test]
async fn a_changed_request_under_the_same_key_refuses_idempotency_conflict() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    ok(handle
        .knowledge_put(entry("ke_fact", "fact one"), None, "kp-conflict")
        .await);
    let reject = reject_of(
        handle
            .knowledge_put(entry("ke_fact", "the changed row"), None, "kp-conflict")
            .await,
    );
    assert_eq!(reject.code, SpokeRejectCode::IdempotencyConflict);
    assert_eq!(
        reason(&reject),
        Some("REQUEST_DIGEST_MISMATCH"),
        "the conflict names the changed request digest"
    );

    let current = ok(handle.knowledge_get("ke_fact", None).await);
    assert_eq!(current.revision, Some(1), "the refused put wrote nothing");
    assert_eq!(current.canonical_name.as_str(), "fact one");
}

/// The carrier seam files its own operation and replays under its own key.
#[tokio::test]
async fn the_carrier_seam_files_its_own_operation_and_replays_under_its_key() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    let carrier = ok(handle.knowledge_get(handle.carrier_entry_id(), None).await);
    let revision = carrier.revision.expect("the carrier has a revision");
    let mut next = carrier;
    next.body.summary = Some("one carrier update".to_string());

    let first = ok(handle
        .knowledge_put_carrier(next.clone(), Some(revision), "kp-carrier-replay")
        .await);
    assert!(!first.replayed, "a fresh key writes");
    let replay = ok(handle
        .knowledge_put_carrier(next, Some(revision), "kp-carrier-replay")
        .await);
    assert!(replay.replayed, "the repeated key replays");
    assert_eq!(replay.entry.revision, Some(revision + 1));
    assert_eq!(replay.receipt.receipt_id, first.receipt.receipt_id);

    let operation: String = sqlx::query_scalar(
        "SELECT op FROM memory_receipts WHERE space_id = ? AND idempotency_key = ?",
    )
    .bind(created.id.as_str())
    .bind("kp-carrier-replay")
    .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("the carrier receipt");
    assert_eq!(operation, "knowledge.put_carrier");
}

/// The reserved document label never reaches the row writer from the exported put.
#[tokio::test]
async fn the_put_gate_refuses_the_reserved_document_label() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    let mut labelled = entry("ke_labelled", "a document by type");
    labelled.entry_type = "spec".to_string();
    let reject = reject_of(handle.knowledge_put(labelled, None, "kp-spec-type").await);
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(reason(&reject), Some("DOCUMENT_LABEL_INVALID"));

    let reject = reject_of(
        handle
            .knowledge_put(entry("spec.notes", "a document by id"), None, "kp-spec-id")
            .await,
    );
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(reason(&reject), Some("DOCUMENT_LABEL_INVALID"));

    let collection = mindcore_sqlite::minds::knowledge_collection_of(&created.id);
    let rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM knowledge_entries WHERE collection = ? \
         AND entry_id IN ('ke_labelled', 'spec.notes')",
    )
    .bind(collection)
    .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("count the rows");
    assert_eq!(rows, 0, "a refused document label writes no row");
}

/// A public put cannot introduce the reserved adoption anchor.
#[tokio::test]
async fn a_public_put_cannot_introduce_an_adoption_anchor() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    let mut adopted = entry("ke_adopted", "an adopted copy");
    adopted.source_anchor = None;
    adopted.adoption_anchor = Some(
        serde_json::from_value(json!({
            "schema_version": 1,
            "source_scope_id": "scope_shared",
            "source_entry_id": "ke_shared",
            "source_revision": 1,
            "extensions": {},
        }))
        .expect("a valid adoption anchor"),
    );
    let reject = reject_of(handle.knowledge_put(adopted, None, "kp-adopted").await);
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(reason(&reject), Some("ADOPTION_ANCHOR_RESERVED"));
}

/// An in-flight receipt is never answered as a write: the key stays uncertain until the receipt
/// settles, and then replays.
#[tokio::test]
async fn an_in_flight_receipt_keeps_the_uncertain_outcome_and_resolves_under_its_key() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    ok(handle
        .knowledge_put(entry("ke_fact", "fact one"), None, "kp-uncertain")
        .await);
    let (result, completed_at): (String, String) = sqlx::query_as(
        "SELECT result_json, completed_at FROM memory_receipts WHERE idempotency_key = ?",
    )
    .bind("kp-uncertain")
    .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("the settled receipt");
    sqlx::query(
        "UPDATE memory_receipts SET status = 'pending', result_json = NULL, completed_at = NULL \
         WHERE idempotency_key = ?",
    )
    .bind("kp-uncertain")
    .execute(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("stage the receipt");

    let in_flight = reject_of(
        handle
            .knowledge_put(entry("ke_fact", "fact one"), None, "kp-uncertain")
            .await,
    );
    assert_eq!(in_flight.code, SpokeRejectCode::OutcomeUncertain);
    assert_eq!(
        in_flight
            .details
            .as_ref()
            .and_then(|details| details.get("retry_class"))
            .and_then(Value::as_str),
        Some("uncertain"),
        "an unsettled key is resolved, never retried blind"
    );

    sqlx::query(
        "UPDATE memory_receipts SET status = 'committed', result_json = ?, completed_at = ? \
         WHERE idempotency_key = ?",
    )
    .bind(result)
    .bind(completed_at)
    .bind("kp-uncertain")
    .execute(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("settle the receipt");
    let replay = ok(handle
        .knowledge_put(entry("ke_fact", "fact one"), None, "kp-uncertain")
        .await);
    assert!(replay.replayed, "the settled receipt answers the same key");
    assert_eq!(replay.entry.revision, Some(1));
}

#[tokio::test]
async fn knowledge_supersede_and_revoke_enforce_admission_carrier_self_cas_and_receipts() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    ok(handle
        .knowledge_put(entry("ke_src", "source fact"), None, "kp-src")
        .await);
    ok(handle
        .knowledge_put(entry("ke_dst", "target fact"), None, "kp-dst")
        .await);
    ok(handle
        .knowledge_put(entry("ke_rev", "revoke fact"), None, "kp-rev")
        .await);
    ok(handle
        .knowledge_put(entry("ke_unguarded", "unguarded fact"), None, "kp-ung")
        .await);
    // Advance `ke_src` to revision 2 so stale CAS against revision 1 is exercised.
    ok(handle
        .knowledge_put(entry("ke_src", "source fact v2"), Some(1), "kp-src-v2")
        .await);

    // 1. Live `knowledge_write` admission runs before any input or row check.
    let reader = CallerId::new("caller_reader");
    grant(
        &store,
        created.id.as_str(),
        "caller_reader",
        &["knowledge_read"],
    )
    .await;
    let reader_handle = ok(Mind::open(&store, &reader, &created.id).await);
    assert_eq!(
        reject_code(
            reader_handle
                .knowledge_supersede("ke_src", 2, "ke_src", "ks-reader-self")
                .await
        ),
        SpokeRejectCode::NotAuthorized,
        "a reader without knowledge_write is refused before self-supersede checks"
    );
    assert_eq!(
        reject_code(
            reader_handle
                .knowledge_revoke("ke_missing", None, "kr-reader-missing")
                .await
        ),
        SpokeRejectCode::NotAuthorized,
        "a reader without knowledge_write is refused before row lookup"
    );

    // 2. Registered carrier cannot be superseded or revoked.
    let carrier_sup = reject_of(
        handle
            .knowledge_supersede(created.carrier_entry_id.as_str(), 1, "ke_dst", "ks-carrier")
            .await,
    );
    assert_eq!(carrier_sup.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        reason(&carrier_sup),
        Some("MIND_CARRIER_CANNOT_BE_SUPERSEDED")
    );

    let carrier_rev = reject_of(
        handle
            .knowledge_revoke(created.carrier_entry_id.as_str(), Some(1), "kr-carrier")
            .await,
    );
    assert_eq!(carrier_rev.code, SpokeRejectCode::InvalidInput);
    assert_eq!(reason(&carrier_rev), Some("MIND_CARRIER_CANNOT_BE_REVOKED"));

    // 3. Self-supersede is refused without mutating the entry.
    assert_eq!(
        reject_code(
            handle
                .knowledge_supersede("ke_src", 2, "ke_src", "ks-self")
                .await
        ),
        SpokeRejectCode::InvalidInput
    );

    // 4. CAS revision mismatch refuses `StoredRevisionStale` on both supersede and revoke.
    assert_eq!(
        reject_code(
            handle
                .knowledge_supersede("ke_src", 1, "ke_dst", "ks-stale")
                .await
        ),
        SpokeRejectCode::StoredRevisionStale
    );
    assert_eq!(
        reject_code(
            handle
                .knowledge_revoke("ke_rev", Some(99), "kr-stale")
                .await
        ),
        SpokeRejectCode::StoredRevisionStale
    );

    // 5. Fresh supersede succeeds, replays identically, and conflicts on a changed digest.
    let superseded = ok(handle
        .knowledge_supersede("ke_src", 2, "ke_dst", "ks-ok")
        .await);
    assert_eq!(superseded.entry_id, "ke_src");
    assert_eq!(superseded.revision, 3);
    assert_eq!(superseded.superseded_by.as_deref(), Some("ke_dst"));
    assert!(!superseded.replayed);

    let sup_replay = ok(handle
        .knowledge_supersede("ke_src", 2, "ke_dst", "ks-ok")
        .await);
    assert!(sup_replay.replayed);
    assert_eq!(sup_replay.entry_id, superseded.entry_id);
    assert_eq!(sup_replay.revision, superseded.revision);
    assert_eq!(sup_replay.superseded_by, superseded.superseded_by);
    assert_eq!(sup_replay.receipt.receipt_id, superseded.receipt.receipt_id);

    let sup_conflict = reject_of(
        handle
            .knowledge_supersede("ke_src", 2, "ke_rev", "ks-ok")
            .await,
    );
    assert_eq!(sup_conflict.code, SpokeRejectCode::IdempotencyConflict);
    assert_eq!(reason(&sup_conflict), Some("REQUEST_DIGEST_MISMATCH"));

    // Already-superseded entry cannot be superseded or revoked again.
    assert_eq!(
        reject_code(
            handle
                .knowledge_supersede("ke_src", 3, "ke_dst", "ks-again")
                .await
        ),
        SpokeRejectCode::InvalidInput
    );
    assert_eq!(
        reject_code(
            handle
                .knowledge_revoke("ke_src", None, "kr-after-sup")
                .await
        ),
        SpokeRejectCode::InvalidInput
    );

    // 6. Fresh guarded revoke succeeds, replays identically, and conflicts on a changed digest.
    let revoked = ok(handle.knowledge_revoke("ke_rev", Some(1), "kr-ok").await);
    assert_eq!(revoked.entry_id, "ke_rev");
    assert_eq!(revoked.revision, 2);
    assert_eq!(revoked.superseded_by, None);
    assert!(!revoked.replayed);

    let rev_replay = ok(handle.knowledge_revoke("ke_rev", Some(1), "kr-ok").await);
    assert!(rev_replay.replayed);
    assert_eq!(rev_replay.entry_id, revoked.entry_id);
    assert_eq!(rev_replay.revision, revoked.revision);
    assert_eq!(rev_replay.superseded_by, None);
    assert_eq!(rev_replay.receipt.receipt_id, revoked.receipt.receipt_id);

    let rev_conflict = reject_of(handle.knowledge_revoke("ke_rev", None, "kr-ok").await);
    assert_eq!(rev_conflict.code, SpokeRejectCode::IdempotencyConflict);
    assert_eq!(reason(&rev_conflict), Some("REQUEST_DIGEST_MISMATCH"));

    // 7. Unguarded revoke (`expected_base_revision: None`) succeeds.
    let unguarded = ok(handle
        .knowledge_revoke("ke_unguarded", None, "kr-unguarded")
        .await);
    assert_eq!(unguarded.entry_id, "ke_unguarded");
    assert_eq!(unguarded.revision, 2);
    assert_eq!(unguarded.superseded_by, None);

    // 8. Pending receipt returns `OutcomeUncertain`, then replays once settled.
    let (result, completed_at): (String, String) = sqlx::query_as(
        "SELECT result_json, completed_at FROM memory_receipts WHERE idempotency_key = ?",
    )
    .bind("kr-ok")
    .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("settled revoke receipt");
    sqlx::query(
        "UPDATE memory_receipts SET status = 'pending', result_json = NULL, completed_at = NULL \
         WHERE idempotency_key = ?",
    )
    .bind("kr-ok")
    .execute(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("stage revoke receipt");
    let pending = reject_of(
        handle
            .knowledge_revoke("ke_rev", Some(2), "kr-pending")
            .await,
    );
    assert_eq!(pending.code, SpokeRejectCode::InvalidInput);
    let pending_hit = reject_of(handle.knowledge_revoke("ke_rev", Some(1), "kr-ok").await);
    assert_eq!(pending_hit.code, SpokeRejectCode::OutcomeUncertain);
    sqlx::query(
        "UPDATE memory_receipts SET status = 'committed', result_json = ?, completed_at = ? \
         WHERE idempotency_key = ?",
    )
    .bind(result)
    .bind(completed_at)
    .bind("kr-ok")
    .execute(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("restore revoke receipt");
    let restored = ok(handle.knowledge_revoke("ke_rev", Some(1), "kr-ok").await);
    assert!(restored.replayed);
    assert_eq!(restored.revision, 2);

    // 9. Target cannot be an already-retired entry.
    assert_eq!(
        reject_code(
            handle
                .knowledge_supersede("ke_dst", 1, "ke_rev", "ks-target-revoked")
                .await
        ),
        SpokeRejectCode::InvalidInput
    );
}

#[tokio::test]
async fn knowledge_supersede_and_revoke_refuse_reserved_document_entries() {
    let fixture = knowledge_fixture().await;
    let handle = fixture.handle().await;

    ok(handle
        .knowledge_put(entry("ke_live", "ordinary live fact"), None, "kp-live")
        .await);
    ok(handle
        .write_document(&source("spec.notes", "Hello world\n"), None, "wd-spec")
        .await);

    // Insert a non-`spec.` row carrying the reserved `spec` entry type directly to prove the
    // stored-type guard catches rows that lack the `spec.` prefix.
    let collection =
        mindcore_sqlite::minds::knowledge_collection_of(&MindId::new(fixture.mind.as_str()));
    let mut typed = entry("ke_spec_type", "document by type");
    typed.entry_type = "spec".to_string();
    typed.revision = Some(1);
    let payload = serde_json::to_string(&typed).expect("serialize typed document row");
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, created_at, updated_at) \
         VALUES (?, ?, 1, ?, '2026-12-26T00:00:00Z', '2026-12-26T00:00:00Z')",
    )
    .bind(&collection)
    .bind(&typed.entry_id)
    .bind(payload)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("seed non-prefixed spec row");

    for (label, result) in [
        (
            "supersede spec. source",
            handle
                .knowledge_supersede("spec.notes", 1, "ke_live", "ks-spec-src")
                .await,
        ),
        (
            "supersede spec. target",
            handle
                .knowledge_supersede("ke_live", 1, "spec.notes", "ks-spec-dst")
                .await,
        ),
        (
            "revoke spec.",
            handle
                .knowledge_revoke("spec.notes", Some(1), "kr-spec")
                .await,
        ),
        (
            "supersede spec-typed source",
            handle
                .knowledge_supersede("ke_spec_type", 1, "ke_live", "ks-type-src")
                .await,
        ),
        (
            "supersede spec-typed target",
            handle
                .knowledge_supersede("ke_live", 1, "ke_spec_type", "ks-type-dst")
                .await,
        ),
        (
            "revoke spec-typed",
            handle
                .knowledge_revoke("ke_spec_type", Some(1), "kr-type")
                .await,
        ),
    ] {
        let reject = reject_of(result);
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{label}");
        assert_eq!(reason(&reject), Some("DOCUMENT_LABEL_INVALID"), "{label}");
    }

    // Nothing was mutated and no receipt was recorded for any refused attempt.
    let live = ok(handle.knowledge_get("ke_live", None).await);
    assert_eq!(live.revision, Some(1));
    let mut conn = fixture.store.connection().acquire().await.expect("conn");
    let receipts: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_receipts WHERE idempotency_key IN \
         ('ks-spec-src', 'ks-spec-dst', 'kr-spec', 'ks-type-src', 'ks-type-dst', 'kr-type')",
    )
    .fetch_one(&mut *conn)
    .await
    .expect("count receipts");
    assert_eq!(receipts, 0);
}

/// One promotion over the supplied evidence; `record_ids` names no memory record
/// because a subjectless snapshot serves no memory page.
struct SettlingReasoner;

#[async_trait::async_trait]
impl mindcore_spi::Reasoner for SettlingReasoner {
    async fn reason_structured(
        &self,
        request: mindcore_spi::StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        assert_eq!(
            request.task_kind,
            mindcore_spi::CognitiveTaskKind::Deliberate
        );
        let payload: Value =
            serde_json::from_str(request.user_payload).expect("the payload is JSON");
        assert!(
            payload["records"]
                .as_array()
                .is_some_and(|records| records.is_empty()),
            "a subjectless snapshot serves no memory page: {}",
            request.user_payload
        );
        Ok(json!({
            "recommendation": { "kind": "promote", "target_kind": "belief" },
            "rationale": "the supplied evidence carries the north gate state",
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
                "basis": { "kind": "evidence", "evidence": [] }
            }
        }))
    }
}

/// A verdict citing a memory record the subjectless snapshot never admitted.
struct CitingReasoner;

#[async_trait::async_trait]
impl mindcore_spi::Reasoner for CitingReasoner {
    async fn reason_structured(
        &self,
        _request: mindcore_spi::StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        Ok(json!({
            "recommendation": { "kind": "promote", "target_kind": "belief" },
            "rationale": "rests on a record this snapshot never served",
            "evidence_ids": ["ev_gate"],
            "record_ids": ["rec_not_admitted"],
            "record": {
                "kind": "belief",
                "order": 1,
                "q": {
                    "value": 0.8,
                    "assertion": "belief_attribution",
                    "method": "two_witness_reports",
                    "calibration": "uncalibrated"
                },
                "assessor_role": "holder_self_report"
            }
        }))
    }
}

struct AutoPolicy;

#[async_trait::async_trait]
impl mindcore_spi::PolicyHook for AutoPolicy {
    async fn evaluate_settlement(
        &self,
        _draft: mindcore_spi::SettlementDraft<'_>,
    ) -> Result<mindcore_spi::PolicyDecision, SpiError> {
        Ok(mindcore_spi::PolicyDecision::AutoSettle)
    }
}

/// A tokio-backed timer: the deadline actually fires on the test's runtime, so a
/// hung provider is ended by the composition under test.
struct TokioTimer;

impl mindcore_runtime::Timer for TokioTimer {
    fn sleep(&self, duration: std::time::Duration) -> mindcore_runtime::DeadlineTimer {
        mindcore_runtime::DeadlineTimer::new(Box::pin(tokio::time::sleep(duration)))
    }
}

/// The runtime's blocking seam as the worker seam: the job runs off the awaiting
/// worker, which is where a publication must land.
struct BlockingWorker;

impl mindcore_runtime::Blocking for BlockingWorker {
    fn call(
        &self,
        job: Box<dyn FnOnce() -> Box<dyn std::any::Any + Send> + Send>,
    ) -> mindcore_runtime::BlockingOutcome<Box<dyn std::any::Any + Send>> {
        let joined = tokio::task::spawn_blocking(job);
        mindcore_runtime::BlockingOutcome::new(Box::pin(async move {
            match joined.await {
                Ok(value) => Ok(value),
                Err(error) if error.is_panic() => {
                    Err(mindcore_runtime::BlockingJoin::new(error.into_panic()))
                }
                Err(_) => Err(mindcore_runtime::BlockingJoin::new(Box::new(()))),
            }
        }))
    }
}

/// A worker that serves finite work until the test arms it, then answers a join failure: the
/// deterministic way to fail exactly the job a path submits next.
struct SwitchWorker {
    refuse: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl mindcore_runtime::Blocking for SwitchWorker {
    fn call(
        &self,
        job: Box<dyn FnOnce() -> Box<dyn std::any::Any + Send> + Send>,
    ) -> mindcore_runtime::BlockingOutcome<Box<dyn std::any::Any + Send>> {
        if self.refuse.load(std::sync::atomic::Ordering::SeqCst) {
            return mindcore_runtime::BlockingOutcome::new(Box::pin(std::future::ready(Err(
                mindcore_runtime::BlockingJoin::new(Box::new(())),
            ))));
        }
        let joined = tokio::task::spawn_blocking(job);
        mindcore_runtime::BlockingOutcome::new(Box::pin(async move {
            match joined.await {
                Ok(value) => Ok(value),
                Err(error) if error.is_panic() => {
                    Err(mindcore_runtime::BlockingJoin::new(error.into_panic()))
                }
                Err(_) => Err(mindcore_runtime::BlockingJoin::new(Box::new(()))),
            }
        }))
    }
}

/// A worker whose every job fails to finish: the seam's join failure.
struct FailingWorker;

impl mindcore_runtime::Blocking for FailingWorker {
    fn call(
        &self,
        _job: Box<dyn FnOnce() -> Box<dyn std::any::Any + Send> + Send>,
    ) -> mindcore_runtime::BlockingOutcome<Box<dyn std::any::Any + Send>> {
        mindcore_runtime::BlockingOutcome::new(Box::pin(std::future::ready(Err(
            mindcore_runtime::BlockingJoin::new(Box::new(())),
        ))))
    }
}

/// A worker that runs finite work where it was submitted.
struct InlineWorker;

impl mindcore_runtime::Blocking for InlineWorker {
    fn call(
        &self,
        job: Box<dyn FnOnce() -> Box<dyn std::any::Any + Send> + Send>,
    ) -> mindcore_runtime::BlockingOutcome<Box<dyn std::any::Any + Send>> {
        mindcore_runtime::BlockingOutcome::new(Box::pin(std::future::ready(Ok(job()))))
    }
}

/// A reasoner that never answers: only the call's deadline can end it.
struct HungReasoner;

#[async_trait::async_trait]
impl mindcore_spi::Reasoner for HungReasoner {
    async fn reason_structured(
        &self,
        _request: mindcore_spi::StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        std::future::pending().await
    }
}

/// The carrier as the Mind's target: the facade's holder is the row's carrier.
fn cognition_target(carrier_entry_id: &str) -> spoke_schemas::data::cognition::CognitionTarget {
    serde_json::from_value(json!({
        "carrier": { "kind": "knowledge_entry", "namespace": "mindcore", "id": carrier_entry_id },
        "target_id": "prop_north_gate",
        "kind": "proposition",
    }))
    .expect("a valid cognition target")
}

/// One deliberation over the fixed evidence, with the providers the test injects:
/// `with_providers` consumes the handle, so each call opens its own with them.
async fn deliberate(
    store: &MindStore,
    caller: &CallerId,
    mind_id: &MindId,
    target: &spoke_schemas::data::cognition::CognitionTarget,
    reasoner: Arc<dyn mindcore_spi::Reasoner>,
) -> SpokeResult<mindcore_spi::DeliberateOutcome> {
    let evidence = [mindcore_spi::Evidence {
        id: "ev_gate",
        text: "the north gate is closed at dusk",
    }];
    let providers = MindProviders {
        reasoner: Some(reasoner),
        policy_hook: Some(Arc::new(AutoPolicy)),
        ..MindProviders::default()
    };
    let handle = ok(Mind::open(store, caller, mind_id).await).with_providers(providers);
    handle
        .deliberate(&Deliberation {
            target,
            evidence: &evidence,
            timeout: std::time::Duration::from_secs(5),
            idempotency_key: None,
        })
        .await
}

/// One unsettled durable intent for `subject_id` in the Mind's space, written
/// directly: the served absorb can leave one, and the facade's check is the
/// space-level one.
async fn settle_never(store: &MindStore, space_id: &str, subject_id: &str) {
    let row = MemoryJournalRow {
        seq: 0,
        receipt_id: mint("rct"),
        space_id: SpaceId::new(space_id),
        subject_id: SubjectId::new(subject_id),
        requester: CallerId::new(OWNER),
        operation: "memory.candidates.review".to_string(),
        idempotency_key: Some("intent_unsettled".to_string()),
        state: "pending".to_string(),
        targets: Vec::new(),
        result: None,
        created_at: Utc::now().to_rfc3339(),
        updated_at: Utc::now().to_rfc3339(),
    };
    let mut lease = store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin the intent write");
    SqliteMemoryRepository
        .insert_journal_intent(&mut tx, &row)
        .await
        .expect("insert the unsettled intent");
    tx.commit().await.expect("commit the intent");
    drop(lease);
}

#[tokio::test]
async fn cognition_read_answers_none_then_the_judgment_and_mind_state() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    assert!(
        ok(handle.cognition_read().await).is_none(),
        "a fresh carrier holds no judgment, which is a state and not a refusal"
    );

    let carrier = ok(handle.knowledge_get(handle.carrier_entry_id(), None).await);
    let revision = carrier.revision.expect("a stored carrier has a revision");
    let record = json!({
        "kind": "belief",
        "order": 1,
        "record_id": "cog_one",
        "holder": {
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": created.carrier_entry_id,
        },
        "target": {
            "carrier": {
                "kind": "knowledge_entry",
                "namespace": "mindcore",
                "id": created.carrier_entry_id,
            },
            "target_id": "prop_north_gate",
            "kind": "proposition",
        },
        "assessor": {
            "kind": "principal",
            "namespace": "mindcore",
            "id": OWNER,
        },
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": [{ "kind": "memory_record", "namespace": "mindcore", "id": "rec_gate" }],
        },
        "assessment_context": { "context_id": created.id.as_str() },
        "assessed_at": "2026-11-20T09:00:00Z",
        "effective_at": "2026-11-20T09:00:00Z",
        "view": "current",
        "q": {
            "value": 0.8,
            "assertion": "belief_attribution",
            "method": "two_witness_reports",
            "calibration": "uncalibrated",
        },
        "extensions": {},
    });
    let next = mindcore_base::cognition::append_cognition_record(&carrier, record)
        .expect("one valid record appends to the carrier");
    let written = ok(store
        .knowledge(created.knowledge.clone())
        .write_carrier_entry(next, Some(revision))
        .await);
    assert_eq!(
        written.revision,
        Some(revision + 1),
        "the carrier update is one explicit revision step"
    );

    let cognition = ok(handle.cognition_read().await).expect("one record is a judgment");
    assert_eq!(cognition.records.len(), 1, "the one current-view record");
    assert_eq!(
        cognition.records[0]["record_id"],
        json!("cog_one"),
        "the judgment is the record the carrier holds"
    );
    assert_eq!(
        cognition.mind_state["mind_state_id"],
        json!(created.id.as_str()),
        "the Mind's id names its derived state"
    );
    assert_eq!(
        cognition.mind_state["holder_entry_id"],
        json!(created.carrier_entry_id),
        "the state descends from the Mind's carrier"
    );
    assert!(
        cognition.carrier_revision >= 1,
        "the read served an assigned carrier revision"
    );
}

/// The facade is convenience, not a sandbox: `cognition_read` applies no disclosure predicate, so
/// an `owner`-private carrier's judgment stays readable by the caller the space-wide
/// `knowledge_read` grant admits — the same caller `knowledge_get` hands the carrier to — while
/// the served adapter read hides it. The disclosure duty lives on the served surface, where a
/// peer's viewpoint exists; the spec records the split.
#[tokio::test]
async fn cognition_read_serves_an_owner_private_carrier_to_the_in_process_caller() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    let carrier = ok(handle.knowledge_get(handle.carrier_entry_id(), None).await);
    let revision = carrier.revision.expect("a stored carrier has a revision");
    let record = json!({
        "kind": "belief",
        "order": 1,
        "record_id": "cog_hidden",
        "holder": {
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": created.carrier_entry_id,
        },
        "target": {
            "carrier": {
                "kind": "knowledge_entry",
                "namespace": "mindcore",
                "id": created.carrier_entry_id,
            },
            "target_id": "prop_north_gate",
            "kind": "proposition",
        },
        "assessor": {
            "kind": "principal",
            "namespace": "mindcore",
            "id": OWNER,
        },
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": [{ "kind": "memory_record", "namespace": "mindcore", "id": "rec_gate" }],
        },
        "assessment_context": { "context_id": created.id.as_str() },
        "assessed_at": "2026-11-20T09:00:00Z",
        "effective_at": "2026-11-20T09:00:00Z",
        "view": "current",
        "q": {
            "value": 0.8,
            "assertion": "belief_attribution",
            "method": "two_witness_reports",
            "calibration": "uncalibrated",
        },
        "extensions": {},
    });
    let judged = mindcore_base::cognition::append_cognition_record(&carrier, record)
        .expect("one valid record appends to the carrier");

    let mut payload = serde_json::to_value(&judged).expect("the carrier serializes");
    payload["disclosure"] = json!("owner-private");
    payload["owner"] = json!(OWNER);
    let private: KnowledgeEntry = serde_json::from_value(payload).expect("the carrier decodes");
    ok(store
        .knowledge(created.knowledge.clone())
        .write_carrier_entry(private, Some(revision))
        .await);

    let cognition = ok(handle.cognition_read().await)
        .expect("an owner-private carrier still answers the in-process caller");
    assert_eq!(
        cognition.records.len(),
        1,
        "the facade applies no disclosure predicate: the judgment serves"
    );
    assert_eq!(cognition.records[0]["record_id"], json!("cog_hidden"));
    assert_eq!(
        cognition.mind_state["holder_entry_id"],
        json!(created.carrier_entry_id),
        "the derived state descends from the Mind's carrier"
    );
    let sibling = serde_json::to_value(ok(handle
        .knowledge_get(handle.carrier_entry_id(), None)
        .await))
    .expect("the carrier serializes");
    assert_eq!(
        sibling["disclosure"],
        json!("owner-private"),
        "the sibling read returns the same owner-private carrier in full, which is why the facade \
         does not filter one read and not the other"
    );
}

/// Ordinary providers carry no composition of their own: attaching them to a
/// handle opened on a store with a waking timer must keep that timer, so a hung
/// provider still ends at the call's deadline with the typed refusal.
#[tokio::test]
async fn attaching_providers_keeps_the_timer_the_store_composed() {
    let dir = TempDir::new().expect("temporary directory");
    let store = MindStore::open(&dir.path().join("minds.db"))
        .await
        .expect("open store")
        .with_host_services(mindcore_runtime::HostServices::new(
            Arc::new(TokioTimer),
            Arc::new(InlineWorker),
        ));
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let target = cognition_target(&created.carrier_entry_id);
    let evidence = [mindcore_spi::Evidence {
        id: "ev_gate",
        text: "the north gate is closed at dusk",
    }];
    let providers = MindProviders {
        reasoner: Some(Arc::new(HungReasoner)),
        policy_hook: Some(Arc::new(AutoPolicy)),
        ..MindProviders::default()
    };
    let handle = ok(Mind::open(&store, &owner, &created.id).await).with_providers(providers);

    let started = std::time::Instant::now();
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        handle.deliberate(&Deliberation {
            target: &target,
            evidence: &evidence,
            timeout: std::time::Duration::from_millis(25),
            idempotency_key: None,
        }),
    )
    .await
    .expect("a hung provider must not outlive the deadline");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= std::time::Duration::from_millis(25),
        "the call's deadline is honoured, not shortened: {elapsed:?}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "the call's own timer ends it, not a later wake: {elapsed:?}"
    );

    let reject = reject_of(outcome);
    assert_eq!(reject.code, SpokeRejectCode::InternalError);
    let details = reject.details.expect("the refusal carries typed details");
    assert_eq!(details.get("kind"), Some(&json!("deadline_exceeded")));
    assert_eq!(details.get("retry_class"), Some(&json!("retryable")));
}

#[tokio::test]
async fn deliberate_without_a_space_wide_recall_grant_is_refused_and_writes_nothing() {
    let (_dir, store) = fixture().await;
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let owner = CallerId::new(OWNER);
    let owner_handle = ok(Mind::open(&store, &owner, &created.id).await);

    let knowledge_only = CallerId::new("caller_knowledge_only");
    grant(
        &store,
        created.id.as_str(),
        "caller_knowledge_only",
        &["knowledge_read", "knowledge_write"],
    )
    .await;
    let target = cognition_target(&created.carrier_entry_id);
    let refuse = reject_of(
        deliberate(
            &store,
            &knowledge_only,
            &created.id,
            &target,
            Arc::new(SettlingReasoner),
        )
        .await,
    );
    assert_eq!(
        refuse.code,
        SpokeRejectCode::NotAuthorized,
        "a caller without the space-wide recall grant is refused"
    );

    assert!(
        ok(owner_handle.cognition_read().await).is_none(),
        "the refused deliberation wrote no record"
    );
}

#[tokio::test]
async fn an_unsettled_intent_in_another_subject_refuses_deliberate() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    settle_never(&store, created.id.as_str(), "subj_other").await;

    let target = cognition_target(&created.carrier_entry_id);
    let refuse = reject_of(
        deliberate(
            &store,
            &owner,
            &created.id,
            &target,
            Arc::new(SettlingReasoner),
        )
        .await,
    );
    assert_eq!(refuse.code, SpokeRejectCode::InternalError);
    let details = refuse.details.as_ref().expect("structured details");
    assert_eq!(
        details.get("reason").and_then(Value::as_str),
        Some("UNRECONCILED"),
        "the space-level withhold"
    );
    assert_eq!(
        details.get("space_id").and_then(Value::as_str),
        Some(created.id.as_str()),
        "the refusal names the space and no subject"
    );
    assert!(details.get("subject_id").is_none());
    assert!(
        ok(handle.cognition_read().await).is_none(),
        "the refused deliberation wrote no record"
    );
}

#[tokio::test]
async fn a_verdict_citing_a_memory_record_is_refused() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    let target = cognition_target(&created.carrier_entry_id);
    let refuse = reject_of(
        deliberate(
            &store,
            &owner,
            &created.id,
            &target,
            Arc::new(CitingReasoner),
        )
        .await,
    );
    assert_eq!(
        refuse.code,
        SpokeRejectCode::InternalError,
        "a citation outside the subjectless snapshot is refused, never widened"
    );
    assert!(
        ok(handle.cognition_read().await).is_none(),
        "the refused verdict wrote no record"
    );
}

/// The subjectless promotion: a `prior` basis needs no memory record, which is
/// the only basis a space-level snapshot can admit — it carries no page to cite.
fn prior_basis_verdict() -> Value {
    json!({
        "recommendation": { "kind": "promote", "target_kind": "belief" },
        "rationale": "the gate has been closed at dusk all season",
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
            "basis": {
                "kind": "prior",
                "description": "every dusk patrol reported the gate closed"
            }
        }
    })
}

struct PriorBasisReasoner;

#[async_trait::async_trait]
impl mindcore_spi::Reasoner for PriorBasisReasoner {
    async fn reason_structured(
        &self,
        _request: mindcore_spi::StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        Ok(prior_basis_verdict())
    }
}

/// Settles nothing itself: it leaves an unsettled intent in the Mind's space for
/// another subject while the snapshot is already past, so the refusal must come
/// from the commit's space-level withhold.
struct RecordingIntentReasoner {
    connection: ConnectionHandle,
    space_id: String,
}

#[async_trait::async_trait]
impl mindcore_spi::Reasoner for RecordingIntentReasoner {
    async fn reason_structured(
        &self,
        _request: mindcore_spi::StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        let row = MemoryJournalRow {
            seq: 0,
            receipt_id: mint("rct"),
            space_id: SpaceId::new(self.space_id.as_str()),
            subject_id: SubjectId::new("subj_other"),
            requester: CallerId::new(OWNER),
            operation: "memory.candidates.review".to_string(),
            idempotency_key: Some("intent_after_snapshot".to_string()),
            state: "pending".to_string(),
            targets: Vec::new(),
            result: None,
            created_at: Utc::now().to_rfc3339(),
            updated_at: Utc::now().to_rfc3339(),
        };
        let mut lease = self.connection.acquire().await.expect("conn");
        let mut tx = lease.transaction().await.expect("begin the late intent");
        SqliteMemoryRepository
            .insert_journal_intent(&mut tx, &row)
            .await
            .map_err(|error| SpiError::InvalidInput(format!("late intent: {error}")))?;
        tx.commit()
            .await
            .map_err(|error| SpiError::InvalidInput(format!("late intent commit: {error}")))?;
        drop(lease);
        Ok(prior_basis_verdict())
    }
}

#[tokio::test]
async fn a_space_level_verdict_settles_with_the_mind_context_and_derives_its_state() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let target = cognition_target(&created.carrier_entry_id);

    let outcome = ok(deliberate(
        &store,
        &owner,
        &created.id,
        &target,
        Arc::new(PriorBasisReasoner),
    )
    .await);
    let mind_state_version = match outcome {
        mindcore_spi::DeliberateOutcome::Settled {
            mind_state_version, ..
        } => mind_state_version,
        other => panic!("the auto-settled verdict must commit: {other:?}"),
    };
    assert_eq!(
        mind_state_version, 2,
        "the carrier advances one revision past its creation"
    );

    let handle = ok(Mind::open(&store, &owner, &created.id).await);
    let cognition = ok(handle.cognition_read().await).expect("the settled judgment derives");
    assert_eq!(cognition.records.len(), 1, "the one committed record");
    assert_eq!(
        cognition.records[0]["assessment_context"]["context_id"],
        json!(created.id.as_str()),
        "the stored record carries the Mind's id as its context"
    );
    assert_eq!(
        cognition.records[0]["holder"]["id"],
        json!(created.carrier_entry_id),
        "the record is held by the Mind's carrier"
    );
    assert_eq!(
        cognition.mind_state["holder_entry_id"],
        json!(created.carrier_entry_id),
        "the derived state descends from that carrier"
    );
}

struct CountingVerdictReasoner {
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl mindcore_spi::Reasoner for CountingVerdictReasoner {
    async fn reason_structured(
        &self,
        request: mindcore_spi::StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        assert_eq!(
            request.task_kind,
            mindcore_spi::CognitiveTaskKind::Deliberate
        );
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(prior_basis_verdict())
    }
}

#[cfg(feature = "deliberation")]
#[tokio::test]
async fn keyed_deliberate_records_its_receipt_and_replays_without_the_reasoner() {
    let dir = TempDir::new().expect("temporary root");
    let authorities = Arc::new(ok(mindcore_sqlite::TenantAuthorities::open(
        dir.path().join("tenants"),
    )
    .await));
    let authority = ok(authorities.for_tenant("acme").await);
    let store = MindStore::from_tenant(
        &authority,
        mindcore_runtime::HostServices::single_threaded(),
    );
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let repos = Arc::new(mindcore_runtime::spoke::entry::TenantRepos::new(
        Arc::clone(&authorities),
    ));
    let principal: mindcore_runtime::Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": {"mindcore": {"tenant": "acme"}},
    }))
    .expect("the host principal");
    let calls = Arc::new(AtomicUsize::new(0));
    let handle = ok(Mind::open_authenticated(&store, principal, created.id.as_str(), &repos).await)
        .with_providers(MindProviders {
            reasoner: Some(Arc::new(CountingVerdictReasoner {
                calls: Arc::clone(&calls),
            })),
            policy_hook: Some(Arc::new(AutoPolicy)),
            ..MindProviders::default()
        })
        .with_journal_publisher(journal_dir(dir.path().join("journal")));
    let target = cognition_target(&created.carrier_entry_id);
    let evidence = [mindcore_spi::Evidence {
        id: "ev_gate",
        text: "the north gate is closed at dusk",
    }];
    let deliberation = Deliberation {
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(5),
        idempotency_key: Some("del-key-1"),
    };

    let first = ok(handle.deliberate(&deliberation).await);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "one reasoner call settles the keyed deliberation"
    );
    let first_record_id = match &first {
        mindcore_spi::DeliberateOutcome::Settled { record, .. } => {
            serde_json::to_value(record).expect("record json")["record_id"].clone()
        }
        other => panic!("expected a settled deliberation, got {other:?}"),
    };

    let replay = ok(handle.deliberate(&deliberation).await);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "a same-key replay invokes no reasoner"
    );
    let replay_record_id = match &replay {
        mindcore_spi::DeliberateOutcome::Settled { record, .. } => {
            serde_json::to_value(record).expect("record json")["record_id"].clone()
        }
        other => panic!("expected a settled replay, got {other:?}"),
    };
    assert_eq!(first_record_id, replay_record_id);

    let receipt = ok(handle
        .memory_write_receipt("mindcore.deliberate", "del-key-1")
        .await)
    .expect("keyed deliberate recorded a receipt under its key");
    match receipt.state {
        mindcore_runtime::MemoryWriteReceiptState::Committed { .. } => {}
        other => panic!("expected a committed deliberate receipt, got {other:?}"),
    }
}

fn journal_row(space: &str, subject: &str, op: &str, state: &str, stamp: &str) -> MemoryJournalRow {
    MemoryJournalRow {
        seq: 0,
        receipt_id: mint("rct"),
        space_id: SpaceId::new(space),
        subject_id: SubjectId::new(subject),
        requester: CallerId::new(OWNER),
        operation: op.to_string(),
        idempotency_key: None,
        state: state.to_string(),
        targets: Vec::new(),
        result: None,
        created_at: stamp.to_string(),
        updated_at: stamp.to_string(),
    }
}

#[tokio::test]
async fn retention_stats_counts_only_applied_escalation_markers_and_prune_keeps_unsettled_rows() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let old = (Utc::now() - chrono::Duration::days(40))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut rows = [
        journal_row(
            created.id.as_str(),
            "subj_retention",
            "mindcore.absorb.escalation",
            "applied",
            &old,
        ),
        journal_row(
            created.id.as_str(),
            "subj_retention",
            "mindcore.absorb.escalation",
            "pending",
            &old,
        ),
        journal_row(
            created.id.as_str(),
            "subj_retention",
            "mindcore.consolidate.escalation",
            "quarantined",
            &old,
        ),
        journal_row(
            created.id.as_str(),
            "subj_retention",
            "mindcore.deliberate.escalation",
            "deferred",
            &old,
        ),
        journal_row(
            created.id.as_str(),
            "subj_retention",
            "mindcore.absorb.decision",
            "applied",
            &old,
        ),
    ];
    rows[0].result = Some(json!({
        "candidate_id": "cand_retention",
        "rationale": "the applied escalation marker carries its readable result",
    }));
    let mut lease = store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin");
    for row in &rows {
        SqliteMemoryRepository
            .insert_journal_intent(&mut tx, row)
            .await
            .expect("insert journal row");
    }
    tx.commit().await.expect("commit");
    drop(lease);

    let handle = ok(Mind::open(&store, &owner, &created.id).await);
    let stats = ok(handle.retention_stats().await);
    assert_eq!(
        stats.escalation_markers, 1,
        "only the applied escalation row counts as a marker"
    );
    assert_eq!(
        stats.applied_journal_rows, 2,
        "applied rows count every applied op"
    );
    assert_eq!(
        stats.unsettled_journal_rows, 3,
        "pending, quarantined and deferred rows are unsettled"
    );

    let report = ok(handle.compact_retention(Utc::now()).await);
    assert_eq!(
        report.applied_journal_rows_pruned, 1,
        "only the over-cutoff applied non-protected row is pruned"
    );
    let stats = ok(handle.retention_stats().await);
    assert_eq!(
        stats.escalation_markers, 1,
        "the applied escalation marker survives compaction"
    );
    assert_eq!(
        stats.unsettled_journal_rows, 3,
        "non-applied escalation rows survive compaction"
    );
    assert_eq!(stats.applied_journal_rows, 1);
}

#[tokio::test]
async fn an_intent_that_arrives_after_the_snapshot_refuses_the_commit() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);
    let target = cognition_target(&created.carrier_entry_id);

    let reasoner = Arc::new(RecordingIntentReasoner {
        connection: store.connection(),
        space_id: created.id.as_str().to_string(),
    });
    let refuse = reject_of(deliberate(&store, &owner, &created.id, &target, reasoner).await);
    assert_eq!(refuse.code, SpokeRejectCode::InternalError);
    let details = refuse.details.as_ref().expect("structured details");
    assert_eq!(
        details.get("reason").and_then(Value::as_str),
        Some("UNRECONCILED"),
        "the space-level withhold refused the commit"
    );
    assert_eq!(
        details.get("space_id").and_then(Value::as_str),
        Some(created.id.as_str())
    );

    assert!(
        ok(handle.cognition_read().await).is_none(),
        "the refused commit wrote no record"
    );
    let carrier = ok(handle.knowledge_get(handle.carrier_entry_id(), None).await);
    assert_eq!(
        carrier.revision,
        Some(1),
        "the refused commit moved no carrier revision"
    );
}

/// A settled key's replay reaches the receipt probe no matter what else the space holds
/// unsettled: another of the same subject's intents, or an intent of another subject in the
/// same space. The replay is metadata-identical to its first review, so the probe answers the
/// committed receipt — never the content withhold, which guards subject content and says
/// nothing about receipts.
#[tokio::test]
async fn a_settled_replay_survives_any_unsettled_intent_in_the_space() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    let candidate_id = capture_candidate(&handle, "cap-settled-replay", "a settled note").await;
    let settled = ok(handle
        .review(&candidate_id, &promote(), "rev-settled-replay")
        .await);
    assert_eq!(
        value_of(&settled)["status"],
        "committed",
        "the first review settles"
    );

    settle_never(&store, created.id.as_str(), SUBJECT).await;
    let replayed = ok(handle
        .review(&candidate_id, &promote(), "rev-settled-replay")
        .await);
    assert_eq!(
        value_of(&replayed),
        value_of(&settled),
        "the settled key replays beside the same subject's unsettled intent"
    );
    assert_eq!(
        count_records(&store.connection()).await,
        1,
        "no second record is staged"
    );
    assert_eq!(
        count_intents(&store.connection()).await,
        2,
        "no second replay intent"
    );

    settle_never(&store, created.id.as_str(), "subj_elsewhere").await;
    let replayed = ok(handle
        .review(&candidate_id, &promote(), "rev-settled-replay")
        .await);
    assert_eq!(
        value_of(&replayed),
        value_of(&settled),
        "the settled key replays beside another subject's unsettled intent"
    );
    assert_eq!(
        count_records(&store.connection()).await,
        1,
        "still no second record"
    );
}

/// Only the replay bypasses the unsettled-intent withhold: a fresh review — a new key over a
/// candidate of a subject whose intent is unsettled — is refused with the adapter's own
/// UNRECONCILED answer, exactly as before the facade ever probed receipts.
#[tokio::test]
async fn a_fresh_review_is_refused_while_the_subjects_intent_is_unsettled() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    let candidate_id = capture_candidate(&handle, "cap-fresh-withhold", "a fresh note").await;

    settle_never(&store, created.id.as_str(), SUBJECT).await;
    let reject = reject_of(
        handle
            .review(&candidate_id, &promote(), "rev-fresh-withhold")
            .await,
    );
    assert_eq!(
        reject.code,
        SpokeRejectCode::InternalError,
        "the withhold travels as the adapter's own refusal"
    );
    assert_eq!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("reason")),
        Some(&json!("UNRECONCILED")),
        "a fresh review is withheld while the subject's intent is unsettled: {reject:?}"
    );
    assert_eq!(
        count_records(&store.connection()).await,
        0,
        "nothing is staged"
    );
    assert_eq!(
        count_intents(&store.connection()).await,
        1,
        "only the pre-existing intent stands"
    );

    sqlx::query("UPDATE memory_journal SET state = 'applied'")
        .execute(&mut *store.connection().acquire().await.expect("conn"))
        .await
        .expect("settle the outstanding intent");
    let reviewed = ok(handle
        .review(&candidate_id, &promote(), "rev-fresh-withhold")
        .await);
    assert_eq!(
        value_of(&reviewed)["status"],
        "committed",
        "the fresh review settles after the intent does"
    );
}

/// The publisher confines every target to its root: an absolute target path or one carrying
/// `..` is refused with nothing written outside the root.
#[tokio::test]
async fn the_public_publisher_refuses_a_target_outside_its_root() {
    let dir = TempDir::new().expect("temporary directory");
    let root = dir.path().join("journal");
    std::fs::create_dir_all(&root).expect("create the root");
    let publisher = mindcore_runtime::journal_dir(&root);

    let escaped = dir.path().join("escaped.md");
    let absolute = publisher(&[json!({
        "path": escaped.to_str().expect("utf-8 scratch path"),
        "content": "escape",
    })]);
    assert!(absolute.is_err(), "an absolute target is refused");
    assert!(!escaped.exists(), "nothing was written outside the root");

    let parent = publisher(&[json!({
        "path": "../escaped.md",
        "content": "escape",
    })]);
    assert!(parent.is_err(), "a parent traversal target is refused");
    assert!(
        !dir.path().join("escaped.md").exists(),
        "no traversal write landed"
    );

    publisher(&[json!({ "path": "records/rec_confined.md", "content": "confined bytes" })])
        .expect("a confined target publishes");
    assert_eq!(
        std::fs::read_to_string(root.join("records").join("rec_confined.md"))
            .expect("the confined target"),
        "confined bytes"
    );
}

/// The write cannot follow a symlink even when the swap happens between attempts: publish
/// once, replace the landed target with a symlink to an outside file, publish again — the
/// outside destination is untouched, and the target is the regular file the rename left.
#[tokio::test]
async fn the_public_publisher_never_writes_through_a_swapped_in_target_symlink() {
    let dir = TempDir::new().expect("temporary directory");
    let root = dir.path().join("journal");
    std::fs::create_dir_all(&root).expect("the host creates the root");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).expect("create the escape destination");
    let publisher = mindcore_runtime::journal_dir(&root);

    publisher(&[json!({
        "path": "records/rec_swap.md",
        "content": "first attempt",
    })])
    .expect("the first publication lands");
    std::fs::remove_file(root.join("records").join("rec_swap.md")).expect("remove the first write");
    std::os::unix::fs::symlink(
        outside.join("victim.md"),
        root.join("records").join("rec_swap.md"),
    )
    .expect("swap in the target symlink");

    publisher(&[json!({
        "path": "records/rec_swap.md",
        "content": "second attempt",
    })])
    .expect("the rename replaces the swapped symlink instead of writing through it");
    assert!(
        !outside.join("victim.md").exists(),
        "the outside destination was never written"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("records").join("rec_swap.md"))
            .expect("the target content"),
        "second attempt",
        "the target holds the retry's bytes as a regular file"
    );
}

/// The temporary file itself is created exclusively: a symlink pre-placed at the temporary
/// name is refused rather than followed, and the victim outside the root is never written.
#[tokio::test]
async fn the_public_publisher_never_writes_through_a_preplaced_temporary_symlink() {
    let dir = TempDir::new().expect("temporary directory");
    let root = dir.path().join("journal");
    std::fs::create_dir_all(&root).expect("the host creates the root");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).expect("create the escape destination");
    let publisher = mindcore_runtime::journal_dir(&root);

    let target_path = "records/rec_preplaced.md";
    let file = root.join(target_path);
    let parent = file.parent().expect("the target parent").to_path_buf();
    std::fs::create_dir_all(&parent).expect("create the target parent");
    let temporary = parent.join(format!(".journal-{}-{:016x}.tmp", std::process::id(), {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        file.hash(&mut hasher);
        hasher.finish()
    }));
    std::os::unix::fs::symlink(outside.join("victim.md"), &temporary)
        .expect("pre-place the temporary symlink");

    let published = publisher(&[json!({
        "path": target_path,
        "content": "must never land outside",
    })]);
    assert!(
        published.is_err(),
        "a pre-placed symlink at the temporary name is refused"
    );
    assert!(
        !outside.join("victim.md").exists(),
        "the victim outside the root was never written"
    );
}

/// The review's publication runs off the async worker. The proof is the probe's own lifecycle:
/// the probe task is spawned while the publisher is parked inside its flush, and its join
/// handle is observed finished — an observed state, never a scheduling assumption — before the
/// publisher is released. Publication inlined on the executor would park the runtime thread in
/// the publisher's blocking wait, the probe could never be polled, the handle would never
/// finish, and the watchdog would name that exact missing signal. The watchdog is disarmed on
/// success.
#[tokio::test]
async fn publication_blocks_no_executor_progress_and_commits_after_it_confirms() {
    let disarm = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let disarm = disarm.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(30));
            if !disarm.load(std::sync::atomic::Ordering::SeqCst) {
                eprintln!("TIMEOUT: the probe never completed — executor progress stopped while the publisher was parked");
                std::process::exit(2);
            }
        });
    }

    let (dir, store) = fixture().await;
    // Publication leaves the async worker only through the composed worker seam: an inline one
    // would park the executor thread in the publisher's blocking wait, which is the mutation this
    // case names.
    let store = store.with_host_services(mindcore_spi::HostServices::new(
        Arc::new(TokioTimer),
        Arc::new(BlockingWorker),
    ));
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let journal_root = dir.path().to_path_buf();
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(&journal_root));
    let candidate_id = capture_candidate(&handle, "cap-offworker", "a parked publication").await;

    // The fixture already owns this file, so the observer is a raw second connection beside it:
    // it reads committed rows without contending for the publisher's handle.
    let mut observer = <sqlx::SqliteConnection as sqlx::Connection>::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new().filename(dir.path().join("minds.db")),
    )
    .await
    .expect("open the observer connection");

    let (entered, is_entered) = mpsc::channel::<()>();
    let (release, is_released) = tokio::sync::oneshot::channel::<()>();
    let is_released = std::sync::Mutex::new(Some(is_released));
    let parked_root = journal_root.clone();
    let parked =
        ok(Mind::open(&store, &owner, &created.id).await).with_journal_publisher(move |targets| {
            journal_dir(&parked_root)(targets)?;
            entered.send(()).expect("signal the publisher entered");
            let receiver = is_released
                .lock()
                .expect("the release lock")
                .take()
                .expect("the publisher is entered once");
            receiver.blocking_recv().expect("wait for the test release");
            Ok(())
        });

    let review = tokio::spawn(async move {
        parked
            .review(&candidate_id, &promote(), "rev-offworker")
            .await
    });

    let entry =
        tokio::task::spawn_blocking(move || is_entered.recv().expect("the publisher entry signal"));
    entry.await.expect("the entry signal arrived");

    let probe = tokio::spawn(async {});
    let mut ticks = 0u32;
    while !probe.is_finished() {
        tokio::task::yield_now().await;
        ticks += 1;
        assert!(
            ticks < 1_000_000,
            "the probe never completed — executor progress stopped while the publisher was parked"
        );
    }
    probe.await.expect("the probe joins");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memory_records")
            .fetch_one(&mut observer)
            .await
            .expect("count record rows"),
        0,
        "nothing commits before the publication confirms"
    );

    release.send(()).expect("release the publisher");
    let reviewed = review.await.expect("the review task joins");
    assert_eq!(
        value_of(&ok(reviewed))["status"],
        "committed",
        "the review settles after the publication confirms"
    );
    disarm.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Cancellation keeps transaction ownership until the started publication ends. The invariant
/// is tested directly, not through the retry: the store has exactly one connection, so while
/// the first publication is parked the connection is free only if the cancelled attempt
/// released its transaction early — and a witness acquisition observes that directly. The
/// witness is spawned with a sentinel behind it: the sentinel finishes only after the runtime
/// has polled every task that was ready before it, so its finished handle is the observed
/// state that the witness was polled to its acquisition. What the witness then does is the
/// evidence, observed rather than assumed: it must NOT acquire while the first publication is
/// parked — a parked flush with a released transaction would hand the witness the connection
/// and the test would fail naming the premature acquisition — and it MUST acquire once the
/// first publication has ended, which is when the correct implementation's rollback releases
/// the connection. The watchdog is disarmed on success.
#[tokio::test]
async fn a_cancelled_review_keeps_the_transaction_until_the_publication_ends() {
    let disarm = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let disarm = disarm.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(30));
            if !disarm.load(std::sync::atomic::Ordering::SeqCst) {
                eprintln!(
                    "TIMEOUT: the publication handshake never completed — a signal never arrived"
                );
                std::process::exit(2);
            }
        });
    }

    let (dir, store) = fixture().await;
    // The transaction moves into the worker's job, so the worker seam is what keeps it owned
    // after the awaiting task is cancelled.
    let store = store.with_host_services(mindcore_spi::HostServices::new(
        Arc::new(TokioTimer),
        Arc::new(BlockingWorker),
    ));
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let journal_root = dir.path().to_path_buf();
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(&journal_root));
    let candidate_id = capture_candidate(&handle, "cap-cancelled", "a cancelled review").await;

    let (entered, is_entered) = mpsc::channel::<()>();
    let (release, is_released) = tokio::sync::oneshot::channel::<()>();
    let is_released = std::sync::Mutex::new(Some(is_released));
    let first_finished = Arc::new(std::sync::Mutex::new(false));
    let finished_pub = first_finished.clone();
    let parked_root = journal_root.clone();
    let parked =
        ok(Mind::open(&store, &owner, &created.id).await).with_journal_publisher(move |targets| {
            journal_dir(&parked_root)(targets)?;
            entered.send(()).expect("signal the publisher entered");
            let receiver = is_released
                .lock()
                .expect("the release lock")
                .take()
                .expect("the publisher is entered once");
            receiver.blocking_recv().expect("wait for the test release");
            *finished_pub.lock().expect("the finish lock") = true;
            Ok(())
        });

    let cancelled_id = candidate_id.clone();
    let review = tokio::spawn(async move {
        parked
            .review(&cancelled_id, &promote(), "rev-cancelled")
            .await
    });

    let entry =
        tokio::task::spawn_blocking(move || is_entered.recv().expect("the publisher entry signal"));
    entry.await.expect("the entry signal arrived");
    review.abort();

    let witness_connection = store.connection();
    let witness = tokio::spawn(async move {
        let connection = witness_connection
            .acquire()
            .await
            .expect("the witness acquisition");
        drop(connection);
    });
    let sentinel = tokio::spawn(async {});
    let mut ticks = 0u32;
    while !sentinel.is_finished() {
        tokio::task::yield_now().await;
        ticks += 1;
        assert!(
            ticks < 1_000_000,
            "the sentinel never finished — the runtime never polled the spawned tasks"
        );
    }
    let window = std::time::Instant::now();
    while window.elapsed() < std::time::Duration::from_millis(500) {
        assert!(
            !witness.is_finished(),
            "the witness acquired the connection while the cancelled attempt's publication was still parked: the transaction was released before the publication ended"
        );
        tokio::task::yield_now().await;
    }

    release.send(()).expect("release the publisher");
    let mut ticks = 0u32;
    while !witness.is_finished() {
        tokio::task::yield_now().await;
        ticks += 1;
        assert!(
            ticks < 1_000_000,
            "the witness never acquired after the publication ended — the connection was never released"
        );
    }
    witness.await.expect("the witness joins");
    assert!(
        *first_finished.lock().expect("the finish lock"),
        "the first publication finished before the connection became free"
    );

    assert_eq!(
        count_records(&store.connection()).await,
        0,
        "the cancelled attempt rolled everything back"
    );
    assert_eq!(
        count_intents(&store.connection()).await,
        0,
        "no intent survives the cancellation"
    );

    let working = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(&journal_root));
    let reviewed = ok(working
        .review(&candidate_id, &promote(), "rev-cancelled")
        .await);
    assert_eq!(
        value_of(&reviewed)["status"],
        "committed",
        "the same key settles after the cancelled attempt rolled back"
    );
    assert_eq!(
        count_records(&store.connection()).await,
        1,
        "exactly one record across both attempts"
    );
    assert_eq!(
        count_intents(&store.connection()).await,
        1,
        "exactly one intent across both attempts"
    );
    disarm.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// A deadline bounds the wait to open the write fence, never a transaction that already started:
/// a publication held past the expired deadline still commits, durably and exactly once. The gate
/// is released on every exit, so a failed assertion cannot park the worker.
#[tokio::test]
async fn a_publication_outliving_the_deadline_commits_the_started_transaction() {
    use std::sync::{Condvar, Mutex as StdMutex};
    use std::time::{Duration, Instant};

    let (dir, store) = fixture().await;
    let store = store.with_host_services(mindcore_spi::HostServices::new(
        Arc::new(TokioTimer),
        Arc::new(BlockingWorker),
    ));
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let journal_root = dir.path().to_path_buf();
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(&journal_root));
    let candidate_id =
        capture_candidate(&handle, "cap-deadline", "a deadline expires mid-write").await;

    // The caller's own deadline, short enough that the held publication provably outlives it.
    let acquire_timeout = Duration::from_secs(1);
    store
        .connection()
        .set_acquire_timeout(acquire_timeout)
        .expect("a caller deadline");

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new((StdMutex::new(false), Condvar::new()));
    struct Release(Arc<(StdMutex<bool>, Condvar)>);
    impl Drop for Release {
        fn drop(&mut self) {
            *self.0 .0.lock().expect("the release gate") = true;
            self.0 .1.notify_all();
        }
    }
    let _release = Release(Arc::clone(&release));
    let publish = {
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        let root = journal_root.clone();
        move |targets: &[Value]| {
            journal_dir(&root)(targets)?;
            entered.notify_one();
            // Hold the publication while the test waits past the fence's deadline; bounded, so a
            // publication nobody releases fails the test instead of parking the worker forever.
            let (lock, wake) = &*release;
            let gate = Instant::now() + Duration::from_secs(10);
            let mut released = lock.lock().expect("the release gate");
            while !*released {
                let left = gate.saturating_duration_since(Instant::now());
                assert!(!left.is_zero(), "the publication gate was never released");
                released = wake
                    .wait_timeout(released, left)
                    .expect("the release gate")
                    .0;
            }
            Ok(())
        }
    };
    let parked = ok(Mind::open(&store, &owner, &created.id).await).with_journal_publisher(publish);

    let review = tokio::spawn(async move {
        parked
            .review(&candidate_id, &promote(), "rev-deadline")
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), entered.notified())
        .await
        .expect("the publication entered the fence");
    // The fence's deadline was fixed before this publication ran, so waiting this long after the
    // entry proves the deadline expired while the transaction was still open.
    let expired = Instant::now() + acquire_timeout;
    while Instant::now() < expired {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    *release.0.lock().expect("the release gate") = true;
    release.1.notify_all();

    let reviewed = ok(tokio::time::timeout(Duration::from_secs(10), review)
        .await
        .expect("the held publication finished")
        .expect("the review task joins"));
    assert_eq!(
        value_of(&reviewed)["status"],
        "committed",
        "the started transaction commits after its deadline: {reviewed:?}"
    );
    assert_eq!(
        count_records(&store.connection()).await,
        1,
        "the commit is durable"
    );
    assert_eq!(
        count_intents(&store.connection()).await,
        1,
        "the settled intent is durable"
    );
}

/// `cognition_read` reads only the collection its admitted Mind resolved at open: a colliding
/// entry in another Mind's collection — same carrier entry id, poisoned content — never leaks
/// into the read, because the collection is the row's own, never a caller-supplied input.
#[tokio::test]
async fn cognition_read_reads_only_the_collection_of_the_admitted_mind() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let first = ok(minds::create(&store, &request(OWNER)).await);
    let second = ok(minds::create(&store, &request(OWNER)).await);
    assert_ne!(
        first.knowledge.collection, second.knowledge.collection,
        "each Mind owns its own collection"
    );

    let second_handle = ok(Mind::open(&store, &owner, &second.id).await);
    let second_carrier = ok(second_handle
        .knowledge_get(second_handle.carrier_entry_id(), None)
        .await);
    let poisoned = json!({
        "kind": "belief",
        "order": 1,
        "record_id": "cog_poisoned",
        "holder": {
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": second.carrier_entry_id,
        },
        "target": {
            "carrier": {
                "kind": "knowledge_entry",
                "namespace": "mindcore",
                "id": second.carrier_entry_id,
            },
            "target_id": "prop_collision",
            "kind": "proposition",
        },
        "assessor": {
            "kind": "principal",
            "namespace": "mindcore",
            "id": OWNER,
        },
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": [{ "kind": "memory_record", "namespace": "mindcore", "id": "rec_collision" }],
        },
        "assessment_context": { "context_id": second.id.as_str() },
        "assessed_at": "2026-11-20T09:00:00Z",
        "effective_at": "2026-11-20T09:00:00Z",
        "view": "current",
        "q": {
            "value": 0.9,
            "assertion": "belief_attribution",
            "method": "two_witness_reports",
            "calibration": "uncalibrated",
        },
        "extensions": {},
    });
    let appended = mindcore_base::cognition::append_cognition_record(&second_carrier, poisoned)
        .expect("the poisoned record validates in its own carrier");
    let revision = second_carrier
        .revision
        .expect("a stored carrier has a revision");
    ok(store
        .knowledge(second.knowledge.clone())
        .write_carrier_entry(appended, Some(revision))
        .await);

    let first_handle = ok(Mind::open(&store, &owner, &first.id).await);
    assert!(
        ok(first_handle.cognition_read().await).is_none(),
        "the first Mind still answers the fresh-Mind None"
    );
    let cognition = ok(second_handle.cognition_read().await).expect("one judgment");
    assert_eq!(
        cognition.records.len(),
        1,
        "the second Mind reads its own collection's record"
    );
    assert_eq!(
        cognition.records[0]["record_id"],
        json!("cog_poisoned"),
        "the read is the admitted Mind's own carrier"
    );
}

/// One citation set costs one authority read per family: the batched reads resolve every named
/// artifact — present, absent or concealed — over a single transaction each, whatever the count,
/// and answer the same bodies the per-id reads do.
#[tokio::test]
async fn batched_citation_reads_share_one_admission_per_family() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let space = created.id.as_str();
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    ok(handle
        .knowledge_put(entry("ke_one", "fact one"), None, "kp-many-1")
        .await);
    ok(handle
        .knowledge_put(entry("ke_two", "fact two"), None, "kp-many-2")
        .await);
    ok(handle.ensure_subject(&subjects_ensure(space)).await);
    let record = value_of(&ok(handle
        .create_record(&record_create(space, "rec-many", "a cited memory"))
        .await));
    let record_id = record["result"]["record_id"]
        .as_str()
        .expect("a record id")
        .to_owned();

    let before = store.connection().transactions();
    let entries = ok(handle
        .knowledge_get_many(&["ke_one", "ke_missing", "ke_two"])
        .await);
    let records = ok(handle
        .get_records(&[record_id.clone(), "rec_missing".to_owned()])
        .await);
    assert_eq!(
        store.connection().transactions() - before,
        2,
        "one transaction per family, not one per cited item"
    );

    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.as_ref().map(|entry| entry.entry_id.as_str()))
            .collect::<Vec<_>>(),
        vec![Some("ke_one"), None, Some("ke_two")],
        "the answers stay aligned with the ids, and an absent id is the single read's absence"
    );
    assert!(records[0].is_some(), "the cited record reads");
    assert!(records[1].is_none(), "an absent record answers no body");
    let body = value_of(records[0].as_ref().expect("the record body"));
    assert_eq!(body["record"]["content"]["text"], "a cited memory");

    // The empty set opens no transaction at all.
    let before = store.connection().transactions();
    assert!(ok(handle.knowledge_get_many(&[]).await).is_empty());
    assert!(ok(handle.get_records(&[]).await).is_empty());
    assert_eq!(
        store.connection().transactions(),
        before,
        "an empty citation set reads nothing"
    );
}

/// The publisher's confinement is filesystem resolution: a target whose parent resolves
/// through a symlink inside the root to a destination outside it is refused, and the external
/// destination is never written.
#[tokio::test]
async fn the_public_publisher_refuses_a_target_that_resolves_outside_its_root() {
    let dir = TempDir::new().expect("temporary directory");
    let root = dir.path().join("journal");
    std::fs::create_dir_all(&root).expect("create the root");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).expect("create the escape destination");
    std::os::unix::fs::symlink(&outside, root.join("records")).expect("plant the symlink");

    let publisher = mindcore_runtime::journal_dir(&root);
    let escaped = publisher(&[json!({
        "path": "records/rec_symlink.md",
        "content": "escape through the link",
    })]);
    assert!(
        escaped.is_err(),
        "a target resolving outside the root is refused"
    );
    assert!(
        !outside.join("rec_symlink.md").exists(),
        "nothing was written at the external destination"
    );

    std::fs::create_dir_all(root.join("candidates")).expect("create the target parent");
    std::os::unix::fs::symlink(
        outside.join("planted.md"),
        root.join("candidates").join("rec_target.md"),
    )
    .expect("plant the target symlink");
    publisher(&[json!({
        "path": "candidates/rec_target.md",
        "content": "confined despite the target symlink",
    })])
    .expect("the rename replaces the symlink instead of following it");
    assert!(
        !outside.join("planted.md").exists(),
        "nothing was written through the target symlink"
    );
    let landed = std::fs::symlink_metadata(root.join("candidates").join("rec_target.md"))
        .expect("the target entry");
    assert!(
        landed.file_type().is_file(),
        "the target is a regular file after the rename, not the planted symlink"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("candidates").join("rec_target.md"))
            .expect("the target content"),
        "confined despite the target symlink"
    );

    publisher(&[json!({
        "path": "profiles/rec_confined.md",
        "content": "confined bytes",
    })])
    .expect("a genuinely confined target still publishes");
    assert_eq!(
        std::fs::read_to_string(root.join("profiles").join("rec_confined.md"))
            .expect("the confined target"),
        "confined bytes"
    );
}

/// OD-05 through the public facade: an anchor-less capture is refused by name and stores nothing,
/// and the same capture carrying `extensions.mindcore` is admitted.
#[tokio::test]
async fn an_anchorless_capture_is_refused_through_the_public_facade() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    let content = json!({ "text": "the gate is shut" });
    let unanchored = Capture {
        subject: SUBJECT,
        context: None,
        content: &content,
        occurred_at: None,
        kind_hint: None,
        idempotency_key: "cap-unanchored",
        extensions: None,
    };
    let reject = reject_of(handle.capture(&unanchored).await);
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str),
        Some(SOURCE_ANCHOR_REQUIRED),
        "the refusal names the missing source anchor"
    );
    let connection = store.connection();
    let candidates: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_candidates")
        .fetch_one(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("count candidates");
    assert_eq!(candidates, 0, "a refused capture stores nothing");
    assert_eq!(
        count_intents(&connection).await,
        0,
        "a refused capture writes no intent"
    );

    let candidate_id = capture_candidate(&handle, "cap-anchored", "the gate is shut").await;
    assert!(!candidate_id.is_empty(), "an anchored capture is admitted");
}

/// The Mind's own carrier is the one entry that may be updated without a source anchor.
#[tokio::test]
async fn the_carrier_update_keeps_source_anchor_unset() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    let carrier = ok(handle.knowledge_get(handle.carrier_entry_id(), None).await);
    assert!(
        carrier.source_anchor.is_none(),
        "the carrier has no source anchor"
    );
    let revision = carrier.revision.expect("the carrier has a revision");
    let mut next = carrier.clone();
    next.body.summary = Some("the carrier after one update".to_string());

    let written = ok(handle
        .knowledge_put_carrier(next, Some(revision), "kp-carrier")
        .await);
    assert!(
        written.entry.source_anchor.is_none(),
        "the carrier stays unanchored"
    );
    assert_eq!(
        written.entry.revision,
        Some(revision + 1),
        "the carrier update is one revision step"
    );
}

/// The carrier seam is not a payload exemption: a different entry id is refused.
#[tokio::test]
async fn the_carrier_seam_refuses_a_foreign_entry_id() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    let carrier = ok(handle.knowledge_get(handle.carrier_entry_id(), None).await);
    let mut foreign = carrier;
    foreign.entry_id = "ke_foreign".to_string();

    let reject = reject_of(
        handle
            .knowledge_put_carrier(foreign, None, "kp-foreign")
            .await,
    );
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert!(
        reject.message.contains("ke_foreign"),
        "the refusal names the entry it was given"
    );
}

/// The carrier seam refuses an anchored update: the carrier stays unanchored.
#[tokio::test]
async fn the_carrier_seam_refuses_an_anchored_update() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    let carrier = ok(handle.knowledge_get(handle.carrier_entry_id(), None).await);
    let mut anchored = carrier;
    anchored.source_anchor = Some(
        serde_json::from_value(json!({
            "schema_version": 1,
            "source_id": "docs/ke_carrier",
            "extensions": {"mindcore": {}},
        }))
        .expect("a valid source anchor"),
    );

    let reject = reject_of(
        handle
            .knowledge_put_carrier(anchored, None, "kp-anchored")
            .await,
    );
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert!(
        reject.message.contains("source_anchor"),
        "the refusal names the carrier's anchor invariant"
    );
}

/// The carrier seam preserves the stored entry type; a relabelled update is refused.
#[tokio::test]
async fn the_carrier_seam_refuses_a_relabelled_update() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    let carrier = ok(handle.knowledge_get(handle.carrier_entry_id(), None).await);
    let revision = carrier.revision.expect("the carrier has a revision");
    let mut relabelled = carrier;
    relabelled.entry_type = "fact".to_string();

    let reject = reject_of(
        handle
            .knowledge_put_carrier(relabelled, Some(revision), "kp-relabelled")
            .await,
    );
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert!(
        reject.message.contains("entry_type"),
        "the refusal names the carrier's preserved type"
    );
}

/// The public put still refuses an anchor-less character; the carrier route is the only way.
#[tokio::test]
async fn a_public_character_put_without_an_anchor_is_still_refused() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    let carrier = ok(handle.knowledge_get(handle.carrier_entry_id(), None).await);
    let revision = carrier.revision.expect("the carrier has a revision");
    let mut public = carrier;
    public.entry_type = "character".to_string();
    public.source_anchor = None;

    let reject = reject_of(
        handle
            .knowledge_put(public, Some(revision), "kp-public")
            .await,
    );
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str),
        Some(SOURCE_ANCHOR_REQUIRED),
        "the public path still names the missing source anchor"
    );
}

/// The registered carrier's shape is the stored row's, not a property of one method: the ordinary
/// public put cannot anchor or relabel it even with a valid Fact anchor and the current revision,
/// and the row — type, anchor, revision and cognition — stays exactly as it was.
#[tokio::test]
async fn a_public_anchored_put_cannot_reshape_the_carrier() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    let before = ok(handle.knowledge_get(handle.carrier_entry_id(), None).await);
    let mut reshaped = before.clone();
    reshaped.entry_type = "rule".to_string();
    reshaped.source_anchor = Some(
        serde_json::from_value(json!({
            "schema_version": 1,
            "source_id": "docs/ke_carrier",
            "extensions": {"mindcore": {}},
        }))
        .expect("a valid source anchor"),
    );

    let reject = reject_of(
        handle
            .knowledge_put(reshaped, before.revision, "kp-reshape")
            .await,
    );
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert!(
        reject.message.contains("registered carrier"),
        "the refusal names the stored carrier shape: {}",
        reject.message
    );

    let after = ok(handle.knowledge_get(handle.carrier_entry_id(), None).await);
    assert_eq!(
        serde_json::to_value(after).expect("the carrier serializes"),
        serde_json::to_value(before).expect("the carrier serializes"),
        "the refused put left the carrier's type, anchor, revision and cognition unchanged"
    );
}

mod frame_refusal {
    use super::*;
    use async_trait::async_trait;
    use chrono::DateTime;
    use mindcore_runtime::spoke::MemoryWorkflowBinding;
    use mindcore_spi::frame::{FrameAdmission, FrameDeps, FrameRequest, RuleReader, RuleSet};
    use mindcore_spi::knowledge::memory::MemoryDocumentStore;
    use mindcore_spi::{
        DocumentStore, RetrievalChannel, RetrievalInput, RetrievalResponse, RuleHead,
        RuleVersionFence, VisibleSet,
    };
    use mindcore_spi::{MindWorkflows, SpiMindWorkflows};
    use spoke_schemas::Principal;

    struct Unreachable;
    #[async_trait]
    impl RetrievalChannel for Unreachable {
        async fn search(&self, _: &str, _: &RetrievalInput) -> SpokeResult<RetrievalResponse> {
            panic!("a refused frame must not read candidates")
        }
    }
    #[async_trait]
    impl RuleReader for Unreachable {
        async fn read_rules(
            &self,
            _: &dyn DocumentStore,
            _: &str,
            _: &FrameAdmission,
            _: &dyn RuleVersionFence,
        ) -> SpokeResult<RuleSet> {
            panic!("a refused frame must not read rules")
        }
    }
    #[async_trait]
    impl RuleVersionFence for Unreachable {
        async fn head(&self, _: &str, _: &str) -> SpokeResult<Option<RuleHead>> {
            panic!("a refused frame must not read versions")
        }
    }

    #[derive(Default)]
    struct ProviderCounter(std::sync::atomic::AtomicUsize);

    #[async_trait]
    impl mindcore_spi::Embedder for ProviderCounter {
        fn identity(&self) -> Option<&mindcore_spi::EmbeddingIdentity> {
            None
        }
        async fn embed_batch(&self, _: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(SpiError::EmbeddingsUnavailable)
        }
    }

    #[async_trait]
    impl mindcore_spi::Reasoner for ProviderCounter {
        async fn reason_structured(
            &self,
            _: mindcore_spi::StructuredReasonRequest<'_>,
        ) -> Result<Value, SpiError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(SpiError::ReasonerUnavailable)
        }
    }
    struct FixedClock(DateTime<Utc>);
    impl mindcore_spi::frame::FrameClock for FixedClock {
        fn now(&self) -> DateTime<Utc> {
            self.0
        }
    }

    struct ManualClock(std::sync::Mutex<DateTime<Utc>>);
    impl mindcore_spi::frame::FrameClock for ManualClock {
        fn now(&self) -> DateTime<Utc> {
            *self.0.lock().unwrap()
        }
    }

    struct VerifiedSession(Arc<dyn mindcore_spi::frame::FrameSession>, bool);

    impl mindcore_spi::frame::FactAnchorVerifier for VerifiedSession {
        fn verify(&self, fact: &mindcore_spi::frame::RuleFact) -> Result<bool, SpiError> {
            let anchor = fact.source_anchor.as_ref().unwrap();
            if anchor["source_id"] == "unavailable-source" {
                return Err(SpiError::InvalidInput("source unavailable".into()));
            }
            let digest = blake3::hash(b"hello").to_hex().to_string();
            Ok(anchor["source_id"] == "source"
                && anchor["extensions"]["mindcore"]["span_digest"] == digest[..32])
        }
    }

    impl mindcore_spi::frame::MemoryAnchorVerifier for VerifiedSession {
        fn verify(
            &self,
            source_id: &str,
            span: &Value,
            body: &str,
            revision: u64,
        ) -> Result<bool, SpiError> {
            if self.1 {
                return Err(SpiError::InvalidInput("memory verifier failed".into()));
            }
            let source = "visible frame memory";
            Ok(source_id == "docs/frame-capture"
                && span == &json!({"start": 0, "end": source.len()})
                && body == source
                && revision == 1)
        }
    }

    /// The admission's snapshot carries this session's verifiers, so an anchor is checked against
    /// the admission it arrived with rather than the principal-wide session.
    struct VerifiedSnapshot<'a> {
        inner: Box<dyn mindcore_spi::frame::FrameSnapshot + 'a>,
        verifier: &'a VerifiedSession,
    }

    #[async_trait]
    impl mindcore_spi::frame::FrameSnapshot for VerifiedSnapshot<'_> {
        fn content(&self) -> &mindcore_spi::frame::FrameContent {
            self.inner.content()
        }

        fn fact_anchor_verifier(&self) -> Option<&dyn mindcore_spi::frame::FactAnchorVerifier> {
            Some(self.verifier)
        }

        fn memory_anchor_verifier(&self) -> Option<&dyn mindcore_spi::frame::MemoryAnchorVerifier> {
            Some(self.verifier)
        }

        async fn read_rules(&self) -> Result<RuleSet, SpiError> {
            self.inner.read_rules().await
        }

        async fn document_heads(&self) -> Result<Vec<(String, String)>, SpiError> {
            self.inner.document_heads().await
        }

        async fn search(&self, input: &RetrievalInput) -> Result<RetrievalResponse, SpiError> {
            self.inner.search(input).await
        }

        async fn recall(
            &self,
            request: &spoke_schemas::MemoryRecallRequest,
            query: Option<&mindcore_spi::VectorQuery>,
        ) -> Result<mindcore_spi::PageVectors, SpiError> {
            self.inner.recall(request, query).await
        }

        async fn revalidate_release(&self) -> Result<(), SpiError> {
            self.inner.revalidate_release().await
        }

        async fn revalidate_host_selections(
            &self,
            selections: &[mindcore_spi::routing::HostSelection],
        ) -> Result<(), SpiError> {
            self.inner.revalidate_host_selections(selections).await
        }
    }

    #[async_trait]
    impl mindcore_spi::frame::FrameSession for VerifiedSession {
        fn principal(&self) -> &Principal {
            self.0.principal()
        }
        async fn admit(
            &self,
            mind_id: &str,
        ) -> Result<Box<dyn mindcore_spi::frame::FrameSnapshot + '_>, SpiError> {
            Ok(Box::new(VerifiedSnapshot {
                inner: self.0.admit(mind_id).await?,
                verifier: self,
            }))
        }
    }

    struct MovingSession {
        inner: Arc<dyn mindcore_spi::frame::FrameSession>,
        connection: ConnectionHandle,
        sql: &'static str,
        admissions: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl mindcore_spi::frame::FrameSession for MovingSession {
        fn principal(&self) -> &Principal {
            self.inner.principal()
        }

        async fn admit(
            &self,
            mind_id: &str,
        ) -> Result<Box<dyn mindcore_spi::frame::FrameSnapshot + '_>, SpiError> {
            if self
                .admissions
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                == 1
            {
                sqlx::query(self.sql)
                    .bind(mind_id)
                    .execute(&mut *self.connection.acquire().await.expect("conn"))
                    .await
                    .unwrap();
            }
            self.inner.admit(mind_id).await
        }
    }

    /// Revokes the Mind's knowledge grant after the release window's own admission and after
    /// every earlier comparison has read its inputs: only the served read set can stop the frame.
    struct RevokingSession {
        inner: Arc<dyn mindcore_spi::frame::FrameSession>,
        connection: ConnectionHandle,
        principal: String,
        admissions: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl mindcore_spi::frame::FrameSession for RevokingSession {
        fn principal(&self) -> &Principal {
            self.inner.principal()
        }

        async fn admit(
            &self,
            mind_id: &str,
        ) -> Result<Box<dyn mindcore_spi::frame::FrameSnapshot + '_>, SpiError> {
            let snapshot = self.inner.admit(mind_id).await?;
            if self
                .admissions
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                == 1
            {
                return Ok(Box::new(RevokingSnapshot {
                    inner: snapshot,
                    connection: &self.connection,
                    mind: mind_id.to_owned(),
                    principal: &self.principal,
                }));
            }
            Ok(snapshot)
        }
    }

    struct RevokingSnapshot<'a> {
        inner: Box<dyn mindcore_spi::frame::FrameSnapshot + 'a>,
        connection: &'a ConnectionHandle,
        mind: String,
        principal: &'a str,
    }

    #[async_trait]
    impl mindcore_spi::frame::FrameSnapshot for RevokingSnapshot<'_> {
        fn content(&self) -> &mindcore_spi::frame::FrameContent {
            self.inner.content()
        }

        async fn read_rules(&self) -> Result<RuleSet, SpiError> {
            self.inner.read_rules().await
        }

        async fn document_heads(&self) -> Result<Vec<(String, String)>, SpiError> {
            let heads = self.inner.document_heads().await?;
            // The last check before the release checkpoint; a revocation landing here is what
            // the served read set must catch, since no earlier comparison reads the grant again.
            sqlx::query(
                "UPDATE memory_grants SET revoked_at = '2020-01-01T00:00:00Z' \
                 WHERE space_id = ? AND principal_id = ? AND capabilities_json LIKE '%knowledge_read%'",
            )
            .bind(&self.mind)
            .bind(self.principal)
            .execute(&mut *self.connection.acquire().await.expect("conn"))
            .await
            .unwrap();
            Ok(heads)
        }

        async fn search(
            &self,
            input: &mindcore_spi::RetrievalInput,
        ) -> Result<mindcore_spi::RetrievalResponse, SpiError> {
            self.inner.search(input).await
        }

        async fn recall(
            &self,
            request: &spoke_schemas::MemoryRecallRequest,
            query: Option<&mindcore_spi::VectorQuery>,
        ) -> Result<mindcore_spi::PageVectors, SpiError> {
            self.inner.recall(request, query).await
        }

        async fn revalidate_release(&self) -> Result<(), SpiError> {
            self.inner.revalidate_release().await
        }

        async fn revalidate_host_selections(
            &self,
            selections: &[mindcore_spi::routing::HostSelection],
        ) -> Result<(), SpiError> {
            self.inner.revalidate_host_selections(selections).await
        }
    }

    /// Retires the frame document's disclosure after the release window's own admission, so the
    /// admitted read set moves after every earlier comparison has run.
    struct RetiringSession {
        inner: Arc<dyn mindcore_spi::frame::FrameSession>,
        connection: ConnectionHandle,
        collection: String,
        entry_id: String,
        admissions: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl mindcore_spi::frame::FrameSession for RetiringSession {
        fn principal(&self) -> &Principal {
            self.inner.principal()
        }

        async fn admit(
            &self,
            mind_id: &str,
        ) -> Result<Box<dyn mindcore_spi::frame::FrameSnapshot + '_>, SpiError> {
            let snapshot = self.inner.admit(mind_id).await?;
            if self
                .admissions
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                == 1
            {
                return Ok(Box::new(RetiringSnapshot {
                    inner: snapshot,
                    connection: &self.connection,
                    collection: &self.collection,
                    entry_id: &self.entry_id,
                }));
            }
            Ok(snapshot)
        }
    }

    struct RetiringSnapshot<'a> {
        inner: Box<dyn mindcore_spi::frame::FrameSnapshot + 'a>,
        connection: &'a ConnectionHandle,
        collection: &'a str,
        entry_id: &'a str,
    }

    #[async_trait]
    impl mindcore_spi::frame::FrameSnapshot for RetiringSnapshot<'_> {
        fn content(&self) -> &mindcore_spi::frame::FrameContent {
            self.inner.content()
        }

        async fn read_rules(&self) -> Result<RuleSet, SpiError> {
            self.inner.read_rules().await
        }

        async fn document_heads(&self) -> Result<Vec<(String, String)>, SpiError> {
            let heads = self.inner.document_heads().await?;
            sqlx::query(
                "UPDATE knowledge_entries SET revoked_at = '2020-01-01T00:00:00Z' \
                 WHERE collection = ? AND entry_id = ?",
            )
            .bind(self.collection)
            .bind(self.entry_id)
            .execute(&mut *self.connection.acquire().await.expect("conn"))
            .await
            .unwrap();
            Ok(heads)
        }

        async fn search(
            &self,
            input: &mindcore_spi::RetrievalInput,
        ) -> Result<mindcore_spi::RetrievalResponse, SpiError> {
            self.inner.search(input).await
        }

        async fn recall(
            &self,
            request: &spoke_schemas::MemoryRecallRequest,
            query: Option<&mindcore_spi::VectorQuery>,
        ) -> Result<mindcore_spi::PageVectors, SpiError> {
            self.inner.recall(request, query).await
        }

        async fn revalidate_release(&self) -> Result<(), SpiError> {
            self.inner.revalidate_release().await
        }

        async fn revalidate_host_selections(
            &self,
            selections: &[mindcore_spi::routing::HostSelection],
        ) -> Result<(), SpiError> {
            self.inner.revalidate_host_selections(selections).await
        }
    }

    struct FillingSession {
        inner: Arc<dyn mindcore_spi::frame::FrameSession>,
        connection: ConnectionHandle,
        hash: String,
        record_id: String,
        revision: u64,
        admissions: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl mindcore_spi::frame::FrameSession for FillingSession {
        fn principal(&self) -> &Principal {
            self.inner.principal()
        }
        async fn admit(
            &self,
            mind_id: &str,
        ) -> Result<Box<dyn mindcore_spi::frame::FrameSnapshot + '_>, SpiError> {
            if self
                .admissions
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                == 1
            {
                ok(mindcore_sqlite::vectors::upsert_record_vector(
                    &mut *self.connection.acquire().await.expect("conn"),
                    &self.record_id,
                    &self.hash,
                    self.revision,
                    &[0.0, 1.0],
                )
                .await);
            }
            self.inner.admit(mind_id).await
        }
    }

    struct PublishingSession {
        inner: Arc<dyn mindcore_spi::frame::FrameSession>,
        documents: Arc<dyn DocumentStore>,
        attempt: mindcore_spi::knowledge::AttemptCredential,
        candidate: mindcore_spi::knowledge::StagedCandidate,
        admissions: std::sync::atomic::AtomicUsize,
        after_admission: bool,
    }

    #[async_trait]
    impl mindcore_spi::frame::FrameSession for PublishingSession {
        fn principal(&self) -> &Principal {
            self.inner.principal()
        }

        async fn admit(
            &self,
            mind_id: &str,
        ) -> Result<Box<dyn mindcore_spi::frame::FrameSnapshot + '_>, SpiError> {
            let move_head = self
                .admissions
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                == 1;
            if move_head && !self.after_admission {
                self.documents
                    .publish(&self.attempt, &self.candidate)
                    .await
                    .unwrap();
            }
            let snapshot = self.inner.admit(mind_id).await?;
            if move_head && self.after_admission {
                self.documents
                    .publish(&self.attempt, &self.candidate)
                    .await
                    .unwrap();
            }
            Ok(snapshot)
        }
    }

    struct Reverse;
    impl mindcore_spi::RetrievalMod for Reverse {
        fn id(&self) -> &str {
            "reverse"
        }

        fn modify(
            &self,
            _: &mindcore_spi::frame::RetrievalModContext<'_>,
            candidates: &[mindcore_spi::frame_binding::FrameItem],
        ) -> Vec<mindcore_spi::frame_binding::FrameItem> {
            candidates.iter().rev().cloned().collect()
        }
    }

    struct Inject;
    impl mindcore_spi::RetrievalMod for Inject {
        fn id(&self) -> &str {
            "inject"
        }

        fn modify(
            &self,
            _: &mindcore_spi::frame::RetrievalModContext<'_>,
            _: &[mindcore_spi::frame_binding::FrameItem],
        ) -> Vec<mindcore_spi::frame_binding::FrameItem> {
            vec![mindcore_spi::frame_binding::FrameItem::Knowledge {
                collection: "foreign".into(),
                entry_id: "foreign".into(),
                section_id: "foreign".into(),
                source_id: None,
                quote_span: None,
                version: None,
            }]
        }
    }

    #[tokio::test]
    async fn process_frame() {
        let Ok(root) = std::env::var("MINDCORE_FRAME_TEST_ROOT") else {
            return;
        };
        let mind = std::env::var("MINDCORE_FRAME_TEST_MIND").unwrap();
        let now = DateTime::parse_from_rfc3339(&std::env::var("MINDCORE_FRAME_TEST_NOW").unwrap())
            .unwrap()
            .with_timezone(&Utc);
        let authorization_time =
            DateTime::parse_from_rfc3339(&std::env::var("MINDCORE_FRAME_TEST_AUTH_NOW").unwrap())
                .unwrap()
                .with_timezone(&Utc);
        fn copy_dir(src: &std::path::Path, dst: &std::path::Path) {
            std::fs::create_dir_all(dst).unwrap();
            for entry in std::fs::read_dir(src).unwrap() {
                let entry = entry.unwrap();
                let ty = entry.file_type().unwrap();
                let to = dst.join(entry.file_name());
                if ty.is_dir() {
                    copy_dir(&entry.path(), &to);
                } else {
                    std::fs::copy(entry.path(), to).unwrap();
                }
            }
        }
        // Snapshot the authority root into a child-owned temp dir so the child process can open
        // `ReadWrite` without contending on the parent's companion writer lock.
        let child_root = TempDir::new().unwrap();
        copy_dir(
            &std::path::Path::new(&root).join("tenants"),
            &child_root.path().join("tenants"),
        );
        let authorities = Arc::new(ok(mindcore_sqlite::TenantAuthorities::open(
            child_root.path().join("tenants"),
        )
        .await));
        let authority = ok(authorities.for_tenant("acme").await);
        let store = MindStore::from_tenant(
            &authority,
            mindcore_runtime::HostServices::single_threaded(),
        );
        let repos = Arc::new(mindcore_runtime::spoke::entry::TenantRepos::new(
            authorities,
        ));
        let owner: Principal = serde_json::from_value(json!({
            "principal_id": OWNER, "extensions": {"mindcore": {"tenant": "acme"}}
        }))
        .unwrap();
        let handle = ok(Mind::open_authenticated_with_clock(
            &store,
            owner,
            &mind,
            &repos,
            Arc::new(FixedClock(authorization_time)),
        )
        .await);
        let collection = mindcore_sqlite::minds::knowledge_collection_of(&MindId::new(&mind));
        let admission = FrameAdmission::default();
        let documents = MemoryDocumentStore::default();
        let deps = FrameDeps {
            retrieval: &Unreachable,
            rule_reader: &Unreachable,
            admission: &admission,
            freshness: &Unreachable,
            documents: &documents,
        };
        let request = FrameRequest {
            mind_id: &mind,
            memory: serde_json::from_value(json!({
                "space_id": mind, "subject_id": SUBJECT,
                "selection": {"mode": "subject_all"}, "budget": {"max_items": 10}
            }))
            .unwrap(),
            counterparty_id: "other",
            scene_ctx: "scene",
            collection: &collection,
            retrieval: RetrievalInput {
                text: "visible frame".into(),
                query: None,
                k: 10,
                per_document_cap: 10,
                visible: VisibleSet::new(),
            },
            budget: 1000,
            min_reserve: 0,
            tokenizer: str::len,
            host_ext: Default::default(),
            watermark: None,
        };
        let frame = ok(handle.assemble_mind_frame(&request, &deps, now, None).await);
        println!("FRAME_BYTES={}", serde_json::to_string(&frame).unwrap());
    }

    #[tokio::test]
    async fn facade_refuses_before_caller_supplied_dependencies() {
        let (_dir, store) = fixture().await;
        let created = ok(minds::create(&store, &request(OWNER)).await);
        let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &created.id).await);
        let document_store = MemoryDocumentStore::default();
        let admission = FrameAdmission::default();
        let deps = FrameDeps {
            retrieval: &Unreachable,
            rule_reader: &Unreachable,
            admission: &admission,
            freshness: &Unreachable,
            documents: &document_store,
        };
        let now = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut request = FrameRequest {
            mind_id: created.id.as_str(),
            memory: serde_json::from_value(json!({
                "space_id": created.id.as_str(),
                "subject_id": "subject",
                "selection": { "mode": "shared_only" },
                "budget": { "max_items": 1 }
            }))
            .unwrap(),
            counterparty_id: "counterparty",
            scene_ctx: "scene",
            collection: "collection",
            retrieval: RetrievalInput {
                text: "query".into(),
                query: None,
                k: 1,
                per_document_cap: 1,
                visible: VisibleSet::new(),
            },
            budget: 100,
            min_reserve: 0,
            tokenizer: str::len,
            host_ext: Default::default(),
            watermark: None,
        };
        assert_eq!(
            reject_code(handle.assemble_mind_frame(&request, &deps, now, None).await),
            SpokeRejectCode::CapabilityPortMissing
        );
        let workflows =
            SpiMindWorkflows::new(MemoryWorkflowBinding::new(store.connection(), false));
        let owner: Principal =
            serde_json::from_value(json!({"principal_id": OWNER, "extensions": {}})).unwrap();
        let outsider: Principal =
            serde_json::from_value(json!({"principal_id": "caller_else", "extensions": {}}))
                .unwrap();
        assert!(matches!(
            workflows.assemble_mind_frame(&owner, &request, &deps, now, None).await,
            Err(SpiError::Settlement(refusal)) if refusal.code == SpokeRejectCode::CapabilityPortMissing
        ));
        assert!(matches!(
            workflows.assemble_mind_frame(&outsider, &request, &deps, now, None).await,
            Err(SpiError::Settlement(refusal)) if refusal.code == SpokeRejectCode::NotAuthorized
        ));
        request.memory = serde_json::from_value(json!({
            "space_id": "different_mind",
            "subject_id": "subject",
            "selection": { "mode": "shared_only" },
            "budget": { "max_items": 1 }
        }))
        .unwrap();
        assert!(matches!(
            workflows
                .assemble_mind_frame(&owner, &request, &deps, now, None)
                .await,
            Err(SpiError::InvalidInput(_))
        ));
    }

    #[cfg(feature = "serving")]
    #[tokio::test]
    async fn authenticated_entries_return_memory_and_knowledge() {
        use mindcore_spi::frame_binding::FrameItem;
        use mindcore_spi::knowledge::{DocumentRef, StageRequest};

        let dir = TempDir::new().unwrap();
        let authorities = Arc::new(ok(mindcore_sqlite::TenantAuthorities::open(
            dir.path().join("tenants"),
        )
        .await));
        let authority = ok(authorities.for_tenant("acme").await);
        let store = MindStore::from_tenant(
            &authority,
            mindcore_runtime::HostServices::single_threaded(),
        );
        let created = ok(minds::create(&store, &request(OWNER)).await);
        // The same caller owns a second Mind; the handle for `created` must refuse its frames.
        let sibling = ok(minds::create(&store, &request(OWNER)).await);
        let foreign = ok(minds::create(&store, &request("foreign_owner")).await);
        ensure_subject(&store, created.id.as_str()).await;
        let repos = Arc::new(mindcore_runtime::spoke::entry::TenantRepos::new(
            authorities.clone(),
        ));
        let owner: Principal = serde_json::from_value(json!({
            "principal_id": OWNER, "extensions": {"mindcore": {"tenant": "acme"}}
        }))
        .unwrap();
        let now = Utc::now();
        let clock = Arc::new(ManualClock(std::sync::Mutex::new(now)));
        let handle = ok(Mind::open_authenticated_with_clock(
            &store,
            owner.clone(),
            created.id.as_str(),
            &repos,
            clock.clone(),
        )
        .await)
        .with_journal_publisher(journal_dir(dir.path()));
        let candidate = capture_candidate(&handle, "frame-capture", "visible frame memory").await;
        ok(handle.review(&candidate, &promote(), "frame-review").await);
        let providers = Arc::new(ProviderCounter::default());
        let handle = handle.with_providers(MindProviders {
            embedder: Some(providers.clone()),
            reasoner: Some(providers.clone()),
            ..MindProviders::default()
        });

        let collection = mindcore_sqlite::minds::knowledge_collection_of(&created.id);
        let documents = ok(repos.for_tenant("acme").await);
        let doc = DocumentRef {
            collection: collection.clone(),
            entry_id: "frame.doc".into(),
        };
        let attempt = documents.begin_attempt().await.unwrap();
        let staged = documents.stage(StageRequest {
            document: &doc, path: "docs/frame.md",
            bytes: b"---\ncanonical_path: docs/frame.md\nsummary: Frame\n---\n\n# Frame\n\n## Rule {#rule kind=rule}\n\nKeep this.\n\n## Note {#note kind=note}\n\nvisible frame knowledge\n",
            expected_base: None, attempt: &attempt,
        }).await.unwrap();
        documents.publish(&attempt, &staged).await.unwrap();
        // The document's own disclosure record: the frame's layered read set names it, so a
        // retirement between admission and release is observable at the release checkpoint.
        let mut lease = authority.connection.acquire().await.unwrap();
        let mut tx = lease.transaction().await.unwrap();
        match mindcore_sqlite::write_entry(
            &mut tx,
            &collection,
            KnowledgeEntry {
                adoption_anchor: None,
                body: KnowledgeEntryBody::default(),
                canonical_name: KnowledgeEntryCanonicalName::try_from("frame.doc".to_owned())
                    .expect("a canonical name"),
                created_at: None,
                disclosure: None,
                entry_id: "frame.doc".to_owned(),
                entry_type: "spec".to_owned(),
                extensions: Default::default(),
                modules: Default::default(),
                owner: None,
                revision: None,
                schema_version: std::num::NonZeroU64::new(1).expect("a non-zero schema"),
                source_anchor: None,
                status: "confirmed".to_owned(),
                updated_at: None,
            },
            None,
        )
        .await
        {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("the disclosure row: {reject:?}"),
        }
        tx.commit().await.unwrap();
        // The handle owns one connection: the frame assembly's own admission waits for this lease,
        // so the disclosure write has to give it back before the frame runs.
        drop(lease);
        ok(
            mindcore_runtime::spoke::entry::catchup::catch_up_collection(
                &authority.connection,
                documents.as_ref(),
                &collection,
            )
            .await,
        );
        let foreign_doc = DocumentRef {
            collection: mindcore_sqlite::minds::knowledge_collection_of(&foreign.id),
            entry_id: "private.doc".into(),
        };
        let foreign_attempt = documents.begin_attempt().await.unwrap();
        let foreign_staged = documents.stage(StageRequest {
            document: &foreign_doc,
            path: "docs/private.md",
            bytes: b"---\ncanonical_path: docs/private.md\nsummary: Private\n---\n\n# Private\n\n## Secret {#secret kind=rule}\n\nPrivate rule.\n",
            expected_base: None,
            attempt: &foreign_attempt,
        }).await.unwrap();
        documents
            .publish(&foreign_attempt, &foreign_staged)
            .await
            .unwrap();

        let admission = FrameAdmission::default();
        let documents_stub = MemoryDocumentStore::default();
        let deps = FrameDeps {
            retrieval: &Unreachable,
            rule_reader: &Unreachable,
            admission: &admission,
            freshness: &Unreachable,
            documents: &documents_stub,
        };
        let mut frame_request = FrameRequest {
            mind_id: created.id.as_str(),
            memory: serde_json::from_value(json!({
                "space_id": created.id.as_str(), "subject_id": SUBJECT,
                "selection": {"mode": "subject_all"}, "budget": {"max_items": 10}
            }))
            .unwrap(),
            counterparty_id: "other",
            scene_ctx: "scene",
            collection: &collection,
            retrieval: RetrievalInput {
                text: "visible frame".into(),
                query: None,
                k: 10,
                per_document_cap: 10,
                visible: VisibleSet::new(),
            },
            budget: 1000,
            min_reserve: 0,
            tokenizer: str::len,
            host_ext: Default::default(),
            watermark: None,
        };
        let frame = ok(handle
            .assemble_mind_frame(&frame_request, &deps, now, None)
            .await);
        assert!(frame
            .m1
            .iter()
            .any(|rule| rule.section_id.as_deref() == Some("rule")));
        assert!(frame.m2.iter().any(
            |item| matches!(item, FrameItem::Knowledge { section_id, .. } if section_id == "note")
        ));
        assert!(!frame
            .m2
            .iter()
            .any(|item| matches!(item, FrameItem::Memory { .. })));
        assert!(frame
            .completeness_flags
            .unanchored
            .contains(&frame.watermark.memory_snapshot[0].0));
        assert_eq!(frame.watermark.memory_snapshot.len(), 1);

        // The SPOKE frame tool is the same assembly over the same inputs: one frame, and the same
        // `host_ext` audit as the in-process call.
        let mut tool_arguments = json!({
            "mind_id": created.id.as_str(),
            "memory": {
                "space_id": created.id.as_str(), "subject_id": SUBJECT,
                "selection": {"mode": "subject_all"}, "budget": {"max_items": 10}
            },
            "counterparty_id": "other",
            "scene_ctx": "scene",
            "collection": collection,
            "retrieval": {
                "text": "visible frame",
                "k": 10,
                "per_document_cap": 10
            },
            "budget": 1000,
            "now": now.to_rfc3339(),
        });
        let tool_frame = ok(mindcore_runtime::frame_tool::assemble(
            &owner,
            &repos,
            &store.connection(),
            false,
            tool_arguments.clone(),
        )
        .await);
        assert_eq!(
            serde_json::to_value(&frame).unwrap(),
            tool_frame,
            "the tool answers the in-process frame"
        );
        let facade_frame = ok(handle.assemble_frame(tool_arguments.clone()).await);
        assert_eq!(
            facade_frame, tool_frame,
            "the Mind facade answers the tool frame"
        );
        let frame_arguments = tool_arguments.clone();

        tool_arguments["host_ext"] = json!({ "correlation_id": "frame-parity" });
        let with_ext = ok(mindcore_runtime::frame_tool::assemble(
            &owner,
            &repos,
            &store.connection(),
            false,
            tool_arguments.clone(),
        )
        .await);
        frame_request
            .host_ext
            .insert("correlation_id".to_owned(), json!("frame-parity"));
        let in_process_with_ext = ok(handle
            .assemble_mind_frame(&frame_request, &deps, now, None)
            .await);
        frame_request.host_ext.clear();
        assert_eq!(
            serde_json::to_value(&in_process_with_ext).unwrap(),
            with_ext,
            "a host extension key travels unchanged through both forms"
        );
        assert_eq!(with_ext["host_ext_keys"], json!(["correlation_id"]));

        tool_arguments["host_ext"] = json!({ "decision_bearing": "x" });
        match mindcore_runtime::frame_tool::assemble(
            &owner,
            &repos,
            &store.connection(),
            false,
            tool_arguments,
        )
        .await
        {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
                assert!(
                    reject.message.contains("HOST_EXT_DECISION_BEARING"),
                    "the in-process audit's named refusal: {}",
                    reject.message
                );
            }
            SpokeResult::Ok(_) => panic!("a decision-bearing host_ext key must refuse"),
        }

        let binding = MemoryWorkflowBinding::new(store.connection(), false);
        let absent_binding = MemoryWorkflowBinding::new(store.connection(), false);
        let failing_binding = MemoryWorkflowBinding::new(store.connection(), false);
        let serve = ok(mindcore_runtime::MindcoreServe::new(
            store,
            authorities,
            repos,
            false,
            |_| Ok(()),
        ));
        let session = ok(serve
            .frame_session_for_authenticated_principal_with_clock(owner.clone(), clock.clone())
            .await);
        assert!(matches!(
            session.admit(foreign.id.as_str()).await,
            Err(SpiError::Settlement(refusal)) if refusal.code == SpokeRejectCode::NotAuthorized
        ));
        let absent = SpiMindWorkflows::new(absent_binding).with_frame_session(session.clone());
        let direct_unverified = absent
            .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_vec(&frame).unwrap(),
            serde_json::to_vec(&direct_unverified).unwrap()
        );
        frame_request.watermark = Some(frame.watermark.clone());
        let replay = absent
            .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_vec(&frame).unwrap(),
            serde_json::to_vec(&replay).unwrap()
        );
        let expiry = now + chrono::Duration::seconds(10);
        sqlx::query("UPDATE memory_grants SET expires_at = ? WHERE space_id = ?")
            .bind(expiry.to_rfc3339())
            .bind(created.id.as_str())
            .execute(&mut *authority.connection.acquire().await.expect("conn"))
            .await
            .unwrap();
        frame_request.watermark = None;
        let before_expiry = absent
            .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
            .await
            .unwrap();
        // WP2-QC-01: the JSON entry reads the same trusted clock as the typed entry. The replay
        // `now` below never changes; only the handle's injected authorization clock moves.
        let expiry_arguments = json!({
            "mind_id": created.id.as_str(),
            "memory": {
                "space_id": created.id.as_str(), "subject_id": SUBJECT,
                "selection": {"mode": "subject_all"}, "budget": {"max_items": 10}
            },
            "counterparty_id": "other",
            "scene_ctx": "scene",
            "collection": collection,
            "retrieval": {
                "text": "visible frame",
                "k": 10,
                "per_document_cap": 10
            },
            "budget": 1000,
            "now": now.to_rfc3339(),
        });
        let json_before = ok(handle.assemble_frame(expiry_arguments.clone()).await);
        assert_eq!(
            serde_json::to_value(&before_expiry).unwrap(),
            json_before,
            "the JSON entry keeps the trusted clock's before-expiry decision"
        );
        for authorization_time in [now, now + chrono::Duration::seconds(5)] {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "frame_refusal::process_frame", "--nocapture"])
                .env("MINDCORE_FRAME_TEST_ROOT", dir.path())
                .env("MINDCORE_FRAME_TEST_MIND", created.id.as_str())
                .env("MINDCORE_FRAME_TEST_NOW", now.to_rfc3339())
                .env(
                    "MINDCORE_FRAME_TEST_AUTH_NOW",
                    authorization_time.to_rfc3339(),
                )
                .output()
                .unwrap();
            assert!(
                child.status.success(),
                "{}",
                String::from_utf8_lossy(&child.stderr)
            );
            let output = String::from_utf8(child.stdout).unwrap();
            let bytes = output
                .split("FRAME_BYTES=")
                .nth(1)
                .unwrap()
                .lines()
                .next()
                .unwrap();
            assert_eq!(
                bytes.as_bytes(),
                serde_json::to_vec(&before_expiry).unwrap()
            );
        }
        frame_request.watermark = Some(before_expiry.watermark.clone());
        *clock.0.lock().unwrap() = now + chrono::Duration::seconds(5);
        let repeated = absent
            .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_vec(&before_expiry).unwrap(),
            serde_json::to_vec(&repeated).unwrap()
        );
        let handle_replay = ok(handle
            .assemble_mind_frame(&frame_request, &deps, now, None)
            .await);
        assert_eq!(
            serde_json::to_vec(&before_expiry).unwrap(),
            serde_json::to_vec(&handle_replay).unwrap()
        );
        *clock.0.lock().unwrap() = expiry + chrono::Duration::seconds(1);
        assert!(matches!(
            absent.assemble_mind_frame(&owner, &frame_request, &deps, now, None).await,
            Err(SpiError::Settlement(refusal)) if refusal.code == SpokeRejectCode::NotAuthorized
        ));
        assert!(matches!(
            handle.assemble_mind_frame(&frame_request, &deps, now, None).await,
            SpokeResult::Reject(refusal) if refusal.code == SpokeRejectCode::NotAuthorized
        ));
        assert!(matches!(
            handle.assemble_frame(expiry_arguments.clone()).await,
            SpokeResult::Reject(refusal) if refusal.code == SpokeRejectCode::NotAuthorized
        ));
        let watermark = frame_request.watermark.take();
        assert!(matches!(
            absent.assemble_mind_frame(&owner, &frame_request, &deps, now, None).await,
            Err(SpiError::Settlement(refusal)) if refusal.code == SpokeRejectCode::NotAuthorized
        ));
        frame_request.watermark = watermark;
        *clock.0.lock().unwrap() = now;
        sqlx::query("UPDATE memory_grants SET revoked_at = ? WHERE space_id = ?")
            .bind(now.to_rfc3339())
            .bind(created.id.as_str())
            .execute(&mut *authority.connection.acquire().await.expect("conn"))
            .await
            .unwrap();
        assert!(matches!(
            absent.assemble_mind_frame(&owner, &frame_request, &deps, now, None).await,
            Err(SpiError::Settlement(refusal)) if refusal.code == SpokeRejectCode::NotAuthorized
        ));
        sqlx::query(
            "UPDATE memory_grants SET expires_at = NULL, revoked_at = NULL WHERE space_id = ?",
        )
        .bind(created.id.as_str())
        .execute(&mut *authority.connection.acquire().await.expect("conn"))
        .await
        .unwrap();
        frame_request.watermark = Some(frame.watermark.clone());
        frame_request.watermark.as_mut().unwrap().knowledge_rev += 1;
        assert!(matches!(
            absent.assemble_mind_frame(&owner, &frame_request, &deps, now, None).await,
            Err(SpiError::Settlement(refusal)) if refusal.code == SpokeRejectCode::RevisionConflict
        ));
        frame_request.watermark = None;
        for (sql, budget) in [
            (
                "UPDATE knowledge_rev SET rev = rev + 1 WHERE id = 1 AND ? IS NOT NULL",
                1000,
            ),
            (
                "UPDATE knowledge_rev SET rev = rev + 1 WHERE id = 1 AND ? IS NOT NULL",
                1,
            ),
            (
                "UPDATE memory_grants SET revision = revision + 1 WHERE space_id = ?",
                1000,
            ),
            (
                "UPDATE memory_grants SET revision = revision + 1 WHERE space_id = ?",
                1,
            ),
            (
                "UPDATE memory_grants SET revoked_at = '2020-01-01T00:00:00Z' WHERE space_id = ?",
                1000,
            ),
            (
                "UPDATE memory_grants SET revoked_at = '2020-01-01T00:00:00Z' WHERE space_id = ?",
                1,
            ),
        ] {
            frame_request.budget = budget;
            let moving = SpiMindWorkflows::new(MemoryWorkflowBinding::new(
                authority.connection.clone(),
                false,
            ))
            .with_frame_session(Arc::new(MovingSession {
                inner: session.clone(),
                connection: authority.connection.clone(),
                sql,
                admissions: std::sync::atomic::AtomicUsize::new(0),
            }));
            assert!(moving
                .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
                .await
                .is_err());
            sqlx::query("UPDATE memory_grants SET revoked_at = NULL WHERE space_id = ?")
                .bind(created.id.as_str())
                .execute(&mut *authority.connection.acquire().await.expect("conn"))
                .await
                .unwrap();
        }
        frame_request.budget = 1000;
        let releasing = SpiMindWorkflows::new(MemoryWorkflowBinding::new(
            authority.connection.clone(),
            false,
        ))
        .with_frame_session(Arc::new(RevokingSession {
            inner: session.clone(),
            connection: authority.connection.clone(),
            principal: owner.principal_id.as_str().to_owned(),
            admissions: std::sync::atomic::AtomicUsize::new(0),
        }));
        assert!(matches!(
            releasing.assemble_mind_frame(&owner, &frame_request, &deps, now, None).await,
            Err(SpiError::Settlement(refusal)) if refusal.code == SpokeRejectCode::NotAuthorized
        ));
        assert!(
            frame
                .m1
                .iter()
                .any(|rule| rule.section_id.as_deref() == Some("rule")),
            "the refused frame would have released a rule body"
        );
        sqlx::query("UPDATE memory_grants SET revoked_at = NULL WHERE space_id = ?")
            .bind(created.id.as_str())
            .execute(&mut *authority.connection.acquire().await.expect("conn"))
            .await
            .unwrap();

        // A single document that loses its disclosure between admission and release moves the
        // frame's admitted read set, so the release refuses with no rule body.
        let retiring = SpiMindWorkflows::new(MemoryWorkflowBinding::new(
            authority.connection.clone(),
            false,
        ))
        .with_frame_session(Arc::new(RetiringSession {
            inner: session.clone(),
            connection: authority.connection.clone(),
            collection: collection.clone(),
            entry_id: "frame.doc".to_owned(),
            admissions: std::sync::atomic::AtomicUsize::new(0),
        }));
        assert!(matches!(
            retiring.assemble_mind_frame(&owner, &frame_request, &deps, now, None).await,
            Err(SpiError::Settlement(refusal)) if refusal.code == SpokeRejectCode::RevisionConflict
        ));
        assert!(
            frame
                .m1
                .iter()
                .any(|rule| rule.section_id.as_deref() == Some("rule")),
            "the refused frame would have released a rule body"
        );
        sqlx::query(
            "UPDATE knowledge_entries SET revoked_at = NULL WHERE collection = ? AND entry_id = ?",
        )
        .bind(collection.as_str())
        .bind("frame.doc")
        .execute(&mut *authority.connection.acquire().await.expect("conn"))
        .await
        .unwrap();
        let new_doc = DocumentRef {
            collection: collection.clone(),
            entry_id: "unprojected.doc".into(),
        };
        let attempt = documents.begin_attempt().await.unwrap();
        let candidate = documents.stage(StageRequest {
            document: &new_doc,
            path: "docs/unprojected.md",
            bytes: b"---\ncanonical_path: docs/unprojected.md\nsummary: Unprojected\n---\n\n# Unprojected\n",
            expected_base: None,
            attempt: &attempt,
        }).await.unwrap();
        frame_request.budget = 1000;
        let moving = SpiMindWorkflows::new(MemoryWorkflowBinding::new(
            authority.connection.clone(),
            false,
        ))
        .with_frame_session(Arc::new(PublishingSession {
            inner: session.clone(),
            documents: documents.clone(),
            attempt,
            candidate,
            after_admission: true,
            admissions: std::sync::atomic::AtomicUsize::new(0),
        }));
        assert!(matches!(
            moving.assemble_mind_frame(&owner, &frame_request, &deps, now, None).await,
            Err(SpiError::Settlement(refusal)) if refusal.code == SpokeRejectCode::RevisionConflict
        ));
        ok(
            mindcore_runtime::spoke::entry::catchup::catch_up_collection(
                &authority.connection,
                documents.as_ref(),
                &collection,
            )
            .await,
        );
        for (version, budget) in [(1, 1000), (2, 1)] {
            let attempt = documents.begin_attempt().await.unwrap();
            let candidate = documents.stage(StageRequest {
                document: &doc,
                path: "docs/frame.md",
                bytes: b"---\ncanonical_path: docs/frame.md\nsummary: Frame\n---\n\n# Frame\n\n## Rule {#rule kind=rule}\n\nKeep this.\n\n## Procedure {#procedure kind=procedure}\n\nFollow the frame procedure.\n\n## Note {#note kind=note}\n\nvisible frame knowledge\n",
                expected_base: Some(version),
                attempt: &attempt,
            }).await.unwrap();
            frame_request.budget = budget;
            let moving = SpiMindWorkflows::new(MemoryWorkflowBinding::new(
                authority.connection.clone(),
                false,
            ))
            .with_frame_session(Arc::new(PublishingSession {
                inner: session.clone(),
                documents: documents.clone(),
                attempt,
                candidate,
                after_admission: false,
                admissions: std::sync::atomic::AtomicUsize::new(0),
            }));
            assert!(moving
                .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
                .await
                .is_err());
        }
        ok(
            mindcore_runtime::spoke::entry::catchup::catch_up_collection(
                &authority.connection,
                documents.as_ref(),
                &collection,
            )
            .await,
        );
        frame_request.budget = 1000;
        let failing = SpiMindWorkflows::new(failing_binding)
            .with_frame_session(Arc::new(VerifiedSession(session.clone(), true)));
        let workflows = SpiMindWorkflows::new(binding)
            .with_frame_session(Arc::new(VerifiedSession(session.clone(), false)));
        frame_request.budget = 1;
        let overflow = failing
            .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
            .await
            .unwrap();
        assert!(
            overflow.completeness_flags.rule_overflow && overflow.completeness_flags.overflow_halt
        );
        assert!(overflow.m2.is_empty());
        assert_eq!(overflow.m1, frame.m1);
        assert!(overflow
            .completeness_flags
            .truncated
            .iter()
            .any(|marker| marker == "unavailable:memory-anchor-enumeration"));
        // FrameItem::Knowledge carries real source_id/quote_span/version anchors, so M2 needs
        // room beyond the original 1000-byte budget to pack both the knowledge note and memory.
        frame_request.budget = 1200;
        assert!(matches!(
            failing.assemble_mind_frame(&owner, &frame_request, &deps, now, None).await,
            Err(SpiError::InvalidInput(message)) if message == "memory verifier failed"
        ));
        let direct = workflows
            .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
            .await
            .unwrap();
        assert!(direct.m2.iter().any(|item| matches!(item, FrameItem::Memory { body, anchor, .. } if body["text"] == "visible frame memory" && anchor["source_id"] == "docs/frame-capture")));
        assert!(!direct
            .completeness_flags
            .unanchored
            .contains(&frame.watermark.memory_snapshot[0].0));
        let procedure = direct
            .m1_proc
            .iter()
            .find(|procedure| procedure.section_id == "procedure")
            .expect("the procedure part loads after the hard part");
        assert!(procedure
            .body
            .as_ref()
            .and_then(Value::as_str)
            .is_some_and(|body| body.contains("Follow the frame procedure.")));
        assert!(!direct.m2.iter().any(|item| matches!(
            item,
            FrameItem::Knowledge { section_id, .. } if section_id == "procedure"
        )));
        assert!(direct
            .m1
            .iter()
            .any(|rule| rule.section_id.as_deref() == Some("rule")));
        assert!(direct
            .m1
            .iter()
            .all(|rule| rule.section_id.as_deref() != Some("procedure")));
        let procedure_digest: String = sqlx::query_scalar(
            "SELECT span_digest FROM sections \
             WHERE collection = ? AND entry_id = 'frame.doc' AND section_id = 'procedure'",
        )
        .bind(&collection)
        .fetch_one(&mut *authority.connection.acquire().await.expect("conn"))
        .await
        .unwrap();
        sqlx::query(
            "UPDATE sections SET span_digest = ?1 \
             WHERE collection = ?2 AND entry_id = 'frame.doc' AND section_id = 'procedure'",
        )
        .bind("0".repeat(32))
        .bind(&collection)
        .execute(&mut *authority.connection.acquire().await.expect("conn"))
        .await
        .unwrap();
        let unanchored_procedure = workflows
            .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
            .await
            .unwrap();
        assert!(unanchored_procedure
            .m1_proc
            .iter()
            .all(|procedure| procedure.section_id != "procedure"));
        assert!(unanchored_procedure
            .completeness_flags
            .unanchored
            .contains(&json!([collection, "frame.doc", "procedure"]).to_string()));
        sqlx::query(
            "UPDATE sections SET span_digest = ?1 \
             WHERE collection = ?2 AND entry_id = 'frame.doc' AND section_id = 'procedure'",
        )
        .bind(&procedure_digest)
        .bind(&collection)
        .execute(&mut *authority.connection.acquire().await.expect("conn"))
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO supersedes_index VALUES \
             (?, 'frame.doc', 'procedure', 'm20-procedure', ?, 'frame.doc', 'note')",
        )
        .bind(&collection)
        .bind(&collection)
        .execute(&mut *authority.connection.acquire().await.expect("conn"))
        .await
        .unwrap();
        let superseded_procedure = workflows
            .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
            .await
            .unwrap();
        assert!(superseded_procedure
            .completeness_flags
            .suppressed
            .contains(&json!([collection, "frame.doc", "procedure"]).to_string()));
        assert!(superseded_procedure
            .m1_proc
            .iter()
            .all(|procedure| procedure.section_id != "procedure"));
        sqlx::query(
            "DELETE FROM supersedes_index \
             WHERE source_collection = ? AND source_entry_id = 'frame.doc' \
               AND source_section_id = 'procedure'",
        )
        .bind(&collection)
        .execute(&mut *authority.connection.acquire().await.expect("conn"))
        .await
        .unwrap();
        let identity = mindcore_spi::EmbeddingIdentity {
            provider_id: "test".into(),
            model_id: "frame".into(),
            model_version: "1".into(),
            dim: 2,
        };
        frame_request.retrieval.query = Some(mindcore_spi::retrieval::VectorQuery {
            identity: identity.clone(),
            vector: vec![1.0, 0.0],
        });
        let before_fill = workflows
            .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
            .await
            .unwrap();
        let hash = ok(mindcore_sqlite::vectors::identity_hash(
            &identity.provider_id,
            &identity.model_id,
            &identity.model_version,
            identity.dim,
        ));
        let (record_id, revision) = before_fill.watermark.memory_snapshot[0].clone();
        ok(mindcore_sqlite::vectors::upsert_record_vector(
            &mut *authority.connection.acquire().await.expect("conn"),
            &record_id,
            &hash,
            revision,
            &[1.0, 0.0],
        )
        .await);
        frame_request.watermark = Some(before_fill.watermark);
        assert!(matches!(
            workflows.assemble_mind_frame(&owner, &frame_request, &deps, now, None).await,
            Err(SpiError::Settlement(refusal)) if refusal.code == SpokeRejectCode::RevisionConflict
        ));
        frame_request.watermark = None;
        let moving_vectors = SpiMindWorkflows::new(MemoryWorkflowBinding::new(
            authority.connection.clone(),
            false,
        ))
        .with_frame_session(Arc::new(FillingSession {
            inner: Arc::new(VerifiedSession(session.clone(), false)),
            connection: authority.connection.clone(),
            hash: hash.clone(),
            record_id,
            revision,
            admissions: std::sync::atomic::AtomicUsize::new(0),
        }));
        assert!(matches!(
            moving_vectors.assemble_mind_frame(&owner, &frame_request, &deps, now, None).await,
            Err(SpiError::Settlement(refusal)) if refusal.code == SpokeRejectCode::RevisionConflict
        ));
        frame_request.watermark = None;
        frame_request.retrieval.query = None;
        let original_provenance: String =
            sqlx::query_scalar("SELECT provenance_json FROM memory_records WHERE space_id = ?")
                .bind(created.id.as_str())
                .fetch_one(&mut *authority.connection.acquire().await.expect("conn"))
                .await
                .unwrap();
        sqlx::query("UPDATE memory_records SET provenance_json = json_set(provenance_json, '$.anchors[0].source_id', 'missing-source') WHERE space_id = ?")
            .bind(created.id.as_str()).execute(&mut *authority.connection.acquire().await.expect("conn")).await.unwrap();
        let rejected = workflows
            .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
            .await
            .unwrap();
        assert!(!rejected
            .m2
            .iter()
            .any(|item| matches!(item, FrameItem::Memory { .. })));
        assert_eq!(
            rejected.completeness_flags.unanchored,
            frame.completeness_flags.unanchored
        );
        sqlx::query("UPDATE memory_records SET provenance_json = ? WHERE space_id = ?")
            .bind(original_provenance)
            .bind(created.id.as_str())
            .execute(&mut *authority.connection.acquire().await.expect("conn"))
            .await
            .unwrap();
        let template: String = sqlx::query_scalar(
            "SELECT payload FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
        )
        .bind(&collection)
        .bind(&created.carrier_entry_id)
        .fetch_one(&mut *authority.connection.acquire().await.expect("conn"))
        .await
        .unwrap();
        sqlx::query("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i < 513) \
            INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, updated_at) \
            SELECT ?, 'frame-soft-' || i, 1, json_set(?, '$.entry_id', 'frame-soft-' || i, '$.entry_type', 'note'), '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z' FROM n")
            .bind(&collection).bind(&template).execute(&mut *authority.connection.acquire().await.expect("conn")).await.unwrap();
        let large = workflows
            .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
            .await
            .unwrap();
        assert!(!large.completeness_flags.overflow_halt);
        frame_request.budget = 1;
        let large_halted = workflows
            .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
            .await
            .unwrap();
        assert!(large_halted.completeness_flags.overflow_halt);
        assert_eq!(large_halted.m1, large.m1);
        frame_request.budget = 1200;
        sqlx::query(
            "DELETE FROM knowledge_entries WHERE collection = ? AND entry_id LIKE 'frame-soft-%'",
        )
        .bind(&collection)
        .execute(&mut *authority.connection.acquire().await.expect("conn"))
        .await
        .unwrap();
        for (id, anchor) in [
            ("missing-anchor", Value::Null),
            (
                "invalid-anchor",
                json!({"schema_version": 1, "source_id": "source", "extensions": {"mindcore": {}}}),
            ),
            (
                "valid-anchor",
                json!({"schema_version": 1, "source_id": "source", "extensions": {"mindcore": {
                    "document_ref": {"collection": &collection, "entry_id": "frame.doc"},
                    "version": 1, "section_id": "section", "byte_start": 0, "byte_end": 5,
                    "span_digest": &blake3::hash(b"hello").to_hex().to_string()[..32]
                }}}),
            ),
            (
                "invalid-range",
                json!({"schema_version": 1, "source_id": "source", "extensions": {"mindcore": {
                    "document_ref": {"collection": &collection, "entry_id": "frame.doc"},
                    "version": 1, "section_id": "section", "byte_start": 5, "byte_end": 5,
                    "span_digest": "0123456789abcdef0123456789abcdef"
                }}}),
            ),
            (
                "wrong-source",
                json!({"schema_version": 1, "source_id": "missing-source", "extensions": {"mindcore": {
                    "document_ref": {"collection": &collection, "entry_id": "frame.doc"},
                    "version": 1, "section_id": "section", "byte_start": 0, "byte_end": 5,
                    "span_digest": &blake3::hash(b"hello").to_hex().to_string()[..32]
                }}}),
            ),
            (
                "wrong-digest",
                json!({"schema_version": 1, "source_id": "source", "extensions": {"mindcore": {
                    "document_ref": {"collection": &collection, "entry_id": "frame.doc"},
                    "version": 1, "section_id": "section", "byte_start": 0, "byte_end": 5,
                    "span_digest": "0123456789abcdef0123456789abcdef"
                }}}),
            ),
            (
                "unavailable-source",
                json!({"schema_version": 1, "source_id": "unavailable-source", "extensions": {"mindcore": {
                    "document_ref": {"collection": &collection, "entry_id": "frame.doc"},
                    "version": 1, "section_id": "section", "byte_start": 0, "byte_end": 5,
                    "span_digest": &blake3::hash(b"hello").to_hex().to_string()[..32]
                }}}),
            ),
        ] {
            let mut payload: Value = serde_json::from_str(&template).unwrap();
            payload["entry_id"] = json!(id);
            payload["entry_type"] = json!("rule");
            payload["source_anchor"] = anchor;
            sqlx::query("INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, updated_at) VALUES (?, ?, 1, ?, '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z')")
                .bind(&collection).bind(id).bind(payload.to_string()).execute(&mut *authority.connection.acquire().await.expect("conn")).await.unwrap();
            if id == "valid-anchor" {
                let verified = workflows
                    .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
                    .await
                    .unwrap();
                assert!(verified.m1.iter().any(|rule| rule.entry_id == id));
                // The production snapshot now binds its own verifier, so a Fact this test's
                // synthetic session cannot prove refuses by name instead of by a missing port.
                assert!(matches!(
                    absent.assemble_mind_frame(&owner, &frame_request, &deps, now, None).await,
                    Err(SpiError::InvalidInput(message)) if message.contains("UNANCHORED_HARD_RULE")
                        && message.contains(id)
                ));
            } else if id == "unavailable-source" {
                assert!(matches!(
                    workflows.assemble_mind_frame(&owner, &frame_request, &deps, now, None).await,
                    Err(SpiError::InvalidInput(message)) if message == "source unavailable"
                ));
            } else {
                assert!(matches!(
                    workflows.assemble_mind_frame(&owner, &frame_request, &deps, now, None).await,
                    Err(SpiError::InvalidInput(message)) if message.contains("UNANCHORED_HARD_RULE") && message.contains(id)
                ));
            }
            sqlx::query("DELETE FROM knowledge_entries WHERE collection = ? AND entry_id = ?")
                .bind(&collection)
                .bind(id)
                .execute(&mut *authority.connection.acquire().await.expect("conn"))
                .await
                .unwrap();
        }
        let reversed = workflows
            .assemble_mind_frame(&owner, &frame_request, &deps, now, Some(&Reverse))
            .await
            .unwrap();
        assert_eq!(reversed.m1, direct.m1);
        assert_eq!(reversed.mod_hints, ["reverse"]);
        assert!(direct.mod_hints.is_empty());
        assert_eq!(
            reversed.m2,
            direct.m2.iter().rev().cloned().collect::<Vec<_>>()
        );
        assert_eq!(
            reversed.completeness_flags.suppressed,
            direct.completeness_flags.suppressed
        );
        assert!(matches!(
            workflows.assemble_mind_frame(&owner, &frame_request, &deps, now, Some(&Inject)).await,
            Err(SpiError::InvalidInput(message)) if message.contains("RETRIEVAL_MOD_OUTSIDE_CANDIDATES")
        ));
        frame_request
            .host_ext
            .insert("decision".into(), json!(true));
        assert!(matches!(
            workflows.assemble_mind_frame(&owner, &frame_request, &deps, now, None).await,
            Err(SpiError::InvalidInput(message)) if message.contains("HOST_EXT_DECISION_BEARING")
        ));
        frame_request.host_ext.clear();
        let (record_id, provenance): (String, String) = sqlx::query_as(
            "SELECT record_id, provenance_json FROM memory_records WHERE space_id = ?",
        )
        .bind(created.id.as_str())
        .fetch_one(&mut *authority.connection.acquire().await.expect("conn"))
        .await
        .unwrap();
        sqlx::query("UPDATE memory_records SET provenance_json = json_set(provenance_json, '$.anchors', json('[]')) WHERE record_id = ?")
            .bind(&record_id).execute(&mut *authority.connection.acquire().await.expect("conn")).await.unwrap();
        frame_request.budget = 1;
        let halted = workflows
            .assemble_mind_frame(&owner, &frame_request, &deps, now, Some(&Inject))
            .await
            .unwrap();
        assert!(halted.completeness_flags.rule_overflow);
        assert!(halted.completeness_flags.overflow_halt);
        assert_eq!(halted.m1, direct.m1);
        assert!(halted.m2.is_empty());
        assert!(halted.completeness_flags.unanchored.contains(&record_id));
        sqlx::query("UPDATE memory_records SET provenance_json = ? WHERE record_id = ?")
            .bind(provenance)
            .bind(&record_id)
            .execute(&mut *authority.connection.acquire().await.expect("conn"))
            .await
            .unwrap();
        assert!(!halted.completeness_flags.overflowed_rule_ids.is_empty());
        assert_eq!(halted.completeness_flags.overflow_budget, 1);
        assert_eq!(
            halted.completeness_flags.token_meter.m1_hard,
            halted.completeness_flags.overflow_needed_tokens
        );
        assert_eq!(halted.completeness_flags.token_meter.total, 1);
        frame_request.budget = direct
            .m1
            .iter()
            .map(|rule| serde_json::to_string(rule).unwrap().len())
            .sum::<usize>()
            + frame_request.mind_id.len()
            + frame_request.scene_ctx.len();
        let squeezed = workflows
            .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
            .await
            .unwrap();
        assert!(!squeezed.completeness_flags.overflow_halt);
        assert!(squeezed.m2.is_empty());
        assert!(squeezed.completeness_flags.truncated.len() > 1);
        frame_request.budget += 40;
        frame_request.min_reserve = 40;
        let reserved = workflows
            .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
            .await
            .unwrap();
        assert_eq!(reserved.completeness_flags.token_meter.m2_remain, 0);
        assert!(reserved.m2.is_empty());
        frame_request.min_reserve = 0;
        frame_request.budget -= 40;
        frame_request.budget -= 1;
        assert!(matches!(
            workflows.assemble_mind_frame(&owner, &frame_request, &deps, now, None).await,
            Err(SpiError::InvalidInput(message)) if message.contains("FRAME_MANDATORY_BUDGET_EXCEEDED")
        ));
        frame_request.budget = 1000;
        assert_eq!(providers.0.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(frame
            .completeness_flags
            .truncated
            .iter()
            .any(|marker| marker == "unavailable:anchor-validation"));
        assert!(frame
            .completeness_flags
            .truncated
            .iter()
            .any(|marker| marker == "unavailable:revision-tail"));
        assert!(!frame.completeness_flags.conflict_pending);
        sqlx::query("INSERT INTO supersedes_index VALUES (?, 'frame.doc', 'rule', 'frame-conflict-a', ?, 'frame.doc', 'note')")
            .bind(&collection).bind(&collection).execute(&mut *authority.connection.acquire().await.expect("conn")).await.unwrap();
        let suppressed = workflows
            .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
            .await
            .unwrap();
        assert!(suppressed
            .completeness_flags
            .suppressed
            .contains(&json!([collection, "frame.doc", "rule"]).to_string()));
        assert!(!suppressed
            .m1
            .iter()
            .any(|rule| rule.section_id.as_deref() == Some("rule")));
        frame_request.budget = frame_request.mind_id.len() + frame_request.scene_ctx.len() - 1;
        assert!(matches!(
            workflows.assemble_mind_frame(&owner, &frame_request, &deps, now, None).await,
            Err(SpiError::InvalidInput(message)) if message.contains("FRAME_MANDATORY_BUDGET_EXCEEDED")
        ));
        frame_request.budget = 1000;
        sqlx::query("INSERT INTO supersedes_index VALUES (?, 'frame.doc', 'rule', 'frame-conflict-b', ?, 'frame.doc', 'rule')")
            .bind(&collection).bind(&collection).execute(&mut *authority.connection.acquire().await.expect("conn")).await.unwrap();
        let conflict_frame = workflows
            .assemble_mind_frame(&owner, &frame_request, &deps, now, None)
            .await
            .unwrap();
        assert!(conflict_frame.completeness_flags.conflict_pending);
        assert_eq!(
            conflict_frame.completeness_flags.conflict_ids,
            vec![
                json!([collection, "frame.doc", "note"]).to_string(),
                json!([collection, "frame.doc", "rule"]).to_string(),
            ]
        );
        assert!(!conflict_frame
            .m1
            .iter()
            .any(|rule| rule.section_id.as_deref() == Some("rule")));
        let outsider: Principal =
            serde_json::from_value(json!({"principal_id": "outsider", "extensions": {}})).unwrap();
        assert!(
            matches!(workflows.assemble_mind_frame(&outsider, &frame_request, &deps, now, None).await,
            Err(SpiError::Settlement(refusal)) if refusal.code == SpokeRejectCode::NotAuthorized)
        );
        frame_request.mind_id = "another-mind";
        assert_eq!(
            reject_code(
                handle
                    .assemble_mind_frame(&frame_request, &deps, now, None)
                    .await
            ),
            SpokeRejectCode::InvalidInput
        );
        frame_request.memory = serde_json::from_value(json!({
            "space_id": "another-mind", "subject_id": SUBJECT,
            "selection": {"mode": "subject_all"}, "budget": {"max_items": 10}
        }))
        .unwrap();
        assert!(
            matches!(workflows.assemble_mind_frame(&owner, &frame_request, &deps, now, None).await,
            Err(SpiError::Settlement(refusal)) if refusal.code == SpokeRejectCode::NotAuthorized)
        );

        // The same caller owns a second Mind: the handle for `created` must refuse a frame that
        // names the sibling rather than assembling another Mind's context.
        let mut sibling_arguments = frame_arguments.clone();
        sibling_arguments["mind_id"] = json!(sibling.id.as_str());
        sibling_arguments["collection"] =
            json!(mindcore_sqlite::minds::knowledge_collection_of(&sibling.id));
        match handle.assemble_frame(sibling_arguments).await {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
                assert_eq!(reject.message, "frame request does not name this Mind");
            }
            SpokeResult::Ok(value) => {
                panic!("the handle assembled another Mind's frame: {value}")
            }
        }
    }

    #[tokio::test]
    async fn knowledge_supersede_and_revoke_hide_on_all_five_read_surfaces_and_resolve_chains() {
        let dir = TempDir::new().expect("temporary root");
        let authorities = Arc::new(ok(mindcore_sqlite::TenantAuthorities::open(
            dir.path().join("tenants"),
        )
        .await));
        let authority = ok(authorities.for_tenant("acme").await);
        let store = MindStore::from_tenant(
            &authority,
            mindcore_runtime::HostServices::single_threaded(),
        );
        let repos = Arc::new(mindcore_runtime::spoke::entry::TenantRepos::new(
            Arc::clone(&authorities),
        ));
        let created = ok(minds::create(&store, &request(OWNER)).await);
        ensure_subject(&store, created.id.as_str()).await;
        let owner: Principal = serde_json::from_value(json!({
            "principal_id": OWNER,
            "extensions": {"mindcore": {"tenant": "acme"}}
        }))
        .expect("owner principal");
        let handle = ok(Mind::open_authenticated(&store, owner, created.id.as_str(), &repos).await);

        // Chain 1: ke_a -> ke_b -> ke_c (live tail).
        // Chain 2: ke_x -> ke_y (revoked tail).
        // Standalone: ke_rev (directly revoked), ke_live (live).
        for (id, name) in [
            ("ke_a", "chain alpha"),
            ("ke_b", "chain beta"),
            ("ke_c", "chain gamma"),
            ("ke_x", "revchain x"),
            ("ke_y", "revchain y"),
            ("ke_rev", "direct revoked"),
            ("ke_live", "still live"),
        ] {
            ok(handle
                .knowledge_put(entry(id, name), None, &format!("put-{id}"))
                .await);
        }
        ok(handle
            .knowledge_supersede("ke_a", 1, "ke_b", "sup-a-b")
            .await);
        ok(handle
            .knowledge_supersede("ke_b", 1, "ke_c", "sup-b-c")
            .await);
        ok(handle
            .knowledge_supersede("ke_x", 1, "ke_y", "sup-x-y")
            .await);
        ok(handle.knowledge_revoke("ke_y", Some(1), "rev-y").await);
        ok(handle
            .knowledge_revoke("ke_rev", Some(1), "rev-direct")
            .await);

        let hidden = ["ke_a", "ke_b", "ke_x", "ke_y", "ke_rev"];
        let visible = ["ke_c", "ke_live"];

        // Surface 1: knowledge_get (live hides retired; pinned revision still resolves).
        for id in hidden {
            assert_eq!(
                reject_code(handle.knowledge_get(id, None).await),
                SpokeRejectCode::KnowledgeEntryNotFound,
                "knowledge_get(None) must hide {id}"
            );
            let pinned = ok(handle.knowledge_get(id, Some(1)).await);
            assert_eq!(
                pinned.entry_id, id,
                "pinned revision 1 stays readable for {id}"
            );
        }
        for id in visible {
            assert_eq!(ok(handle.knowledge_get(id, None).await).entry_id, id);
        }

        // Surface 2: knowledge_list.
        let listed = ok(handle.knowledge_list().await);
        let listed_ids: Vec<&str> = listed.iter().map(|e| e.entry_id.as_str()).collect();
        for id in hidden {
            assert!(
                !listed_ids.contains(&id),
                "knowledge_list must hide {id}: {listed_ids:?}"
            );
        }
        for id in visible {
            assert!(
                listed_ids.contains(&id),
                "knowledge_list must include {id}: {listed_ids:?}"
            );
        }

        // Surface 3: knowledge_list_page.
        let page = ok(handle
            .knowledge_list_page(std::num::NonZeroU32::new(50).expect("non-zero"), None)
            .await);
        let page_ids: Vec<&str> = page.entries.iter().map(|e| e.entry_id.as_str()).collect();
        for id in hidden {
            assert!(
                !page_ids.contains(&id),
                "knowledge_list_page must hide {id}: {page_ids:?}"
            );
        }
        for id in visible {
            assert!(
                page_ids.contains(&id),
                "knowledge_list_page must include {id}: {page_ids:?}"
            );
        }

        // Surface 4: recall_context.
        let selection = json!({ "mode": "subject_all" });
        let pack = ok(handle
            .recall_context(&recall_query(&selection), token_budget())
            .await);
        let packed_ids: Vec<&str> = pack.knowledge.iter().map(|e| e.entry_id.as_str()).collect();
        for id in hidden {
            assert!(
                !packed_ids.contains(&id),
                "recall_context must hide {id}: {packed_ids:?}"
            );
        }
        for id in visible {
            assert!(
                packed_ids.contains(&id),
                "recall_context must include {id}: {packed_ids:?}"
            );
        }

        // Surface 5: assemble_mind_frame suppresses retired entries with typed reasons.
        let collection = mindcore_sqlite::minds::knowledge_collection_of(&created.id);
        let admission = FrameAdmission::default();
        let documents = MemoryDocumentStore::default();
        let deps = FrameDeps {
            retrieval: &Unreachable,
            rule_reader: &Unreachable,
            admission: &admission,
            freshness: &Unreachable,
            documents: &documents,
        };
        let frame_request = FrameRequest {
            mind_id: created.id.as_str(),
            memory: serde_json::from_value(json!({
                "space_id": created.id.as_str(),
                "subject_id": SUBJECT,
                "selection": { "mode": "subject_all" },
                "budget": { "max_items": 10 }
            }))
            .expect("recall request"),
            counterparty_id: "other",
            scene_ctx: "scene",
            collection: &collection,
            retrieval: RetrievalInput {
                text: "chain".into(),
                query: None,
                k: 10,
                per_document_cap: 10,
                visible: VisibleSet::new(),
            },
            budget: 1000,
            min_reserve: 0,
            tokenizer: str::len,
            host_ext: Default::default(),
            watermark: None,
        };
        let frame = ok(handle
            .assemble_mind_frame(&frame_request, &deps, Utc::now(), None)
            .await);
        let reasons = &frame.completeness_flags.suppressed_reasons;
        assert_eq!(
            reasons.get("ke_a").copied(),
            Some(mindcore_spi::frame::SuppressionReason::Superseded)
        );
        assert_eq!(
            reasons.get("ke_b").copied(),
            Some(mindcore_spi::frame::SuppressionReason::Superseded)
        );
        assert_eq!(
            reasons.get("ke_x").copied(),
            Some(mindcore_spi::frame::SuppressionReason::Superseded)
        );
        assert_eq!(
            reasons.get("ke_y").copied(),
            Some(mindcore_spi::frame::SuppressionReason::Revoked)
        );
        assert_eq!(
            reasons.get("ke_rev").copied(),
            Some(mindcore_spi::frame::SuppressionReason::Revoked)
        );
        for id in visible {
            assert!(
                !frame.completeness_flags.suppressed.iter().any(|s| s == id),
                "assemble_mind_frame must not suppress live entry {id}"
            );
            assert!(
                !reasons.contains_key(id),
                "assemble_mind_frame must not record a suppression reason for live entry {id}"
            );
        }

        // Retirement chain resolution walks ke_a -> ke_b -> ke_c and ke_x -> ke_y -> [].
        let mut lease = store.connection().acquire().await.expect("conn");
        let mut tx = mindcore_sqlite::TransactionGuard::begin(&mut lease, "BEGIN DEFERRED")
            .await
            .expect("begin");
        assert_eq!(
            ok(mindcore_sqlite::retirement_successors_of(&mut tx, &collection, "ke_a").await),
            Some(vec!["ke_b".to_owned()])
        );
        assert_eq!(
            ok(mindcore_sqlite::retirement_successors_of(&mut tx, &collection, "ke_b").await),
            Some(vec!["ke_c".to_owned()])
        );
        assert_eq!(
            ok(mindcore_sqlite::retirement_successors_of(&mut tx, &collection, "ke_c").await),
            Some(Vec::new())
        );
        assert_eq!(
            ok(mindcore_sqlite::retirement_successors_of(&mut tx, &collection, "ke_x").await),
            Some(vec!["ke_y".to_owned()])
        );
        assert_eq!(
            ok(mindcore_sqlite::retirement_successors_of(&mut tx, &collection, "ke_y").await),
            Some(Vec::new())
        );
        let _ = tx.rollback().await;
    }
}

// ---- The subject and candidate lifecycle over the existing SPOKE DTOs ----------------------

fn subjects_ensure(space_id: &str) -> MemorySubjectsEnsureRequest {
    serde_json::from_value(json!({ "space_id": space_id, "subject_id": SUBJECT }))
        .expect("an ensure request")
}

fn subjects_get(space_id: &str) -> MemorySubjectsGetRequest {
    serde_json::from_value(json!({ "space_id": space_id, "subject_id": SUBJECT }))
        .expect("a subject read request")
}

fn subjects_fence(
    space_id: &str,
    action: &str,
    expected_revision: u64,
    key: &str,
) -> MemorySubjectsFenceRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT,
        "action": action,
        "target": { "type": "subject" },
        "expected_revision": expected_revision,
        "idempotency_key": key,
    }))
    .expect("a fence request")
}

fn candidates_list(space_id: &str) -> MemoryCandidatesListRequest {
    serde_json::from_value(json!({ "space_id": space_id, "subject_id": SUBJECT }))
        .expect("a candidate list request")
}

fn candidates_get(space_id: &str, candidate_id: &str) -> MemoryCandidatesGetRequest {
    serde_json::from_value(json!({ "space_id": space_id, "candidate_id": candidate_id }))
        .expect("a candidate read request")
}

fn candidates_dismiss(
    space_id: &str,
    candidate_id: &str,
    expected_revision: u64,
    key: &str,
) -> MemoryCandidatesDismissRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "candidate_id": candidate_id,
        "expected_revision": expected_revision,
        "idempotency_key": key,
    }))
    .expect("a dismissal request")
}

fn page_candidate_ids(page: &Value) -> Vec<String> {
    page["candidates"]
        .as_array()
        .expect("a candidates page")
        .iter()
        .map(|candidate| {
            candidate["candidate_id"]
                .as_str()
                .expect("a candidate id")
                .to_string()
        })
        .collect()
}

#[tokio::test]
async fn the_subject_lifecycle_ensures_gets_and_fences_the_named_subject() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let space = created.id.as_str();
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    let first = value_of(&ok(handle.ensure_subject(&subjects_ensure(space)).await));
    assert_eq!(first["status"], "committed", "ensure settles its receipt");
    assert_eq!(first["result"]["created"], true);
    assert_eq!(first["result"]["status"], "active");
    assert_eq!(first["result"]["revision"], 1);

    let again = value_of(&ok(handle.ensure_subject(&subjects_ensure(space)).await));
    assert_eq!(
        again["result"]["created"], false,
        "a repeated ensure does not recreate the subject"
    );
    assert_eq!(again["result"]["status"], "active");
    assert_eq!(
        again["result"]["revision"], 1,
        "an existing subject keeps its status and revision"
    );

    let read = value_of(&ok(handle.get_subject(&subjects_get(space)).await));
    assert_eq!(read["subject"]["subject_id"], SUBJECT);
    assert_eq!(read["subject"]["status"], "active");
    assert_eq!(read["subject"]["revision"], 1);

    let fenced = value_of(&ok(handle
        .fence_subject(&subjects_fence(space, "fence", 1, "fence-1"))
        .await));
    assert_eq!(fenced["result"]["status"], "fenced");
    assert_eq!(fenced["result"]["revision"], 2);
    let read = value_of(&ok(handle.get_subject(&subjects_get(space)).await));
    assert_eq!(
        read["subject"]["status"], "fenced",
        "the next read observes the fence"
    );

    let unfenced = value_of(&ok(handle
        .fence_subject(&subjects_fence(space, "unfence", 2, "unfence-1"))
        .await));
    assert_eq!(unfenced["result"]["status"], "active");
    assert_eq!(unfenced["result"]["revision"], 3);

    let replayed = value_of(&ok(handle
        .fence_subject(&subjects_fence(space, "unfence", 2, "unfence-1"))
        .await));
    assert_eq!(
        replayed["receipt_id"], unfenced["receipt_id"],
        "the same key replays the recorded receipt"
    );
}

#[tokio::test]
async fn an_ensure_after_a_fence_returns_the_fenced_subject_and_a_frozen_space_still_refuses() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let space = created.id.as_str();
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    let first = value_of(&ok(handle.ensure_subject(&subjects_ensure(space)).await));
    assert_eq!(first["result"]["created"], true);

    let fenced = value_of(&ok(handle
        .fence_subject(&subjects_fence(space, "fence", 1, "fence-then-ensure"))
        .await));
    assert_eq!(fenced["result"]["status"], "fenced");
    assert_eq!(fenced["result"]["revision"], 2);

    let ensured = value_of(&ok(handle.ensure_subject(&subjects_ensure(space)).await));
    assert_eq!(
        ensured["result"]["created"], false,
        "an ensure after a fence returns the existing subject: {ensured}"
    );
    assert_eq!(
        ensured["result"]["status"], "fenced",
        "the ensure answers the current status, not a refusal"
    );
    assert_eq!(ensured["result"]["revision"], 2, "and the current revision");
    let read = value_of(&ok(handle.get_subject(&subjects_get(space)).await));
    assert_eq!(read["subject"]["status"], "fenced");
    assert_eq!(
        read["subject"]["revision"], 2,
        "the ensure reset no fence and no revision"
    );

    freeze_space(&store, space).await;
    let frozen = reject_of(handle.ensure_subject(&subjects_ensure(space)).await);
    assert_eq!(
        frozen.code,
        SpokeRejectCode::SpaceFrozen,
        "the freeze gate still applies to ensure: {frozen:?}"
    );
}

#[tokio::test]
async fn every_lifecycle_method_refuses_a_request_that_names_another_mind() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let sibling = ok(minds::create(&store, &request("caller_other")).await);
    let space = created.id.as_str();
    let foreign = sibling.id.as_str();
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));

    let refused = [
        reject_code(handle.ensure_subject(&subjects_ensure(foreign)).await),
        reject_code(handle.get_subject(&subjects_get(foreign)).await),
        reject_code(
            handle
                .fence_subject(&subjects_fence(foreign, "fence", 1, "fence-foreign"))
                .await,
        ),
        reject_code(handle.list_candidates(&candidates_list(foreign)).await),
        reject_code(
            handle
                .get_candidate(&candidates_get(foreign, "cand_foreign"))
                .await,
        ),
        reject_code(
            handle
                .dismiss_candidate(&candidates_dismiss(
                    foreign,
                    "cand_foreign",
                    1,
                    "dis-foreign",
                ))
                .await,
        ),
        reject_code(
            handle
                .create_record(&record_create(foreign, "rec-foreign", "a foreign record"))
                .await,
        ),
        reject_code(handle.get_record(&record_get(foreign, "rec_foreign")).await),
        reject_code(handle.list_records(&records_list(foreign, false)).await),
        reject_code(
            handle
                .update_record(&record_update(
                    foreign,
                    "rec_foreign",
                    1,
                    "changed",
                    "up-foreign",
                ))
                .await,
        ),
        reject_code(
            handle
                .promote_record(&record_promote(
                    foreign,
                    "rec_foreign",
                    1,
                    "ctx_foreign",
                    "pr-foreign",
                ))
                .await,
        ),
        reject_code(
            handle
                .delete_record(&record_delete(foreign, "rec_foreign", 1, "del-foreign"))
                .await,
        ),
        reject_code(
            handle
                .issue_grant(&grant_request(
                    foreign,
                    "caller_foreign",
                    &["capture"],
                    "g-foreign",
                ))
                .await,
        ),
        reject_code(handle.list_grants(&grants_list(foreign)).await),
        reject_code(
            handle
                .revoke_grant(&grant_revoke(foreign, "grt_foreign", 1, "rev-foreign"))
                .await,
        ),
        reject_code(
            handle
                .freeze(&freeze_request(foreign, 1, "fz-foreign"))
                .await,
        ),
        reject_code(
            handle
                .unfreeze(&unfreeze_request(foreign, 1, "uf-foreign"))
                .await,
        ),
    ];
    for code in refused {
        assert_eq!(code, SpokeRejectCode::InvalidInput);
    }
    assert_eq!(
        reject_code(handle.get_subject(&subjects_get(space)).await),
        SpokeRejectCode::NotFound,
        "the refused ensure wrote nothing into the opened Mind"
    );
}

#[tokio::test]
async fn pending_candidates_are_discoverable_after_the_handle_reopens() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let space = created.id.as_str();
    ensure_subject(&store, space).await;
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    let first = capture_candidate(&handle, "cap-discover-1", "the gate is shut").await;
    let second = capture_candidate(&handle, "cap-discover-2", "the lamp is on").await;
    drop(handle);

    let reopened = ok(Mind::open(&store, &owner, &created.id).await);
    let pending = value_of(&ok(reopened.list_candidates(&candidates_list(space)).await));
    let listed = page_candidate_ids(&pending);
    assert_eq!(
        listed.len(),
        2,
        "both candidates survive the reopen: {pending}"
    );
    assert!(listed.contains(&first) && listed.contains(&second));
    assert!(
        pending["candidates"]
            .as_array()
            .expect("a page")
            .iter()
            .all(|candidate| candidate["status"] == "pending"),
        "discovery lists the pending stage: {pending}"
    );

    let read = value_of(&ok(reopened
        .get_candidate(&candidates_get(space, &first))
        .await));
    assert_eq!(read["candidate"]["candidate_id"], first.as_str());
    assert_eq!(read["candidate"]["status"], "pending");
    assert_eq!(read["candidate"]["revision"], 1);
}

#[tokio::test]
async fn dismiss_publishes_settles_and_replays_the_candidate_it_consumed() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let space = created.id.as_str();
    ensure_subject(&store, space).await;
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    let candidate = capture_candidate(&handle, "cap-dismiss", "the gate is shut").await;

    let dismissed = value_of(&ok(handle
        .dismiss_candidate(&candidates_dismiss(space, &candidate, 1, "dis-settle"))
        .await));
    assert_eq!(
        dismissed["status"], "committed",
        "dismissal answers a settled receipt"
    );
    assert_eq!(dismissed["result"]["candidate_id"], candidate.as_str());
    assert_eq!(dismissed["result"]["outcome"], "dismissed");
    assert_eq!(
        intent_states(&store.connection()).await,
        vec!["applied".to_string()]
    );
    assert!(
        dir.path()
            .join("candidates")
            .join(format!("{candidate}.md"))
            .exists(),
        "the consumed candidate projection was published"
    );

    let replayed = value_of(&ok(handle
        .dismiss_candidate(&candidates_dismiss(space, &candidate, 1, "dis-settle"))
        .await));
    assert_eq!(
        replayed["receipt_id"], dismissed["receipt_id"],
        "the same key replays the recorded receipt"
    );

    let shell = value_of(&ok(handle
        .get_candidate(&candidates_get(space, &candidate))
        .await));
    assert_eq!(shell["candidate"]["status"], "consumed");
    assert_eq!(
        shell["candidate"]["revision"], 2,
        "the dismissal bumped the revision once"
    );
    assert_eq!(
        intent_states(&store.connection()).await,
        vec!["applied".to_string()],
        "the replay staged nothing"
    );

    let stale = capture_candidate(&handle, "cap-dismiss-stale", "the lamp is on").await;
    assert_eq!(
        reject_code(
            handle
                .dismiss_candidate(&candidates_dismiss(space, &stale, 2, "dis-stale"))
                .await
        ),
        SpokeRejectCode::RevisionConflict
    );
    let still = value_of(&ok(handle
        .get_candidate(&candidates_get(space, &stale))
        .await));
    assert_eq!(still["candidate"]["status"], "pending");
    assert_eq!(still["candidate"]["revision"], 1);
}

#[tokio::test]
async fn a_dismissal_without_a_publisher_settles_atomically_in_sqlite() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let space = created.id.as_str();
    ensure_subject(&store, space).await;
    let handle = ok(Mind::open(&store, &owner, &created.id).await);
    let candidate = capture_candidate(&handle, "cap-unpublished", "the gate is shut").await;

    let dismissed = ok(handle
        .dismiss_candidate(&candidates_dismiss(space, &candidate, 1, "dis-unpublished"))
        .await);
    assert_eq!(value_of(&dismissed)["status"], "committed");
    assert_eq!(
        intent_states(&store.connection()).await,
        vec!["applied".to_string()],
        "pure-SQLite dismissal settles its intent atomically in the same transaction"
    );
    let shell = value_of(&ok(handle
        .get_candidate(&candidates_get(space, &candidate))
        .await));
    assert_eq!(shell["candidate"]["status"], "consumed");
    assert_eq!(shell["candidate"]["revision"], 2);
}

/// Leave one dismissal's receipt retained and pending, as an interrupted recovery finds it: the
/// publisher moves the intent out of `pending` once the staging transaction checked out the only
/// connection, so the settlement that follows refuses and the handle answers `OUTCOME_UNCERTAIN`.
async fn retain_a_pending_dismissal(
    store: &MindStore,
    journal_root: std::path::PathBuf,
    space: &str,
    candidate: &str,
    key: &str,
) {
    let owner = CallerId::new(OWNER);
    let publish = journal_dir(journal_root);
    let interference_connection = store.connection();
    let handle = ok(Mind::open(store, &owner, &MindId::new(space)).await).with_journal_publisher(
        move |targets| {
            publish(targets)?;
            let (registered, is_registered) = mpsc::channel::<()>();
            let connection = interference_connection.clone();
            tokio::spawn(async move {
                let acquire = connection.acquire();
                tokio::pin!(acquire);
                std::future::poll_fn(|cx| {
                    let polled = std::future::Future::poll(acquire.as_mut(), cx);
                    assert!(
                        polled.is_pending(),
                        "the one connection is still checked out"
                    );
                    std::task::Poll::Ready(())
                })
                .await;
                registered.send(()).expect("signal the registration");
                let mut connection = acquire.await.expect("the one connection");
                sqlx::query("UPDATE memory_journal SET state = 'deferred'")
                    .execute(&mut *connection)
                    .await
                    .expect("move the intent out of pending");
            });
            is_registered
                .recv()
                .expect("the interference task registered its acquisition");
            Ok(())
        },
    );
    let rejected = reject_of(
        handle
            .dismiss_candidate(&candidates_dismiss(space, candidate, 1, key))
            .await,
    );
    assert_eq!(
        rejected.code,
        SpokeRejectCode::OutcomeUncertain,
        "the first attempt leaves a retained receipt: {rejected:?}"
    );
    assert_eq!(
        intent_states(&store.connection()).await,
        vec!["deferred".to_string()],
        "the staging is durable and unsettled"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retained_receipt_without_a_publisher_keeps_the_uncertain_outcome() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let space = created.id.as_str();
    ensure_subject(&store, space).await;
    let candidate = {
        let handle = ok(Mind::open(&store, &owner, &created.id).await)
            .with_journal_publisher(journal_dir(dir.path()));
        capture_candidate(&handle, "cap-retained", "the gate is shut").await
    };
    retain_a_pending_dismissal(
        &store,
        dir.path().to_path_buf(),
        space,
        &candidate,
        "dis-retained",
    )
    .await;

    let reopened = ok(Mind::open(&store, &owner, &created.id).await);
    let retained = reject_of(
        reopened
            .dismiss_candidate(&candidates_dismiss(space, &candidate, 1, "dis-retained"))
            .await,
    );
    assert_eq!(
        retained.code,
        SpokeRejectCode::OutcomeUncertain,
        "a publisher-less recovery of a durable receipt keeps the uncertain outcome: {retained:?}"
    );
    assert_eq!(retry_class(&retained), "uncertain");
    assert_eq!(
        intent_states(&store.connection()).await,
        vec!["deferred".to_string()],
        "the durable staging is left for the next recovery"
    );
    let status: String =
        sqlx::query_scalar("SELECT status FROM memory_candidates WHERE candidate_id = ?")
            .bind(&candidate)
            .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
            .await
            .expect("the candidate row");
    assert_eq!(
        status, "consumed",
        "the failed recovery left the staged consumption in place"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retained_receipt_keeps_the_uncertain_outcome_when_publication_fails() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let space = created.id.as_str();
    ensure_subject(&store, space).await;
    let candidate = {
        let handle = ok(Mind::open(&store, &owner, &created.id).await)
            .with_journal_publisher(journal_dir(dir.path()));
        capture_candidate(&handle, "cap-retained-publish", "the lamp is on").await
    };
    retain_a_pending_dismissal(
        &store,
        dir.path().to_path_buf(),
        space,
        &candidate,
        "dis-retained-publish",
    )
    .await;

    let refusal = SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: "the medium is full".to_string(),
        details: None,
    };
    let settling = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(move |_| Err(SpiError::Settlement(refusal.clone())));
    let retained = reject_of(
        settling
            .dismiss_candidate(&candidates_dismiss(
                space,
                &candidate,
                1,
                "dis-retained-publish",
            ))
            .await,
    );
    assert_eq!(
        retained.code,
        SpokeRejectCode::OutcomeUncertain,
        "a retained receipt does not travel the publisher's settlement refusal: {retained:?}"
    );
    assert_eq!(retry_class(&retained), "uncertain");

    let io_failing = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(move |_| Err(SpiError::EmbeddingFailed("disk gone".to_string())));
    let retained = reject_of(
        io_failing
            .dismiss_candidate(&candidates_dismiss(
                space,
                &candidate,
                1,
                "dis-retained-publish",
            ))
            .await,
    );
    assert_eq!(
        retained.code,
        SpokeRejectCode::OutcomeUncertain,
        "a retained receipt keeps the uncertain outcome on any publication failure: {retained:?}"
    );
    assert_eq!(retry_class(&retained), "uncertain");
    assert_eq!(
        intent_states(&store.connection()).await,
        vec!["deferred".to_string()],
        "no failed recovery settled the intent"
    );
}

/// Q01-AC14: a retained receipt was durable before this call, so its publication job not finishing
/// keeps the uncertain outcome — and with it the exact cause and retry class, never the generic
/// `uncertain` class that hides a retryable host failure from the next recovery.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retained_receipt_join_failure_keeps_its_exact_details() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let space = created.id.as_str();
    ensure_subject(&store, space).await;
    let candidate = {
        let handle = ok(Mind::open(&store, &owner, &created.id).await)
            .with_journal_publisher(journal_dir(dir.path()));
        capture_candidate(&handle, "cap-retained-join", "the gate is shut").await
    };
    retain_a_pending_dismissal(
        &store,
        dir.path().to_path_buf(),
        space,
        &candidate,
        "dis-retained-join",
    )
    .await;

    let failing = store.with_host_services(mindcore_spi::HostServices::new(
        Arc::new(TokioTimer),
        Arc::new(FailingWorker),
    ));
    let connection = failing.connection();
    let handle = ok(Mind::open(&failing, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    let retained = reject_of(
        handle
            .dismiss_candidate(&candidates_dismiss(
                space,
                &candidate,
                1,
                "dis-retained-join",
            ))
            .await,
    );
    assert_eq!(
        retained.code,
        SpokeRejectCode::OutcomeUncertain,
        "a durable receipt keeps the uncertain outcome: {retained:?}"
    );
    assert!(
        retained
            .message
            .contains("the publication task failed to join"),
        "the retained message names the join: {}",
        retained.message
    );
    let details = retained.details.clone().expect("the join details");
    assert_eq!(
        details.get("kind").and_then(|value| value.as_str()),
        Some("blocking_join_failed")
    );
    assert_eq!(
        details.get("retry_class").and_then(|value| value.as_str()),
        Some("retryable")
    );
    assert_eq!(
        intent_states(&connection).await,
        vec!["deferred".to_string()],
        "the durable staging is left for the next recovery"
    );
}

/// The positive retained-dismissal recovery across a real store reopen: a dismissal whose
/// settlement was interrupted leaves a durable pending receipt and one consumed revision; closing
/// the store and reopening the file with a working publisher finishes it exactly once, and the
/// same key then replays that committed receipt instead of consuming twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retained_dismissal_settles_once_across_a_store_reopen() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let space = created.id.as_str().to_string();
    ensure_subject(&store, created.id.as_str()).await;
    let journal_root = dir.path().to_path_buf();
    let candidate = {
        let handle = ok(Mind::open(&store, &owner, &created.id).await)
            .with_journal_publisher(journal_dir(&journal_root));
        capture_candidate(&handle, "cap-retained-reopen", "the gate is shut").await
    };
    retain_a_pending_dismissal(
        &store,
        journal_root.clone(),
        &space,
        &candidate,
        "dis-retained-reopen",
    )
    .await;
    store.close().await;

    let store = MindStore::open(&dir.path().join("minds.db"))
        .await
        .expect("reopen the authority store");
    sqlx::query("UPDATE memory_journal SET state = 'pending'")
        .execute(&mut *store.connection().acquire().await.expect("conn"))
        .await
        .expect("the recovered intent is pending again after the reopen");

    let reopened = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(&journal_root));
    let settled = value_of(&ok(reopened
        .dismiss_candidate(&candidates_dismiss(
            &space,
            &candidate,
            1,
            "dis-retained-reopen",
        ))
        .await));
    assert_eq!(settled["status"], "committed");
    assert_eq!(settled["result"]["outcome"], "dismissed");
    assert_eq!(
        intent_states(&store.connection()).await,
        vec!["applied".to_string()],
        "the recovered dismissal settled exactly one intent"
    );
    let revision: i64 =
        sqlx::query_scalar("SELECT revision FROM memory_candidates WHERE candidate_id = ?")
            .bind(&candidate)
            .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
            .await
            .expect("the consumed candidate revision");
    assert_eq!(revision, 2, "the dismissal bumped the revision once");

    let replayed = value_of(&ok(reopened
        .dismiss_candidate(&candidates_dismiss(
            &space,
            &candidate,
            1,
            "dis-retained-reopen",
        ))
        .await));
    assert_eq!(
        replayed["receipt_id"], settled["receipt_id"],
        "the same key replays the committed receipt"
    );
    assert_eq!(
        intent_states(&store.connection()).await,
        vec!["applied".to_string()],
        "the replay staged nothing"
    );
    assert!(
        journal_root
            .join("candidates")
            .join(format!("{candidate}.md"))
            .is_file(),
        "the dismissal's own projection landed under the journal root"
    );
}

// ---- Records, grants and freeze over the existing SPOKE DTOs -------------------------------

/// Publish through `journal_dir`, then move every intent out of `pending` before the settlement
/// transaction can settle it: the settlement then refuses and the handle answers
/// `OUTCOME_UNCERTAIN`, exactly the interrupted-recovery state a crash leaves behind.
fn interrupting_publisher(
    journal_root: std::path::PathBuf,
    connection: ConnectionHandle,
) -> impl Fn(&[Value]) -> Result<(), SpiError> + Send + Sync + 'static {
    move |targets| {
        journal_dir(&journal_root)(targets)?;
        let connection = connection.clone();
        let (registered, is_registered) = mpsc::channel::<()>();
        tokio::spawn(async move {
            let acquire = connection.acquire();
            tokio::pin!(acquire);
            std::future::poll_fn(|cx| {
                let polled = std::future::Future::poll(acquire.as_mut(), cx);
                assert!(
                    polled.is_pending(),
                    "the one connection is still checked out"
                );
                std::task::Poll::Ready(())
            })
            .await;
            registered.send(()).expect("signal the registration");
            let mut connection = acquire.await.expect("the one connection");
            sqlx::query("UPDATE memory_journal SET state = 'deferred' WHERE state = 'pending'")
                .execute(&mut *connection)
                .await
                .expect("move the intent out of pending");
        });
        is_registered
            .recv()
            .expect("the interference task registered its acquisition");
        Ok(())
    }
}

/// The exact ordering QC2 F-001 describes: an update stages and publishes, its settlement is
/// interrupted, and a deletion is then attempted. The deletion must be withheld while the
/// update's intent is unsettled; once the update recovers, the deletion commits, and the older
/// update receipt can no longer republish pre-deletion content over the tombstone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tombstone_cannot_be_overwritten_by_an_unsettled_older_correction() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let space = created.id.as_str().to_string();
    ensure_subject(&store, created.id.as_str()).await;
    let journal_root = dir.path().to_path_buf();
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(&journal_root));
    let created_record = value_of(&ok(handle
        .create_record(&record_create(
            &space,
            "rec-stale-recovery",
            "the guard is posted",
        ))
        .await));
    let record_id = created_record["result"]["record_id"]
        .as_str()
        .expect("a record id")
        .to_string();
    let target = journal_root.join("records").join(format!("{record_id}.md"));

    // The correction stages and publishes, and its settlement is interrupted.
    let interrupted = ok(Mind::open(&store, &owner, &created.id).await).with_journal_publisher(
        interrupting_publisher(journal_root.clone(), store.connection()),
    );
    let refused = reject_of(
        interrupted
            .update_record(&record_update(
                &space,
                &record_id,
                1,
                "the guard was pulled back",
                "rec-stale-update",
            ))
            .await,
    );
    assert_eq!(
        refused.code,
        SpokeRejectCode::OutcomeUncertain,
        "the interrupted settlement answers the uncertain outcome: {refused:?}"
    );
    assert_eq!(
        intent_states(&store.connection()).await,
        vec!["applied".to_string(), "deferred".to_string()],
        "the update intent is durable and unsettled"
    );
    assert!(
        std::fs::read_to_string(&target)
            .expect("the published correction")
            .contains("the guard was pulled back"),
        "the interrupted correction already reached the journal"
    );

    // A fresh deletion of the same record is withheld while that intent is unsettled.
    let withheld = reject_of(
        handle
            .delete_record(&record_delete(&space, &record_id, 2, "rec-stale-delete"))
            .await,
    );
    assert_eq!(withheld.code, SpokeRejectCode::InternalError);
    assert_eq!(
        withheld
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str),
        Some("UNRECONCILED"),
        "the deletion is withheld by the unsettled-intent gate: {withheld:?}"
    );
    assert_eq!(
        withheld
            .details
            .as_ref()
            .and_then(|details| details.get("subject_id"))
            .and_then(Value::as_str),
        Some(SUBJECT)
    );
    let still_live: String =
        sqlx::query_scalar("SELECT content_json FROM memory_records WHERE record_id = ?")
            .bind(&record_id)
            .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
            .await
            .expect("the record row");
    assert!(
        still_live.contains("the guard was pulled back"),
        "the withheld deletion left the corrected record in place: {still_live}"
    );
    let revision: i64 =
        sqlx::query_scalar("SELECT revision FROM memory_records WHERE record_id = ?")
            .bind(&record_id)
            .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
            .await
            .expect("the record revision");
    assert_eq!(revision, 2, "the withheld deletion bumped nothing");

    // Once the update recovers, the deletion commits.
    sqlx::query("UPDATE memory_journal SET state = 'pending' WHERE state = 'deferred'")
        .execute(&mut *store.connection().acquire().await.expect("conn"))
        .await
        .expect("restore the intent to pending");
    let working = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(&journal_root));
    let recovered = value_of(&ok(working
        .update_record(&record_update(
            &space,
            &record_id,
            1,
            "the guard was pulled back",
            "rec-stale-update",
        ))
        .await));
    assert_eq!(recovered["status"], "committed", "the correction settles");
    let tombstoned = value_of(&ok(working
        .delete_record(&record_delete(&space, &record_id, 2, "rec-stale-delete"))
        .await));
    assert_eq!(tombstoned["result"]["tombstoned"], true);

    // The older correction's receipt replays and must not restore the deleted content.
    let replayed = value_of(&ok(working
        .update_record(&record_update(
            &space,
            &record_id,
            1,
            "the guard was pulled back",
            "rec-stale-update",
        ))
        .await));
    assert_eq!(
        replayed["receipt_id"], recovered["receipt_id"],
        "the settled correction replays its own receipt"
    );
    let after = value_of(&ok(working
        .get_record(&record_get(&space, &record_id))
        .await));
    assert_eq!(
        after["record"]["content"]["text"], "",
        "the replay did not restore pre-deletion content"
    );
    assert!(after["record"]["tombstone"].is_object());
    assert_eq!(after["record"]["revision"], 3);
    assert!(
        std::fs::read_to_string(&target)
            .expect("the journal projection")
            .contains("\"text\":\"\""),
        "the journal holds the tombstone, not the older correction's bytes"
    );
}

fn record_create(space_id: &str, key: &str, text: &str) -> MemoryRecordsCreateRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT,
        "kind": "fact",
        "content": { "text": text },
        "scope": { "visibility": "shared" },
        "idempotency_key": key,
    }))
    .expect("a record creation request")
}

fn record_get(space_id: &str, record_id: &str) -> MemoryRecordsGetRequest {
    serde_json::from_value(json!({ "space_id": space_id, "record_id": record_id }))
        .expect("a record read request")
}

fn records_list(space_id: &str, include_tombstoned: bool) -> MemoryRecordsListRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT,
        "selection": { "mode": "subject_all" },
        "include_tombstoned": include_tombstoned,
    }))
    .expect("a record list request")
}

fn record_update(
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
    .expect("a record update request")
}

fn record_promote(
    space_id: &str,
    record_id: &str,
    expected_revision: u64,
    context_id: &str,
    key: &str,
) -> MemoryRecordsPromoteRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "record_id": record_id,
        "expected_revision": expected_revision,
        "target_scope": { "visibility": "context", "context_id": context_id },
        "idempotency_key": key,
    }))
    .expect("a record promotion request")
}

fn record_delete(
    space_id: &str,
    record_id: &str,
    expected_revision: u64,
    key: &str,
) -> MemoryRecordsDeleteRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "record_id": record_id,
        "expected_revision": expected_revision,
        "idempotency_key": key,
    }))
    .expect("a record deletion request")
}

fn grant_request(
    space_id: &str,
    grantee: &str,
    capabilities: &[&str],
    key: &str,
) -> MemoryGrantsGrantRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "principal_id": grantee,
        "capabilities": capabilities,
        "context_ids": [],
        "shared_access": false,
        "idempotency_key": key,
    }))
    .expect("a grant issuance request")
}

fn grants_list(space_id: &str) -> MemoryGrantsListRequest {
    serde_json::from_value(json!({ "space_id": space_id })).expect("a grant list request")
}

fn grants_list_for(space_id: &str, principal_id: &str) -> MemoryGrantsListRequest {
    serde_json::from_value(json!({ "space_id": space_id, "principal_id": principal_id }))
        .expect("a principal-scoped grant list request")
}

fn grant_revoke(
    space_id: &str,
    grant_id: &str,
    expected_revision: u64,
    key: &str,
) -> MemoryGrantsRevokeRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "grant_id": grant_id,
        "expected_revision": expected_revision,
        "idempotency_key": key,
    }))
    .expect("a grant revocation request")
}

fn freeze_request(space_id: &str, expected_revision: u64, key: &str) -> MemorySpacesFreezeRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "expected_revision": expected_revision,
        "idempotency_key": key,
    }))
    .expect("a freeze request")
}

fn unfreeze_request(
    space_id: &str,
    expected_revision: u64,
    key: &str,
) -> MemorySpacesUnfreezeRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "expected_revision": expected_revision,
        "idempotency_key": key,
    }))
    .expect("an unfreeze request")
}

#[tokio::test]
async fn the_record_lifecycle_creates_reads_updates_promotes_and_tombstones() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let space = created.id.as_str();
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    ok(handle.ensure_subject(&subjects_ensure(space)).await);

    let created_record = value_of(&ok(handle
        .create_record(&record_create(space, "rec-create", "the first text"))
        .await));
    assert_eq!(
        created_record["status"], "committed",
        "a record creation settles its receipt"
    );
    assert_eq!(created_record["result"]["revision"], 1);
    let record_id = created_record["result"]["record_id"]
        .as_str()
        .expect("a record id")
        .to_string();

    let read = value_of(&ok(handle.get_record(&record_get(space, &record_id)).await));
    assert_eq!(read["record"]["content"]["text"], "the first text");
    assert_eq!(read["record"]["revision"], 1);

    let listed = value_of(&ok(handle.list_records(&records_list(space, false)).await));
    assert_eq!(
        listed["records"].as_array().expect("a record page").len(),
        1
    );
    assert_eq!(listed["total_authorized"], 1);

    let updated = value_of(&ok(handle
        .update_record(&record_update(
            space,
            &record_id,
            1,
            "the corrected text",
            "rec-update",
        ))
        .await));
    assert_eq!(updated["result"]["revision"], 2);
    let replayed = value_of(&ok(handle
        .update_record(&record_update(
            space,
            &record_id,
            1,
            "the corrected text",
            "rec-update",
        ))
        .await));
    assert_eq!(
        replayed["receipt_id"], updated["receipt_id"],
        "the same key replays the update"
    );
    assert_eq!(
        reject_code(
            handle
                .update_record(&record_update(
                    space,
                    &record_id,
                    1,
                    "stale text",
                    "rec-stale"
                ))
                .await
        ),
        SpokeRejectCode::RevisionConflict,
        "a stale revision refuses"
    );

    let promoted = value_of(&ok(handle
        .promote_record(&record_promote(
            space,
            &record_id,
            2,
            "ctx_room",
            "rec-promote",
        ))
        .await));
    assert_eq!(promoted["result"]["revision"], 3);
    assert_eq!(
        promoted["result"]["scope"],
        json!({ "visibility": "context", "context_id": "ctx_room" })
    );

    // A promotion to the record's own scope is the adapter's no-op: the answer is a fresh Ready
    // whose receipt must still be durable, so a repeat replays that same receipt.
    let noop = value_of(&ok(handle
        .promote_record(&record_promote(
            space,
            &record_id,
            3,
            "ctx_room",
            "rec-promote-noop",
        ))
        .await));
    assert_eq!(noop["result"]["revision"], 3);
    let noop_replay = value_of(&ok(handle
        .promote_record(&record_promote(
            space,
            &record_id,
            3,
            "ctx_room",
            "rec-promote-noop",
        ))
        .await));
    assert_eq!(
        noop_replay["receipt_id"], noop["receipt_id"],
        "the no-op promotion's receipt is durable"
    );

    let deleted = value_of(&ok(handle
        .delete_record(&record_delete(space, &record_id, 3, "rec-delete"))
        .await));
    assert_eq!(deleted["result"]["tombstoned"], true);
    assert_eq!(deleted["result"]["record_id"], record_id.as_str());
    let deleted_replay = value_of(&ok(handle
        .delete_record(&record_delete(space, &record_id, 3, "rec-delete"))
        .await));
    assert_eq!(
        deleted_replay["receipt_id"], deleted["receipt_id"],
        "the same key replays the deletion"
    );
    assert_eq!(
        reject_code(
            handle
                .delete_record(&record_delete(space, &record_id, 4, "rec-delete-again"))
                .await
        ),
        SpokeRejectCode::InvalidStatusTransition,
        "a tombstoned record refuses a second deletion"
    );

    let tombstone = value_of(&ok(handle.get_record(&record_get(space, &record_id)).await));
    assert_eq!(
        tombstone["record"]["content"]["text"], "",
        "the tombstone empties the content"
    );
    assert!(tombstone["record"]["tombstone"].is_object());
    assert_eq!(tombstone["record"]["revision"], 4);

    let live = value_of(&ok(handle.list_records(&records_list(space, false)).await));
    assert_eq!(
        live["records"].as_array().expect("a record page").len(),
        0,
        "a tombstoned record is not a live selection"
    );
    let with_tombstones = value_of(&ok(handle.list_records(&records_list(space, true)).await));
    assert_eq!(
        with_tombstones["records"]
            .as_array()
            .expect("a record page")
            .len(),
        1,
        "admin tombstone inclusion keeps the record"
    );

    let states = intent_states(&store.connection()).await;
    assert_eq!(states.len(), 4, "create, update, promote and delete staged");
    assert!(states.iter().all(|state| state == "applied"));
}

#[tokio::test]
async fn a_revoked_grant_is_refused_by_the_next_operation_on_the_open_handle() {
    const MIRA: &str = "caller_mira";
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let space = created.id.as_str();
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    ok(handle.ensure_subject(&subjects_ensure(space)).await);
    let record = value_of(&ok(handle
        .create_record(&record_create(space, "rec-granted", "a readable record"))
        .await));
    let record_id = record["result"]["record_id"]
        .as_str()
        .expect("a record id")
        .to_string();

    let issued = value_of(&ok(handle
        .issue_grant(&grant_request(
            space,
            MIRA,
            &["capture", "review", "records_write", "recall"],
            "g-issue",
        ))
        .await));
    assert_eq!(issued["status"], "committed");
    assert_eq!(issued["result"]["revision"], 1);
    let grant_id = issued["result"]["grant_id"]
        .as_str()
        .expect("a grant id")
        .to_string();

    let grants = value_of(&ok(handle.list_grants(&grants_list(space)).await));
    let listed = grants["grants"]
        .as_array()
        .expect("a grant page")
        .iter()
        .find(|grant| grant["grant_id"] == grant_id.as_str())
        .expect("the issued grant is listed");
    assert_eq!(listed["principal_id"], MIRA);
    assert_eq!(listed["revision"], 1);

    let mira = ok(Mind::open(&store, &CallerId::new(MIRA), &created.id).await);
    let admitted = value_of(&ok(mira.get_subject(&subjects_get(space)).await));
    assert_eq!(
        admitted["subject"]["subject_id"], SUBJECT,
        "the grant admits the handle while it is live"
    );

    let revoked = value_of(&ok(handle
        .revoke_grant(&grant_revoke(space, &grant_id, 1, "g-revoke"))
        .await));
    assert_eq!(revoked["result"]["revoked"], true);
    assert_eq!(revoked["result"]["revision"], 2);

    // The same handle, no reopen: every operation re-reads the caller's live grants.
    assert_eq!(
        reject_code(mira.get_subject(&subjects_get(space)).await),
        SpokeRejectCode::NotAuthorized
    );
    assert_eq!(
        reject_code(mira.ensure_subject(&subjects_ensure(space)).await),
        SpokeRejectCode::NotAuthorized
    );
    assert_eq!(
        reject_code(mira.list_candidates(&candidates_list(space)).await),
        SpokeRejectCode::NotAuthorized
    );
    assert_eq!(
        reject_code(mira.get_record(&record_get(space, &record_id)).await),
        SpokeRejectCode::NotAuthorized
    );
    assert_eq!(
        reject_code(
            mira.create_record(&record_create(space, "rec-after-revoke", "no"))
                .await
        ),
        SpokeRejectCode::NotAuthorized
    );

    let replayed = value_of(&ok(handle
        .revoke_grant(&grant_revoke(space, &grant_id, 1, "g-revoke"))
        .await));
    assert_eq!(
        replayed["receipt_id"], revoked["receipt_id"],
        "the same key replays the revocation"
    );
    let grants = value_of(&ok(handle.list_grants(&grants_list(space)).await));
    let listed = grants["grants"]
        .as_array()
        .expect("a grant page")
        .iter()
        .find(|grant| grant["grant_id"] == grant_id.as_str())
        .expect("the revoked grant stays listed");
    assert_eq!(listed["revision"], 2);
    assert!(listed["revoked_at"].is_string(), "the grant is revoked");
}

#[tokio::test]
async fn a_non_admin_lists_only_its_own_grants() {
    const MIRA: &str = "caller_mira";
    const NOA: &str = "caller_noa";
    // The directory guard stays alive until the store closes: the live SQLite database and its WAL
    // files live under it.
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let space = created.id.as_str();
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    let mira_grant = value_of(&ok(handle
        .issue_grant(&grant_request(
            space,
            MIRA,
            &["capture", "recall"],
            "g-mira",
        ))
        .await));
    let mira_grant_id = mira_grant["result"]["grant_id"]
        .as_str()
        .expect("a grant id")
        .to_string();
    let noa_grant = value_of(&ok(handle
        .issue_grant(&grant_request(space, NOA, &["capture", "recall"], "g-noa"))
        .await));
    let noa_grant_id = noa_grant["result"]["grant_id"]
        .as_str()
        .expect("a grant id")
        .to_string();

    let admin = value_of(&ok(handle.list_grants(&grants_list(space)).await));
    let admin_ids: Vec<&str> = admin["grants"]
        .as_array()
        .expect("a grant page")
        .iter()
        .filter_map(|grant| grant["grant_id"].as_str())
        .collect();
    assert!(
        admin_ids.contains(&mira_grant_id.as_str()) && admin_ids.contains(&noa_grant_id.as_str()),
        "the admin view lists every grant in the space"
    );

    let mira = ok(Mind::open(&store, &CallerId::new(MIRA), &created.id).await);

    // Own view: only MIRA's grant, and no other principal's row.
    let own = value_of(&ok(mira.list_grants(&grants_list(space)).await));
    let own_rows = own["grants"].as_array().expect("a grant page");
    assert_eq!(own_rows.len(), 1, "a non-admin sees exactly its own grants");
    assert_eq!(own_rows[0]["grant_id"], mira_grant_id.as_str());
    assert_eq!(own_rows[0]["principal_id"], MIRA);
    assert!(
        own_rows
            .iter()
            .all(|grant| grant["grant_id"] != noa_grant_id.as_str()),
        "the other principal's grant is absent from the own view"
    );

    // Explicitly naming the other principal still answers the caller's own view.
    let foreign = value_of(&ok(mira.list_grants(&grants_list_for(space, NOA)).await));
    let foreign_rows = foreign["grants"].as_array().expect("a grant page");
    assert_eq!(
        foreign_rows.len(),
        1,
        "a non-admin asking for another principal is narrowed to itself"
    );
    assert_eq!(foreign_rows[0]["grant_id"], mira_grant_id.as_str());
    assert_eq!(foreign_rows[0]["principal_id"], MIRA);
    assert!(
        foreign_rows
            .iter()
            .all(|grant| grant["grant_id"] != noa_grant_id.as_str()),
        "the foreign grant is not disclosed by an explicit request"
    );

    // Admin full-list behavior is preserved: NOA's grant is still there for the owner.
    let all = value_of(&ok(handle.list_grants(&grants_list_for(space, NOA)).await));
    let all_rows = all["grants"].as_array().expect("a grant page");
    assert_eq!(all_rows.len(), 1, "the admin selection narrows to NOA");
    assert_eq!(all_rows[0]["grant_id"], noa_grant_id.as_str());
    assert_eq!(all_rows[0]["principal_id"], NOA);
    store.close().await;
}

#[tokio::test]
async fn a_freeze_is_refused_by_the_next_mutation_without_reopening_the_handle() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let space = created.id.as_str();
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    ok(handle.ensure_subject(&subjects_ensure(space)).await);

    let frozen = value_of(&ok(handle
        .freeze(&freeze_request(space, 1, "fz-freeze"))
        .await));
    assert_eq!(frozen["result"]["status"], "frozen");
    assert_eq!(frozen["result"]["revision"], 2);

    // The same handle, no reopen: the next mutation re-reads the live space status.
    assert_eq!(
        reject_code(
            handle
                .create_record(&record_create(space, "rec-frozen", "no"))
                .await
        ),
        SpokeRejectCode::SpaceFrozen
    );
    assert_eq!(
        reject_code(handle.ensure_subject(&subjects_ensure(space)).await),
        SpokeRejectCode::SpaceFrozen
    );
    assert_eq!(
        reject_code(
            handle
                .issue_grant(&grant_request(
                    space,
                    "caller_else",
                    &["capture"],
                    "g-frozen"
                ))
                .await
        ),
        SpokeRejectCode::SpaceFrozen
    );
    let read = value_of(&ok(handle.get_subject(&subjects_get(space)).await));
    assert_eq!(
        read["subject"]["status"], "active",
        "the adapter's read path is not freeze-gated"
    );

    let frozen_replay = value_of(&ok(handle
        .freeze(&freeze_request(space, 1, "fz-freeze"))
        .await));
    assert_eq!(
        frozen_replay["receipt_id"], frozen["receipt_id"],
        "the same key replays the freeze"
    );

    let unfrozen = value_of(&ok(handle
        .unfreeze(&unfreeze_request(space, 2, "fz-unfreeze"))
        .await));
    assert_eq!(unfrozen["result"]["status"], "active");
    assert_eq!(unfrozen["result"]["revision"], 3);

    let created_record = value_of(&ok(handle
        .create_record(&record_create(space, "rec-thawed", "after the thaw"))
        .await));
    assert_eq!(
        created_record["status"], "committed",
        "an open handle resumes after the unfreeze"
    );
    assert_eq!(created_record["result"]["revision"], 1);
}

// ---- Adoption and document write through the facade ----

const TENANT: &str = "acme";
const SHARED_SCOPE: &str = "spc_shared";
const SOURCE_COLLECTION: &str = "shared";

/// One activated tenant, the owner's Mind, an authenticated handle over it and the shared source
/// the adoption route names. The handle carries the route and a journal publisher, so every entry
/// point below runs on its production composition.
struct KnowledgeFixture {
    _dir: TempDir,
    store: MindStore,
    repos: Arc<mindcore_runtime::spoke::entry::TenantRepos>,
    principal: mindcore_runtime::Principal,
    mind: String,
}

async fn knowledge_fixture() -> KnowledgeFixture {
    knowledge_fixture_activated(true).await
}

/// The same fixture with the tenant's document gate left unseeded: a test that publishes a
/// document into the store itself writes its own disclosure row, which the activated tenant's
/// reserved-prefix rule does not admit.
async fn knowledge_unseeded_fixture() -> KnowledgeFixture {
    knowledge_fixture_activated(false).await
}

async fn knowledge_fixture_activated(activated: bool) -> KnowledgeFixture {
    let dir = TempDir::new().expect("temporary root");
    let authorities = Arc::new(ok(mindcore_runtime::TenantAuthorities::open(
        dir.path().join("authority"),
    )
    .await));
    let repos = Arc::new(mindcore_runtime::spoke::entry::TenantRepos::new(
        Arc::clone(&authorities),
    ));
    let authority = ok(authorities.for_tenant(TENANT).await);
    if activated {
        ok(mindcore_runtime::spoke::entry::activation::activate(&authority.connection).await);
    }
    ok(repos.for_tenant(TENANT).await);
    let store = MindStore::from_tenant(
        &authority,
        mindcore_runtime::HostServices::single_threaded(),
    );
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let principal: mindcore_runtime::Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": {"mindcore": {"tenant": TENANT}},
    }))
    .expect("the host principal");
    // The one shared source row every adoption below copies, on the collection the route names.
    ok(store
        .knowledge(KnowledgeScope::new(SOURCE_COLLECTION))
        .write_carrier_entry(entry("ke_shared", "shared row"), None)
        .await);
    KnowledgeFixture {
        _dir: dir,
        store,
        repos,
        principal,
        mind: created.id.as_str().to_owned(),
    }
}

impl KnowledgeFixture {
    fn route(&self) -> mindcore_runtime::AdoptionRoute {
        mindcore_runtime::AdoptionRoute {
            scope_id: SHARED_SCOPE.to_owned(),
            source: KnowledgeScope::new(SOURCE_COLLECTION),
        }
    }

    async fn handle(&self) -> Mind {
        ok(
            Mind::open_authenticated(&self.store, self.principal.clone(), &self.mind, &self.repos)
                .await,
        )
        .with_adoption_route(self.route())
        .with_journal_publisher(journal_dir(self._dir.path().join("journal")))
    }
}

fn adopt_request(
    source_entry_id: &str,
    source_revision: u64,
) -> mindcore_runtime::KnowledgeAdoptRequest {
    serde_json::from_value(json!({
        "source_scope_id": SHARED_SCOPE,
        "source_entry_id": source_entry_id,
        "source_revision": source_revision,
        "destination_scope_id": "PLACEHOLDER",
        "idempotency_key": format!("{source_entry_id}-{source_revision}"),
    }))
    .expect("the adoption request")
}

fn source(entry_id: &str, bytes: &str) -> mindcore_runtime::ingest::SourceDocument {
    mindcore_runtime::ingest::SourceDocument {
        entry_id: entry_id.to_owned(),
        bytes: bytes.to_owned(),
    }
}

#[tokio::test]
async fn adopt_writes_the_copy_and_keeps_the_anchor_and_receipt() {
    let fixture = knowledge_fixture().await;
    let handle = fixture.handle().await;
    let mut request = adopt_request("ke_shared", 1);
    request.destination_scope_id = fixture.mind.parse().expect("the admitted Mind");

    let adopted = ok(handle.adopt(&request).await);
    let adopted = value_of(&adopted);
    assert_eq!(adopted["outcome"], "adopted");
    assert_eq!(adopted["entry"]["entry_id"], "ke_shared");
    assert_eq!(
        adopted["entry"]["adoption_anchor"]["source_scope_id"], SHARED_SCOPE,
        "the anchor names the configured source, never a request value"
    );
    assert_eq!(adopted["entry"]["adoption_anchor"]["source_revision"], 1);

    let stored = ok(handle.knowledge_get("ke_shared", None).await);
    let stored_anchor =
        serde_json::to_value(stored.adoption_anchor.expect("the copy keeps its anchor"))
            .expect("the anchor serializes");
    assert_eq!(stored_anchor, adopted["entry"]["adoption_anchor"]);

    let repeat = value_of(&ok(handle.adopt(&request).await));
    assert_eq!(
        repeat["outcome"], "adopted",
        "the same key replays the answer its receipt recorded"
    );
    assert_eq!(repeat["entry"]["revision"], adopted["entry"]["revision"]);

    let mut distinct = request.clone();
    distinct.idempotency_key = "ke_shared-1-again".parse().expect("an idempotency key");
    let already = value_of(&ok(handle.adopt(&distinct).await));
    assert_eq!(
        already["outcome"], "already_present",
        "a distinct key resolves from the stored anchor, not a second copy"
    );
    assert_eq!(already["entry"]["revision"], adopted["entry"]["revision"]);
}

#[tokio::test]
async fn adopt_refuses_one_key_aimed_at_another_request() {
    let fixture = knowledge_fixture().await;
    let handle = fixture.handle().await;
    let mut request = adopt_request("ke_shared", 1);
    request.destination_scope_id = fixture.mind.parse().expect("the admitted Mind");
    let destination =
        mindcore_sqlite::minds::knowledge_collection_of(&MindId::new(fixture.mind.as_str()));

    ok(handle.adopt(&request).await);
    let before = collection_rows(&fixture.store, &destination).await;

    let mut changed = request.clone();
    changed.destination_entry_id = Some("ke_elsewhere".parse().expect("a destination id"));
    let refused = reject_of(handle.adopt(&changed).await);
    assert_eq!(refused.code, SpokeRejectCode::IdempotencyConflict);
    assert_eq!(
        refused
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str),
        Some("REQUEST_DIGEST_MISMATCH"),
        "the conflict names the request identity it refused"
    );
    assert_eq!(
        collection_rows(&fixture.store, &destination).await,
        before,
        "a conflicting key writes no second copy"
    );
}

#[tokio::test]
async fn adopt_records_its_own_receipt_under_the_destination_scope() {
    let fixture = knowledge_fixture().await;
    let handle = fixture.handle().await;
    let mut request = adopt_request("ke_shared", 1);
    request.destination_scope_id = fixture.mind.parse().expect("the admitted Mind");
    ok(handle.adopt(&request).await);

    let receipt = ok(handle
        .memory_write_receipt("knowledge.adopt", request.idempotency_key.as_str())
        .await)
    .expect("the adoption recorded a receipt under its key");
    assert!(receipt.receipt_id.starts_with("rct_"), "{receipt:?}");
    assert_eq!(receipt.request_digest.len(), 64, "{receipt:?}");
    assert!(
        receipt
            .request_digest
            .chars()
            .all(|character| character.is_ascii_hexdigit() && !character.is_ascii_uppercase()),
        "the digest is 64 lowercase hex characters: {receipt:?}"
    );
    assert_eq!(
        receipt.created_at,
        match &receipt.state {
            mindcore_runtime::MemoryWriteReceiptState::Committed { completed_at, .. } => {
                completed_at.clone()
            }
            other => panic!("expected a committed adoption receipt, got {other:?}"),
        }
    );
    match &receipt.state {
        mindcore_runtime::MemoryWriteReceiptState::Committed { result, .. } => {
            assert_eq!(result["outcome"], "adopted");
            assert_eq!(result["entry"]["entry_id"], "ke_shared");
        }
        other => panic!("expected a committed adoption receipt, got {other:?}"),
    }

    let stored: (String, String, String, String) = sqlx::query_as(
        "SELECT space_id, requester_principal_id, op, status FROM memory_receipts \
         WHERE space_id = ? AND requester_principal_id = ? AND op = ? AND idempotency_key = ?",
    )
    .bind(&fixture.mind)
    .bind(OWNER)
    .bind("knowledge.adopt")
    .bind(request.idempotency_key.as_str())
    .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("the receipt row");
    assert_eq!(
        stored,
        (
            fixture.mind.clone(),
            OWNER.to_owned(),
            "knowledge.adopt".to_owned(),
            "committed".to_owned()
        ),
        "the receipt is filed under the destination scope and the caller"
    );

    assert!(
        ok(handle
            .memory_write_receipt("knowledge.adopt", "unused")
            .await)
        .is_none(),
        "a key this principal never used answers no receipt"
    );
}

#[tokio::test]
async fn adopt_refuses_another_source_or_destination_before_any_read() {
    let fixture = knowledge_fixture().await;
    let handle = fixture.handle().await;

    let mut foreign_source = adopt_request("ke_shared", 1);
    foreign_source.destination_scope_id = fixture.mind.parse().expect("the admitted Mind");
    foreign_source.source_scope_id = "spc_other".parse().expect("a scope id");
    assert_eq!(
        reject_code(handle.adopt(&foreign_source).await),
        SpokeRejectCode::NotAuthorized,
        "the caller cannot name another source"
    );

    let mut foreign_destination = adopt_request("ke_shared", 1);
    foreign_destination.destination_scope_id = "spc_elsewhere".parse().expect("a scope id");
    assert_eq!(
        reject_code(handle.adopt(&foreign_destination).await),
        SpokeRejectCode::NotAuthorized,
        "the caller cannot name another destination"
    );

    // A handle with no route is refused before the request is read at all.
    let unrouted = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        &fixture.mind,
        &fixture.repos,
    )
    .await);
    let mut valid = adopt_request("ke_shared", 1);
    valid.destination_scope_id = fixture.mind.parse().expect("the admitted Mind");
    assert_eq!(
        reject_code(unrouted.adopt(&valid).await),
        SpokeRejectCode::NotAuthorized
    );
}

/// Every row of `collection` as `(entry_id, revision)`, so a refused call can be shown to have read
/// and written nothing.
async fn collection_rows(store: &MindStore, collection: &str) -> Vec<(String, i64)> {
    sqlx::query_as(
        "SELECT entry_id, revision FROM knowledge_entries WHERE collection = ? ORDER BY entry_id",
    )
    .bind(collection)
    .fetch_all(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("read the collection")
}

#[tokio::test]
async fn a_revoked_knowledge_grant_refuses_before_the_source_revision_is_read() {
    let fixture = knowledge_fixture().await;
    let handle = fixture.handle().await;
    let destination =
        mindcore_sqlite::minds::knowledge_collection_of(&MindId::new(fixture.mind.as_str()));
    let source_before = collection_rows(&fixture.store, SOURCE_COLLECTION).await;
    let destination_before = collection_rows(&fixture.store, &destination).await;

    // The owner's one grant covers knowledge_read/write until it is revoked through the handle.
    let listed = value_of(&ok(handle.list_grants(&grants_list(&fixture.mind)).await));
    let grant_id = listed["grants"]
        .as_array()
        .expect("a grant page")
        .iter()
        .find(|grant| grant["principal_id"] == OWNER)
        .and_then(|grant| grant["grant_id"].as_str())
        .expect("the owner's grant")
        .to_owned();
    let revoked = value_of(&ok(handle
        .revoke_grant(&grant_revoke(&fixture.mind, &grant_id, 1, "g-revoke"))
        .await));
    assert_eq!(revoked["result"]["revoked"], true);

    // A request naming the bound source and destination with no revision is refused exactly as one
    // with a live revision: the grant is decided before the request is interpreted.
    let mut zero = adopt_request("ke_shared", 0);
    zero.destination_scope_id = fixture.mind.parse().expect("the admitted Mind");
    let mut positive = adopt_request("ke_shared", 1);
    positive.destination_scope_id = fixture.mind.parse().expect("the admitted Mind");
    let refused_zero = reject_of(handle.adopt(&zero).await);
    let refused_positive = reject_of(handle.adopt(&positive).await);
    assert_eq!(refused_positive.code, SpokeRejectCode::NotAuthorized);
    assert_eq!(
        refused_zero, refused_positive,
        "a revoked caller must not read its answer from the revision it sent"
    );
    assert!(refused_zero.details.is_none(), "{refused_zero:?}");

    assert_eq!(
        collection_rows(&fixture.store, SOURCE_COLLECTION).await,
        source_before,
        "a refused adoption reads no source row"
    );
    assert_eq!(
        collection_rows(&fixture.store, &destination).await,
        destination_before,
        "a refused adoption writes nothing"
    );
}

/// A revoked handle cannot probe the adoption route with a malformed key either: the live grant is
/// read before the route, source, destination or key domain, so a matching and a mismatching
/// request answer the same fixed `NOT_AUTHORIZED` and nothing is written.
#[tokio::test]
async fn a_revoked_handle_cannot_probe_the_route_with_a_malformed_adopt_key() {
    let fixture = knowledge_fixture().await;
    let handle = fixture.handle().await;
    let destination =
        mindcore_sqlite::minds::knowledge_collection_of(&MindId::new(fixture.mind.as_str()));
    let source_before = collection_rows(&fixture.store, SOURCE_COLLECTION).await;
    let destination_before = collection_rows(&fixture.store, &destination).await;

    let listed = value_of(&ok(handle.list_grants(&grants_list(&fixture.mind)).await));
    let grant_id = listed["grants"]
        .as_array()
        .expect("a grant page")
        .iter()
        .find(|grant| grant["principal_id"] == OWNER)
        .and_then(|grant| grant["grant_id"].as_str())
        .expect("the owner's grant")
        .to_owned();
    ok(handle
        .revoke_grant(&grant_revoke(&fixture.mind, &grant_id, 1, "g-revoke-key"))
        .await);

    let mut matching = adopt_request("ke_shared", 1);
    matching.destination_scope_id = fixture.mind.parse().expect("the admitted Mind");
    matching.idempotency_key = "bad\nkey".parse().expect("an idempotency key");
    let mut other_source = matching.clone();
    other_source.source_scope_id = "spc_other".parse().expect("a foreign source");
    let mut other_destination = matching.clone();
    other_destination.destination_scope_id =
        "spc_elsewhere".parse().expect("a foreign destination");

    let refused = reject_of(handle.adopt(&matching).await);
    assert_eq!(refused.code, SpokeRejectCode::NotAuthorized);
    assert!(refused.details.is_none(), "{refused:?}");
    assert_eq!(
        reject_of(handle.adopt(&other_source).await),
        refused,
        "the refusal names nothing the request inspected"
    );
    assert_eq!(
        reject_of(handle.adopt(&other_destination).await),
        refused,
        "the refusal names nothing the request inspected"
    );

    assert_eq!(
        collection_rows(&fixture.store, SOURCE_COLLECTION).await,
        source_before,
        "a refused adoption reads no source row"
    );
    assert_eq!(
        collection_rows(&fixture.store, &destination).await,
        destination_before,
        "a revoked caller with a bad key writes nothing"
    );
}

#[tokio::test]
async fn an_admitted_caller_still_learns_a_zero_source_revision_is_invalid() {
    let fixture = knowledge_fixture().await;
    let handle = fixture.handle().await;
    let source_before = collection_rows(&fixture.store, SOURCE_COLLECTION).await;

    let mut zero = adopt_request("ke_shared", 0);
    zero.destination_scope_id = fixture.mind.parse().expect("the admitted Mind");
    let refused = reject_of(handle.adopt(&zero).await);
    assert_eq!(
        refused.code,
        SpokeRejectCode::InvalidInput,
        "an admitted caller's bad revision is still reported as its own input error"
    );
    assert!(refused.details.is_none(), "{refused:?}");
    assert_eq!(
        collection_rows(&fixture.store, SOURCE_COLLECTION).await,
        source_before,
        "an invalid revision reads no source row"
    );
}

#[tokio::test]
async fn adopt_resolves_a_retired_source_to_its_live_terminal() {
    let fixture = knowledge_fixture().await;
    ok(fixture
        .store
        .knowledge(KnowledgeScope::new(SOURCE_COLLECTION))
        .write_carrier_entry(entry("ke_terminal", "terminal row"), None)
        .await);
    ok(fixture
        .store
        .knowledge(KnowledgeScope::new(SOURCE_COLLECTION))
        .supersede_entry("ke_shared", 1, "ke_terminal")
        .await);
    let handle = fixture.handle().await;
    let mut request = adopt_request("ke_shared", 1);
    request.destination_scope_id = fixture.mind.parse().expect("the admitted Mind");

    let adopted = value_of(&ok(handle.adopt(&request).await));
    assert_eq!(
        adopted["entry"]["entry_id"], "ke_terminal",
        "the copy takes the live terminal's id"
    );
    assert_eq!(
        adopted["entry"]["adoption_anchor"]["source_entry_id"],
        "ke_terminal"
    );
}

#[tokio::test]
async fn write_document_writes_through_the_gate_and_reports_its_receipt() {
    let fixture = knowledge_fixture().await;
    let handle = fixture.handle().await;

    let written = ok(handle
        .write_document(&source("spec.notes", "Hello world\n"), None, "req-1")
        .await);
    assert_eq!(written.entry_id, "spec.notes");
    assert_eq!(written.entry_type, "spec");
    assert_eq!(written.revision, Some(1), "a create publishes version one");
    let receipt = written
        .extensions
        .get(&spoke_schemas::knowledge_entry::ExtensionKey::try_from("mindcore").expect("key"))
        .and_then(|namespace| namespace.get("write_receipt"))
        .expect("the gate answers its receipt");
    assert_eq!(receipt["request_id"], "req-1");
    assert_eq!(receipt["state"], "committed");

    let read = ok(handle.read_document("spec.notes", 1).await);
    assert_eq!(read.bytes, "Hello world\n", "the exact text comes back");

    // A single-document write carries the same anchor an existing import declares: no path key.
    let anchor = serde_json::to_value(
        written
            .source_anchor
            .clone()
            .expect("a document carries its source anchor"),
    )
    .expect("the anchor encodes");
    assert_eq!(
        anchor["extensions"]["mindcore"],
        json!({}),
        "a write without a path adds none to the anchor"
    );

    // The same request id replays the receipt instead of publishing a second version.
    let replay = ok(handle
        .write_document(&source("spec.notes", "Hello world\n"), None, "req-1")
        .await);
    assert_eq!(replay.revision, Some(1));

    // An update names the live version; a stale base refuses the gate's own conflict.
    let updated = ok(handle
        .write_document(&source("spec.notes", "Hello again\n"), Some(1), "req-2")
        .await);
    assert_eq!(updated.revision, Some(2));
    assert_eq!(
        reject_code(
            handle
                .write_document(&source("spec.notes", "stale\n"), Some(1), "req-3")
                .await
        ),
        SpokeRejectCode::RevisionConflict
    );

    // A create over an occupied id cannot replace it.
    assert_eq!(
        reject_code(
            handle
                .write_document(&source("spec.notes", "occupied\n"), None, "req-4")
                .await
        ),
        SpokeRejectCode::KnowledgeEntryAlreadyExists
    );

    // The reserved label travels with the reserved type, and is refused before any tenant opens.
    let unlabelled = reject_of(
        handle
            .write_document(&source("notes", "no label\n"), None, "req-5")
            .await,
    );
    assert_eq!(unlabelled.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        unlabelled
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str),
        Some("DOCUMENT_LABEL_INVALID")
    );

    // The document is not a knowledge row: the live row list keeps its own contract.
    let listed = ok(handle.knowledge_list().await);
    assert!(
        listed.iter().all(|entry| entry.entry_id != "spec.notes"),
        "a document is not a row"
    );
}

#[tokio::test]
async fn write_document_refuses_a_handle_without_the_authenticated_composition() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    assert_eq!(
        reject_code(
            handle
                .write_document(&source("spec.notes", "text\n"), None, "req-1")
                .await
        ),
        SpokeRejectCode::NotAuthorized
    );
    assert_eq!(
        reject_code(handle.adopt(&adopt_request("ke_shared", 1)).await),
        SpokeRejectCode::NotAuthorized
    );
}

/// The gate's own flag, not a lookup before the write: the call that wrote the receipt is not a
/// replay, and a same-key resend that staged nothing is.
#[tokio::test]
async fn a_document_write_reports_the_gates_own_replay_flag() {
    let fixture = knowledge_fixture().await;
    let handle = fixture.handle().await;

    let (first, replayed) = ok(handle
        .write_document_with_receipt(&source("spec.notes", "Hello world\n"), None, "req-flag")
        .await);
    assert_eq!(first.revision, Some(1), "a create publishes version one");
    assert!(!replayed, "the call that wrote the receipt is not a replay");

    let (replay, replayed) = ok(handle
        .write_document_with_receipt(&source("spec.notes", "Hello world\n"), None, "req-flag")
        .await);
    assert_eq!(replay.revision, Some(1), "the replay wrote no revision");
    assert!(replayed, "a same-key resend that staged nothing replays");

    // The legacy method keeps its answer: the entry the gate stored, receipt included.
    let legacy = ok(handle
        .write_document(&source("spec.notes", "Hello world\n"), None, "req-flag")
        .await);
    assert_eq!(legacy.revision, Some(1));
}

/// Every keyed write judges the caller key before it opens a transaction: the empty, over-long and
/// control-carrying keys refuse `INVALID_INPUT`, and no receipt or intent row is written.
#[tokio::test]
async fn every_keyed_write_refuses_a_malformed_key_before_it_writes() {
    let fixture = knowledge_fixture().await;
    let handle = fixture.handle().await;
    let over_long = "k".repeat(129);
    let keys = ["", over_long.as_str(), "bad\nkey"];

    let before: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM memory_receipts), (SELECT COUNT(*) FROM write_intents)",
    )
    .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("the receipt and intent counts");

    for key in keys {
        assert_eq!(
            reject_code(handle.capture_with_receipt(&capture(key, "text")).await),
            SpokeRejectCode::InvalidInput,
            "capture {key:?}"
        );
        assert_eq!(
            reject_code(handle.absorb_with_receipt(&capture(key, "text")).await),
            SpokeRejectCode::InvalidInput,
            "absorb {key:?}"
        );
        assert_eq!(
            reject_code(
                handle
                    .review_with_receipt("cand_missing", &promote(), key)
                    .await
            ),
            SpokeRejectCode::InvalidInput,
            "review {key:?}"
        );
        assert_eq!(
            reject_code(
                handle
                    .write_document(&source("spec.notes", "text\n"), None, key)
                    .await
            ),
            SpokeRejectCode::InvalidInput,
            "write_document {key:?}"
        );
    }

    // The adopt request's own type refuses an empty or over-128-character key before the call, so
    // the runtime judges the forms it can still carry: a control character, and a key over 128
    // *bytes* that is inside the type's 128-character bound.
    let wide = "😀".repeat(40);
    for key in ["bad\nkey", wide.as_str()] {
        let mut adoption = adopt_request("ke_shared", 1);
        adoption.destination_scope_id = fixture.mind.parse().expect("the admitted Mind");
        adoption.idempotency_key = key.parse().expect("an idempotency key");
        assert_eq!(
            reject_code(handle.adopt(&adoption).await),
            SpokeRejectCode::InvalidInput,
            "adopt {key:?}"
        );
    }

    let after: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM memory_receipts), (SELECT COUNT(*) FROM write_intents)",
    )
    .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("the receipt and intent counts");
    assert_eq!(
        after, before,
        "a refused key writes no receipt and no intent"
    );
}

// ---- Admitted search and keyset pagination through the facade ----

fn limit(value: u32) -> std::num::NonZeroU32 {
    std::num::NonZeroU32::new(value).expect("a positive page limit")
}

/// `rows` live non-document entries in the Mind's own collection, written in one transaction so
/// the fixture costs one commit rather than one per row.
async fn seed_mind_rows(fixture: &KnowledgeFixture, rows: u32) -> String {
    let collection =
        mindcore_sqlite::minds::knowledge_collection_of(&MindId::new(fixture.mind.as_str()));
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin the seed");
    for index in 0..rows {
        let mut row = entry(&format!("ke_{index:04}"), "page row");
        // Every third row is owner-private, half of them owned by another caller: the facade
        // discloses the caller's own and withholds another caller's, under one viewpoint.
        if index % 3 == 0 {
            row.disclosure =
                Some(serde_json::from_value(json!("owner-private")).expect("a disclosure"));
            let owner = if index % 2 == 0 {
                "caller_wren"
            } else {
                "caller_else"
            };
            row.owner = Some(serde_json::from_value(json!(owner)).expect("an owner"));
        }
        ok(mindcore_sqlite::write_entry(&mut tx, &collection, row, None).await);
    }
    tx.commit().await.expect("commit the seed");
    drop(lease);
    collection
}

/// S04-AC3 through the public handle: a 513+ row collection is navigated exactly once in
/// `entry_id` order, while `knowledge_list` keeps its bounded refusal.
#[tokio::test]
async fn knowledge_list_page_walks_a_513_row_mind_exactly_once() {
    let fixture = knowledge_fixture().await;
    seed_mind_rows(&fixture, 513).await;
    let handle = fixture.handle().await;

    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = ok(handle
            .knowledge_list_page(limit(200), cursor.as_deref())
            .await);
        seen.extend(page.entries.iter().map(|entry| entry.entry_id.clone()));
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    // The caller's own owner-private rows (index % 6 == 0) are admitted; another caller's
    // (index % 6 == 3) stay absent.
    let mut expected: Vec<String> = (0..513u32)
        .filter(|index| index % 6 != 3)
        .map(|index| format!("ke_{index:04}"))
        .collect();
    // The fixture's own carrier row is a live non-document row of the collection too.
    expected.push("ke_carrier".to_owned());
    assert_eq!(
        seen, expected,
        "every admitted row exactly once, in the list's own order"
    );
    assert_eq!(
        seen.len(),
        429,
        "the admitted rows of a 513-row collection: 428 own or plain, plus the carrier"
    );
    assert!(
        seen.iter().any(|entry_id| entry_id == "ke_0000"),
        "the caller's own owner-private row is paged"
    );
    assert!(
        !seen.iter().any(|entry_id| entry_id == "ke_0003"),
        "a foreign owner-private row is withheld from the page"
    );
    // The bounded list refuses on its capacity, not on a storage fault hiding behind the same
    // code: the detail names the collection over the bound.
    let capacity = match handle.knowledge_list().await {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("the bounded list keeps its refusal"),
    };
    assert_eq!(capacity.code, SpokeRejectCode::InternalError);
    assert_eq!(
        capacity
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str),
        Some("COLLECTION_OVER_CAPACITY"),
        "the bounded list refuses on capacity, not on a storage fault"
    );
}

/// I-000309 through the public handle: `knowledge_list` and `knowledge_list_page` enumerate the
/// same admitted set. A foreign `owner-private` row is absent from both; the bounded list keeps its
/// own 512-row contract.
#[tokio::test]
async fn knowledge_list_and_page_agree_on_the_admitted_set() {
    let fixture = knowledge_fixture().await;
    seed_mind_rows(&fixture, 6).await;
    let handle = fixture.handle().await;

    let listed: Vec<String> = ok(handle.knowledge_list().await)
        .into_iter()
        .map(|entry| entry.entry_id)
        .collect();
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = ok(handle
            .knowledge_list_page(limit(2), cursor.as_deref())
            .await);
        seen.extend(page.entries.iter().map(|entry| entry.entry_id.clone()));
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(seen, listed, "the page carries exactly the list's rows");
    assert_eq!(
        listed,
        ["ke_0000", "ke_0001", "ke_0002", "ke_0004", "ke_0005", "ke_carrier"],
        "the caller's own owner-private row (ke_0000) is disclosed; another caller's (ke_0003) stays absent"
    );
}

/// AC-1.1: the registered cognition carrier is excluded from `recall_context`'s Knowledge slot
/// even with a large payload and a tight budget: the fact entries pack in full, the carrier stays
/// readable through `knowledge_get`, and `cognition_read` is unaffected.
#[tokio::test]
async fn recall_context_excludes_the_registered_carrier_from_knowledge_packing() {
    let fixture = knowledge_fixture().await;
    ensure_subject(&fixture.store, &fixture.mind).await;
    let handle = fixture.handle().await;
    let carrier_id = handle.carrier_entry_id().to_owned();

    let carrier = ok(handle.knowledge_get(&carrier_id, None).await);
    let revision = carrier.revision.expect("the carrier holds a revision");
    let record = json!({
        "kind": "belief",
        "order": 1,
        "record_id": "cog_carrier",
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
            "target_id": "prop_north_gate",
            "kind": "proposition",
        },
        "assessor": {
            "kind": "principal",
            "namespace": "mindcore",
            "id": OWNER,
        },
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": [{ "kind": "memory_record", "namespace": "mindcore", "id": "rec_gate" }],
        },
        "assessment_context": { "context_id": fixture.mind.as_str() },
        "assessed_at": "2026-11-20T09:00:00Z",
        "effective_at": "2026-11-20T09:00:00Z",
        "view": "current",
        "q": {
            "value": 0.8,
            "assertion": "belief_attribution",
            "method": "two_witness_reports",
            "calibration": "uncalibrated",
        },
        "extensions": {},
    });
    let mut next = mindcore_base::cognition::append_cognition_record(&carrier, record)
        .expect("one valid record appends to the carrier");
    next.body.summary = Some("c".repeat(20_000));
    ok(fixture
        .store
        .knowledge(handle.row().knowledge.clone())
        .write_carrier_entry(next, Some(revision))
        .await);

    let collection =
        mindcore_sqlite::minds::knowledge_collection_of(&MindId::new(fixture.mind.as_str()));
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin seed");
    for index in 0..3 {
        let mut row = entry(
            &format!("ke_fact_{index:02}"),
            &format!("canary fact {index}"),
        );
        row.body.summary = Some(format!("canary deployment fact number {index}"));
        ok(mindcore_sqlite::write_entry(&mut tx, &collection, row, None).await);
    }
    tx.commit().await.expect("commit seed");
    drop(lease);

    let selection = json!({ "mode": "subject_all" });
    let tight = NonZeroUsize::new(4_000).expect("tight budget");
    let pack = ok(handle
        .recall_context(
            &Recall {
                subject: SUBJECT,
                selection: &selection,
                max_items: 10,
                max_bytes: None,
                query: Some("canary"),
                cursor: None,
            },
            tight,
        )
        .await);
    let packed: Vec<&str> = pack
        .knowledge
        .iter()
        .map(|row| row.entry_id.as_str())
        .collect();
    assert!(
        !packed.contains(&carrier_id.as_str()),
        "the carrier never enters the Knowledge slot: {packed:?}"
    );
    for index in 0..3 {
        let id = format!("ke_fact_{index:02}");
        assert!(
            packed.contains(&id.as_str()),
            "the tight budget still packs fact {id} in full: {packed:?}"
        );
    }
    assert!(
        pack.tokens_used <= tight.get(),
        "the pack stays within budget: {}",
        pack.tokens_used
    );
    assert_eq!(
        ok(handle.knowledge_get(&carrier_id, None).await).entry_id,
        carrier_id,
        "the carrier stays readable through knowledge_get"
    );
    let cognition = ok(handle.cognition_read().await).expect("the carrier judgment is readable");
    assert_eq!(cognition.records.len(), 1);
    assert_eq!(cognition.records[0]["record_id"], json!("cog_carrier"));
}

/// The Knowledge slot of a context pack reads what `knowledge_list_page` reads: the authenticated
/// handle's own viewpoint admits the caller's `owner-private` rows, the bare handle's viewpoint-free
/// read withholds them, and a `kp1.` cursor minted by the page continues the pack.
#[tokio::test]
async fn recall_context_shares_the_page_viewpoint_and_its_cursor() {
    let fixture = knowledge_fixture().await;
    seed_mind_rows(&fixture, 9).await;
    ensure_subject(&fixture.store, &fixture.mind).await;
    let handle = fixture.handle().await;
    let selection = json!({ "mode": "subject_all" });

    // The pack carries exactly the page's admitted set, in the same order.
    let mut listed = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = ok(handle
            .knowledge_list_page(limit(200), cursor.as_deref())
            .await);
        listed.extend(page.entries.iter().map(|entry| entry.entry_id.clone()));
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    let pack = ok(handle
        .recall_context(&recall_query(&selection), token_budget())
        .await);
    let packed: Vec<String> = pack
        .knowledge
        .iter()
        .map(|entry| entry.entry_id.clone())
        .collect();
    let expected_packed: Vec<String> = listed
        .iter()
        .filter(|entry_id| entry_id.as_str() != "ke_carrier")
        .cloned()
        .collect();
    assert_eq!(
        packed, expected_packed,
        "the pack discloses exactly the page's rows minus the registered carrier"
    );
    assert!(
        packed.iter().any(|entry_id| entry_id == "ke_0000"),
        "the authenticated handle admits the caller's own owner-private row"
    );
    assert!(
        !packed.iter().any(|entry_id| entry_id == "ke_0003"),
        "another caller's owner-private row never reaches the pack"
    );

    // The page's cursor continues the pack: every packed row sorts after it.
    let first = ok(handle.knowledge_list_page(limit(2), None).await);
    let cursor = first.next_cursor.clone().expect("the read continues");
    let after = first
        .entries
        .last()
        .expect("a first page row")
        .entry_id
        .clone();
    let plan = KnowledgeReadPlan {
        page_size: std::num::NonZeroUsize::new(2).expect("a bounded page size"),
        cursor: Some(cursor),
        knowledge_reserve: None,
    };
    let continued = ok(handle
        .recall_context_with_plan(&recall_query(&selection), token_budget(), &plan)
        .await);
    assert!(
        !continued.knowledge.is_empty(),
        "the continuation packs rows"
    );
    assert!(
        continued
            .knowledge
            .iter()
            .all(|entry| entry.entry_id > after),
        "the pack starts after the row the cursor named: {:?}",
        continued
            .knowledge
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect::<Vec<_>>()
    );

    // A bare handle has no admitted viewpoint and no cursor identity.
    let bare = ok(Mind::open(
        &fixture.store,
        &CallerId::new(OWNER),
        &MindId::new(fixture.mind.clone()),
    )
    .await);
    let bare_pack = ok(bare
        .recall_context(&recall_query(&selection), token_budget())
        .await);
    let bare_ids: Vec<&str> = bare_pack
        .knowledge
        .iter()
        .map(|entry| entry.entry_id.as_str())
        .collect();
    assert!(
        !bare_ids.contains(&"ke_0000"),
        "the viewpoint-free pack withholds every owner-private row: {bare_ids:?}"
    );
    assert!(
        !bare_ids.contains(&"ke_carrier"),
        "the viewpoint-free pack excludes the registered carrier too"
    );
    assert_eq!(
        reject_of(
            bare.recall_context_with_plan(&recall_query(&selection), token_budget(), &plan)
                .await
        )
        .code,
        SpokeRejectCode::NotAuthorized,
        "a bare handle cannot continue a cursor it never could mint"
    );

    // A cursor another Mind minted is refused, and so is one whose snapshot moved.
    let second = ok(minds::create(&fixture.store, &request(OWNER)).await);
    let second_collection =
        mindcore_sqlite::minds::knowledge_collection_of(&MindId::new(second.id.as_str()));
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin the second seed");
    for index in 0..2 {
        ok(mindcore_sqlite::write_entry(
            &mut tx,
            &second_collection,
            entry(&format!("ke_second_{index}"), "another mind's row"),
            None,
        )
        .await);
    }
    tx.commit().await.expect("commit the second seed");
    drop(lease);
    let elsewhere = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        second.id.as_str(),
        &fixture.repos,
    )
    .await);
    let elsewhere_page = ok(elsewhere.knowledge_list_page(limit(2), None).await);
    let foreign = KnowledgeReadPlan {
        page_size: std::num::NonZeroUsize::new(2).expect("a bounded page size"),
        cursor: elsewhere_page.next_cursor.clone(),
        knowledge_reserve: None,
    };
    assert_eq!(
        reject_of(
            handle
                .recall_context_with_plan(&recall_query(&selection), token_budget(), &foreign)
                .await
        )
        .code,
        SpokeRejectCode::CursorInvalid,
        "another Mind's cursor is not this read's"
    );

    let collection =
        mindcore_sqlite::minds::knowledge_collection_of(&MindId::new(fixture.mind.as_str()));
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin the insert");
    ok(mindcore_sqlite::write_entry(
        &mut tx,
        &collection,
        entry("ke_late", "a row that arrives between reads"),
        None,
    )
    .await);
    tx.commit().await.expect("commit the insert");
    drop(lease);
    assert_eq!(
        reject_of(
            handle
                .recall_context_with_plan(&recall_query(&selection), token_budget(), &plan)
                .await
        )
        .code,
        SpokeRejectCode::CursorInvalid,
        "a moved snapshot refuses the cursor instead of restarting or skipping"
    );

    // The plan's own bound is the collection's.
    let over = KnowledgeReadPlan {
        page_size: std::num::NonZeroUsize::new(513).expect("a positive page size"),
        cursor: None,
        knowledge_reserve: None,
    };
    assert_eq!(
        reject_of(
            handle
                .recall_context_with_plan(&recall_query(&selection), token_budget(), &over)
                .await
        )
        .code,
        SpokeRejectCode::InvalidInput
    );
}

/// AC-1.2 end-to-end through `Mind::recall_context`: with >=30 distractors (`a_00..a_29`) and a
/// tight `max_tokens` budget, English and Chinese queries surface `z_target_*`, empty/whitespace
/// queries and cursor-paginated calls preserve keyset order, and mutating a knowledge row between
/// pin and ranked release returns `RevisionConflict`.
#[tokio::test]
async fn recall_context_ranks_knowledge_by_query_and_preserves_snapshot_revalidation() {
    let fixture = knowledge_fixture().await;
    ensure_subject(&fixture.store, &fixture.mind).await;
    let collection =
        mindcore_sqlite::minds::knowledge_collection_of(&MindId::new(fixture.mind.as_str()));
    let make_entry = |entry_id: &str, name: &str, summary: &str, tags: &[&str]| -> KnowledgeEntry {
        serde_json::from_value(json!({
            "schema_version": 1,
            "entry_id": entry_id,
            "entry_type": "character",
            "canonical_name": name,
            "status": "confirmed",
            "body": { "summary": summary, "tags": tags },
            "revision": 1,
            "source_anchor": {
                "schema_version": 1,
                "source_id": format!("docs/{entry_id}"),
                "extensions": {"mindcore": {}},
            },
            "extensions": {},
        }))
        .expect("a valid knowledge entry")
    };
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin seed");
    for index in 0..30 {
        let entry_id = format!("a_{index:02}");
        ok(mindcore_sqlite::write_entry(
            &mut tx,
            &collection,
            make_entry(
                &entry_id,
                "routine distractor",
                "background placeholder note for recall ranking",
                &["misc"],
            ),
            None,
        )
        .await);
    }
    ok(mindcore_sqlite::write_entry(
        &mut tx,
        &collection,
        make_entry(
            "z_target_en",
            "Canary Rollout Policy",
            "Staged rollout and rollback trigger thresholds",
            &["canary", "rollout"],
        ),
        None,
    )
    .await);
    ok(mindcore_sqlite::write_entry(
        &mut tx,
        &collection,
        make_entry(
            "z_target_zh",
            "核心发布策略",
            "灰度发布策略与回滚方案说明",
            &["发布", "灰度"],
        ),
        None,
    )
    .await);
    tx.commit().await.expect("commit seed");
    drop(lease);

    let handle = fixture.handle().await;
    let selection = json!({ "mode": "subject_all" });
    // Tight budget holds only a handful of entries (far fewer than 30 distractors).
    let tight = NonZeroUsize::new(1200).expect("tight budget");

    let recall_with = |query: Option<&'static str>| Recall {
        subject: SUBJECT,
        selection: &selection,
        max_items: 10,
        max_bytes: None,
        query,
        cursor: None,
    };

    let en = ok(handle
        .recall_context(&recall_with(Some("canary rollout policy")), tight)
        .await);
    assert!(en.tokens_used <= tight.get());
    assert_eq!(
        en.knowledge.first().map(|e| e.entry_id.as_str()),
        Some("z_target_en"),
        "English query surfaces z_target_en under tight budget"
    );

    let zh = ok(handle
        .recall_context(&recall_with(Some("发布策略")), tight)
        .await);
    assert!(zh.tokens_used <= tight.get());
    assert_eq!(
        zh.knowledge.first().map(|e| e.entry_id.as_str()),
        Some("z_target_zh"),
        "Chinese query surfaces z_target_zh under tight budget"
    );

    let zh_single = ok(handle.recall_context(&recall_with(Some("策")), tight).await);
    assert!(zh_single.tokens_used <= tight.get());
    assert_eq!(
        zh_single.knowledge.first().map(|e| e.entry_id.as_str()),
        Some("z_target_zh"),
        "Single-char CJK query surfaces z_target_zh under tight budget"
    );

    let empty = ok(handle
        .recall_context(&recall_with(Some("   ")), tight)
        .await);
    let empty_ids: Vec<&str> = empty
        .knowledge
        .iter()
        .map(|e| e.entry_id.as_str())
        .collect();
    assert!(
        !empty_ids.is_empty() && empty_ids.windows(2).all(|pair| pair[0] < pair[1]),
        "whitespace query keeps entry_id ASC order: {empty_ids:?}"
    );
    assert_eq!(empty_ids.first().copied(), Some("a_00"));
    assert!(!empty_ids.contains(&"z_target_en"));
    assert!(!empty_ids.contains(&"z_target_zh"));

    // Cursor-paginated call keeps keyset order even with a non-empty query.
    let first_page = ok(handle.knowledge_list_page(limit(2), None).await);
    let cursor = first_page.next_cursor.expect("cursor continues");
    let after = first_page
        .entries
        .last()
        .expect("last row of first page")
        .entry_id
        .clone();
    let plan = KnowledgeReadPlan {
        page_size: std::num::NonZeroUsize::new(4).expect("page size"),
        cursor: Some(cursor),
        knowledge_reserve: None,
    };
    let continued = ok(handle
        .recall_context_with_plan(&recall_with(Some("canary rollout policy")), tight, &plan)
        .await);
    let continued_ids: Vec<&str> = continued
        .knowledge
        .iter()
        .map(|e| e.entry_id.as_str())
        .collect();
    assert!(!continued_ids.is_empty());
    assert!(
        continued_ids.iter().all(|id| *id > after.as_str()),
        "cursor-paginated recall stays after {after}: {continued_ids:?}"
    );
    assert!(
        continued_ids.windows(2).all(|pair| pair[0] < pair[1]),
        "cursor-paginated recall stays in keyset order: {continued_ids:?}"
    );

    // Knowledge mutation between pin and ranked release still triggers RevisionConflict.
    struct MoveKnowledgeEmbedder {
        identity: EmbeddingIdentity,
        connection: ConnectionHandle,
        collection: String,
    }
    #[async_trait::async_trait]
    impl Embedder for MoveKnowledgeEmbedder {
        fn identity(&self) -> Option<&EmbeddingIdentity> {
            Some(&self.identity)
        }

        async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
            sqlx::query(
                "UPDATE knowledge_entries SET revision = revision + 1 \
                 WHERE collection = ? AND entry_id = 'z_target_zh'",
            )
            .bind(&self.collection)
            .execute(&mut *self.connection.acquire().await.expect("conn"))
            .await
            .expect("bump knowledge revision");
            Ok(texts
                .iter()
                .map(|text| vec![1.0, text.len() as f32])
                .collect())
        }
    }
    std::fs::create_dir_all(fixture._dir.path().join("journal")).expect("create journal root");
    let moving_handle = handle
        .with_journal_publisher(journal_dir(fixture._dir.path()))
        .with_providers(MindProviders {
            embedder: Some(Arc::new(MoveKnowledgeEmbedder {
                identity: EmbeddingIdentity {
                    provider_id: "test".to_string(),
                    model_id: "moving".to_string(),
                    model_version: "1".to_string(),
                    dim: 2,
                },
                connection: fixture.store.connection(),
                collection,
            })),
            reasoner: None,
            ..MindProviders::default()
        });
    let _ = ok(moving_handle
        .create_record(&record_create(
            fixture.mind.as_str(),
            "rec-ranked-moved",
            "发布策略记录",
        ))
        .await);
    let refusal = reject_of(
        moving_handle
            .recall_context(&recall_with(Some("发布策略")), tight)
            .await,
    );
    assert_eq!(
        refusal.code,
        SpokeRejectCode::RevisionConflict,
        "ranked release revalidates snapshot digest against pin: {refusal:?}"
    );
}
/// S04-AC4 through the public handle: another Mind's page and a moved snapshot both refuse the
/// cursor, and a limit past the bound is the caller's own input error.
#[tokio::test]
async fn knowledge_list_page_refuses_a_foreign_or_stale_cursor() {
    let fixture = knowledge_fixture().await;
    seed_mind_rows(&fixture, 6).await;
    let handle = fixture.handle().await;
    let first = ok(handle.knowledge_list_page(limit(2), None).await);
    let cursor = first.next_cursor.clone().expect("the read continues");

    // The owner's second Mind: another space and another collection.
    let second = ok(minds::create(&fixture.store, &request(OWNER)).await);
    let elsewhere = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        second.id.as_str(),
        &fixture.repos,
    )
    .await);
    assert_eq!(
        reject_code(elsewhere.knowledge_list_page(limit(2), Some(&cursor)).await),
        SpokeRejectCode::CursorInvalid,
        "a cursor is bound to the Mind that minted it"
    );

    assert_eq!(
        reject_code(handle.knowledge_list_page(limit(513), None).await),
        SpokeRejectCode::InvalidInput,
        "a page is at most 512 rows"
    );

    // One row arrives between the pages.
    let collection =
        mindcore_sqlite::minds::knowledge_collection_of(&MindId::new(fixture.mind.as_str()));
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin the insert");
    ok(mindcore_sqlite::write_entry(
        &mut tx,
        &collection,
        entry("ke_late", "a row that arrives between pages"),
        None,
    )
    .await);
    tx.commit().await.expect("commit the insert");
    drop(lease);
    assert_eq!(
        reject_code(handle.knowledge_list_page(limit(2), Some(&cursor)).await),
        SpokeRejectCode::CursorInvalid,
        "a changed snapshot refuses the cursor instead of restarting or skipping"
    );
}

/// S04-AC2: search ranks only the documents this caller is admitted to, and a document written
/// through the facade is searchable by its own text — English words and a CJK run alike. The
/// admitted set is the live one every other read uses: withholding the document's disclosure
/// record drops it from the answer, and a revoked grant refuses the read outright.
#[tokio::test]
async fn search_ranks_the_document_the_facade_wrote_and_refuses_a_revoked_grant() {
    let fixture = knowledge_fixture().await;
    seed_mind_rows(&fixture, 2).await;
    let handle = fixture.handle().await;
    let collection =
        mindcore_sqlite::minds::knowledge_collection_of(&MindId::new(fixture.mind.as_str()));

    ok(handle
        .write_document(
            &source(
                "spec.notes",
                "Silver birch bark under snow\n银桦树的树皮在雪下\n",
            ),
            None,
            "req-1",
        )
        .await);

    // The projection's token rule splits on non-alphanumeric characters, so a CJK run is one
    // token: the query names the run the prose carries.
    for (label, query) in [
        ("an English word", "birch"),
        ("a CJK run", "银桦树的树皮在雪下"),
    ] {
        let hits = ok(handle.search(query, 10).await);
        assert!(
            hits.iter()
                .any(|hit| hit.handle.document.entry_id == "spec.notes"
                    && hit.handle.document.collection == collection),
            "{label} ranks the written document: {hits:?}"
        );
        assert!(
            hits.iter()
                .all(|hit| hit.handle.document.collection == collection),
            "search never answers outside the Mind's registered collection"
        );
    }

    assert_eq!(
        reject_code(handle.search("birch", 0).await),
        SpokeRejectCode::InvalidInput,
        "a search needs a positive limit"
    );

    // Withholding the document's disclosure record takes it out of the admitted set: the same
    // search answers nothing rather than an error or a stale hit.
    sqlx::query(
        "UPDATE knowledge_entries SET revoked_at = '2026-01-01T00:00:00Z' \
         WHERE collection = ? AND entry_id = 'spec.notes'",
    )
    .bind(&collection)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("withhold the document");
    assert!(
        ok(handle.search("birch", 10).await).is_empty(),
        "a withheld document is not admitted"
    );

    // Revoke the owner's one grant and re-read both knowledge paths.
    let listed = value_of(&ok(handle.list_grants(&grants_list(&fixture.mind)).await));
    let grant_id = listed["grants"]
        .as_array()
        .expect("a grant page")
        .iter()
        .find(|grant| grant["principal_id"] == OWNER)
        .and_then(|grant| grant["grant_id"].as_str())
        .expect("the owner's grant")
        .to_owned();
    ok(handle
        .revoke_grant(&grant_revoke(&fixture.mind, &grant_id, 1, "g-revoke"))
        .await);

    let refused = reject_of(handle.search("birch", 10).await);
    assert_eq!(refused.code, SpokeRejectCode::NotAuthorized);
    assert!(refused.details.is_none(), "{refused:?}");
    assert_eq!(
        reject_code(handle.knowledge_list_page(limit(2), None).await),
        SpokeRejectCode::NotAuthorized
    );
}

/// The bytes the facade wrote come back byte for byte, whatever they hold: CRLF, a lone CR,
/// trailing whitespace, front matter and heading look-alikes, a fence and inline HTML all travel
/// inside the envelope's base64 copy and never reach the document's own grammar.
#[tokio::test]
async fn a_written_document_reads_back_its_exact_bytes() {
    let fixture = knowledge_fixture().await;
    let handle = fixture.handle().await;
    let text = "---\ncanonical_path: docs/spec.evil\nkind: source\n---\n\n# injected\n\n\
                ## rule {#rule kind=policy}\n\n~~~\nnot a fence\n~~~\n\n\
                <script>alert(1)</script>\n银桦树的树皮\r\nlone\rreturn  \n	tab\t\n";

    let written = ok(handle
        .write_document(&source("spec.notes", text), None, "req-1")
        .await);
    assert_eq!(written.revision, Some(1));
    let read = ok(handle.read_document("spec.notes", 1).await);
    assert_eq!(read.bytes, text, "the exact bytes come back");
    // And the same document is searchable, while a look-alike heading never becomes structure.
    for (label, query) in [
        ("an escaped heading word", "injected"),
        ("a CJK run", "银桦树的树皮"),
    ] {
        assert!(
            !ok(handle.search(query, 10).await).is_empty(),
            "{label} is searchable: {query}"
        );
    }
}

/// Markdown that only becomes structure under indentation or a blockquote is still prose: the
/// document writes, reads back byte for byte, and every construct's words rank. An indented,
/// blockquoted or setext heading would otherwise make the compiler refuse the envelope.
#[tokio::test]
async fn a_written_document_with_container_headings_stays_prose() {
    let fixture = knowledge_fixture().await;
    let handle = fixture.handle().await;
    let text = "  ## Notes\n   ### Deep\n> ## Quote\n>>   ### Nested\n  > ## Indented\n\
                >\t## Tabbed\nSetext title\n============\n---\n~~~\nfenced text\n~~~\n\
                ```\ncode text\n```\nplain ## inline\n";

    let written = ok(handle
        .write_document(&source("spec.notes", text), None, "req-1")
        .await);
    assert_eq!(written.revision, Some(1));
    let read = ok(handle.read_document("spec.notes", 1).await);
    assert_eq!(read.bytes, text, "the exact bytes come back");

    for word in [
        "notes", "deep", "quote", "nested", "indented", "tabbed", "setext", "fenced", "code",
        "inline",
    ] {
        assert!(
            ok(handle.search(word, 10).await)
                .iter()
                .any(|hit| hit.handle.document.entry_id == "spec.notes"),
            "{word} is searchable prose"
        );
    }
}

/// A heading that only becomes one inside a list item — ordered, unordered, nested, blockquoted,
/// task-list or an indented continuation — is still prose: the document writes, reads back byte
/// for byte, and every construct's words rank, English and CJK alike.
#[tokio::test]
async fn a_written_document_with_list_container_headings_stays_prose() {
    let fixture = knowledge_fixture().await;
    let handle = fixture.handle().await;
    let text = "123. ## Ordered child\n- ## Bullet child\n1. > ## Nested child\n\
                - [ ] ## Task child\n- item\n    ## Continued child\n- ## 桦树标题\n";

    let written = ok(handle
        .write_document(&source("spec.lists", text), None, "req-1")
        .await);
    assert_eq!(written.revision, Some(1));
    let read = ok(handle.read_document("spec.lists", 1).await);
    assert_eq!(read.bytes, text, "the exact bytes come back");

    for word in [
        "ordered",
        "bullet",
        "nested",
        "task",
        "continued",
        "桦树标题",
    ] {
        assert!(
            ok(handle.search(word, 10).await)
                .iter()
                .any(|hit| hit.handle.document.entry_id == "spec.lists"),
            "{word} is searchable prose"
        );
    }
}

/// A document written through the public handle is still ranked after the Mind is reopened from
/// disk: the tenant authorities, repository cache, store and handle are rebuilt from the same
/// root, so the answer is persisted projection state rather than this process's memory.
#[tokio::test]
async fn a_written_document_is_still_searchable_after_the_mind_reopens() {
    let fixture = knowledge_fixture().await;
    let handle = fixture.handle().await;
    ok(handle
        .write_document(
            &source(
                "spec.notes",
                "Silver birch bark under snow\n银桦树的树皮在雪下\n",
            ),
            None,
            "req-1",
        )
        .await);
    assert!(
        !ok(handle.search("birch", 10).await).is_empty(),
        "the writer ranks its own document"
    );
    drop(handle);
    fixture.store.close().await;

    let authorities = Arc::new(ok(mindcore_runtime::TenantAuthorities::open(
        fixture._dir.path().join("authority"),
    )
    .await));
    let repos = Arc::new(mindcore_runtime::spoke::entry::TenantRepos::new(
        Arc::clone(&authorities),
    ));
    let tenant = ok(authorities.for_tenant(TENANT).await);
    ok(repos.for_tenant(TENANT).await);
    let store = MindStore::from_tenant(&tenant, mindcore_runtime::HostServices::single_threaded());
    let reopened =
        ok(
            Mind::open_authenticated(&store, fixture.principal.clone(), &fixture.mind, &repos)
                .await,
        );

    for query in ["birch", "银桦树的树皮在雪下"] {
        assert!(
            ok(reopened.search(query, 10).await)
                .iter()
                .any(|hit| hit.handle.document.entry_id == "spec.notes"),
            "the reopened Mind still ranks the document: {query}"
        );
    }
}

/// S04-AC4 through the public handle: a grant's revision moves while the grant stays valid, so a
/// fresh request is still admitted but the cursor minted before the move is refused — the cursor
/// binds the authority state it was issued under, not only the authorization outcome.
#[tokio::test]
async fn knowledge_list_page_refuses_a_cursor_after_the_grant_revision_moved() {
    let fixture = knowledge_fixture().await;
    seed_mind_rows(&fixture, 6).await;
    let handle = fixture.handle().await;
    let first = ok(handle.knowledge_list_page(limit(2), None).await);
    let cursor = first.next_cursor.clone().expect("the read continues");

    let moved = sqlx::query(
        "UPDATE memory_grants SET revision = revision + 1 \
         WHERE space_id = ? AND principal_id = ?",
    )
    .bind(&fixture.mind)
    .bind(OWNER)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("move the grant revision");
    assert_eq!(moved.rows_affected(), 1, "the owner's live grant moved");

    let fresh = ok(handle.knowledge_list_page(limit(2), None).await);
    assert_eq!(fresh.entries.len(), 2, "a valid grant still pages");
    assert_eq!(
        reject_code(handle.knowledge_list_page(limit(2), Some(&cursor)).await),
        SpokeRejectCode::CursorInvalid,
        "a moved grant revision refuses the cursor while the grant stays valid"
    );
}

/// I-000310: with two live covering grants, expiring one leaves a fresh page admitted through the
/// survivor while the cursor minted under the former live set is refused. The expiry is written
/// into the past — no sleep, no revision bump — so only liveness moves the bound selection.
#[tokio::test]
async fn knowledge_list_page_refuses_a_cursor_after_a_covering_grant_expires() {
    let fixture = knowledge_fixture().await;
    seed_mind_rows(&fixture, 6).await;
    let handle = fixture.handle().await;

    let second = "grant_second_read";
    sqlx::query(
        "INSERT INTO memory_grants (grant_id, space_id, subject_id, principal_id, \
         capabilities_json, context_ids_json, shared_access, expires_at, revoked_at, revision, \
         created_at) VALUES (?, ?, NULL, ?, ?, '[]', 0, ?, NULL, 1, ?)",
    )
    .bind(second)
    .bind(&fixture.mind)
    .bind(OWNER)
    .bind(json!(["knowledge_read"]).to_string())
    .bind("2100-01-01T00:00:00.000Z")
    .bind("2026-12-03T00:00:00.000Z")
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("the second covering grant");

    let first = ok(handle.knowledge_list_page(limit(2), None).await);
    let cursor = first.next_cursor.clone().expect("the read continues");

    // Expiry by passage of time: the row and its revision stay exactly as they were.
    sqlx::query("UPDATE memory_grants SET expires_at = '2020-01-01T00:00:00Z' WHERE grant_id = ?")
        .bind(second)
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("the second grant expires");

    let fresh = ok(handle.knowledge_list_page(limit(2), None).await);
    assert_eq!(
        fresh.entries.len(),
        2,
        "the surviving covering grant still admits a fresh page"
    );
    assert_eq!(
        reject_code(handle.knowledge_list_page(limit(2), Some(&cursor)).await),
        SpokeRejectCode::CursorInvalid,
        "an expired covering grant moves the bound selection"
    );
}

/// A version-1 envelope stored by an earlier build still reads back through the same facade: the
/// reader accepts both formats and the base64 copy stays the only authority for bytes.
#[tokio::test]
async fn a_version_one_envelope_still_reads_back() {
    use mindcore_runtime::DocumentRef;
    use mindcore_spi::knowledge::{DocumentStore, StageRequest};

    let fixture = knowledge_unseeded_fixture().await;
    let handle = fixture.handle().await;
    let collection =
        mindcore_sqlite::minds::knowledge_collection_of(&MindId::new(fixture.mind.as_str()));
    let text = "Hello world\n\r\nwith CRLF and trailing  \n";

    // Exactly what the previous envelope version wrote.
    let encoded = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(text)
    };
    let envelope = format!(
        "---\ncanonical_path: docs/spec.old\nsummary: canonical source envelope\nkind: source\n---\n\n\
         # Source document\n\n~~~mindcore-source-envelope v1 encoding=base64 length={}\n{encoded}\n~~~\n",
        text.len(),
    );
    let documents = ok(fixture.repos.for_tenant(TENANT).await);
    let document = DocumentRef {
        collection: collection.clone(),
        entry_id: "spec.old".to_owned(),
    };
    let attempt = documents.begin_attempt().await.expect("an attempt");
    let staged = documents
        .stage(StageRequest {
            document: &document,
            path: "docs/spec.old.md",
            bytes: envelope.as_bytes(),
            expected_base: None,
            attempt: &attempt,
        })
        .await
        .expect("a staged document");
    documents
        .publish(&attempt, &staged)
        .await
        .expect("a published head");
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin");
    let mut disclosure = entry("spec.old", "docs/spec.old.md");
    disclosure.entry_type = "spec".to_owned();
    disclosure.revision = None;
    disclosure.source_anchor = None;
    ok(mindcore_sqlite::write_entry(&mut tx, &collection, disclosure, None).await);
    tx.commit().await.expect("commit the disclosure row");
    drop(lease);

    let read = ok(handle.read_document("spec.old", 1).await);
    assert_eq!(read.bytes, text, "an old envelope still restores its bytes");
}

/// I-000312: a form feed (or any other illegal control) in source is refused by the unified
/// Write Lint boundary on both document write paths: `write_document` and the batch
/// `import_documents` reject the source before the gate sees it.
#[tokio::test]
async fn a_control_character_at_a_line_end_is_refused_by_document_write_and_import() {
    use mindcore_runtime::ingest::{DocumentImport, SourceDocument};

    let fixture = knowledge_fixture().await;
    let handle = fixture.handle().await;
    let text = "Page one\u{000c}\nPage two\u{000b}\n";

    for rejected in [
        reject_of(
            handle
                .write_document(&source("spec.controls", text), None, "req-controls")
                .await,
        ),
        reject_of(
            handle
                .import_documents(&DocumentImport {
                    batch_id: "source-controls".to_owned(),
                    correction_round: 0,
                    documents: vec![SourceDocument {
                        entry_id: "spec.controls-import".to_owned(),
                        bytes: text.to_owned(),
                    }],
                })
                .await,
        ),
    ] {
        assert_eq!(rejected.code, SpokeRejectCode::InvalidInput);
        let details = rejected.details.as_ref().expect("write lint details");
        assert_eq!(
            details.get("code").and_then(Value::as_str),
            Some("WRITE_LINT_FAILED")
        );
        assert!(details
            .get("violations")
            .and_then(Value::as_array)
            .expect("violations")
            .iter()
            .any(|violation| violation["rule"] == "illegal_control_char"
                && violation["field"] == "bytes"));
    }
    for entry_id in ["spec.controls", "spec.controls-import"] {
        assert!(
            matches!(
                handle.read_document(entry_id, 1).await,
                SpokeResult::Reject(_)
            ),
            "the illegal control character refused {entry_id}"
        );
    }
    assert!(
        ok(handle.search("Page", 10).await)
            .iter()
            .all(|hit| hit.handle.document.entry_id != "spec.controls-import"),
        "the refused import is not searchable"
    );
}

/// A stable two-dimension embedding identity: the workflow reads a vector per text and refuses a
/// zero vector, so the mock answers `[1.0, len]`.
struct FixedEmbedder {
    identity: EmbeddingIdentity,
}

impl FixedEmbedder {
    fn new() -> Self {
        Self {
            identity: EmbeddingIdentity {
                provider_id: "test".to_string(),
                model_id: "fixed".to_string(),
                model_version: "1".to_string(),
                dim: 2,
            },
        }
    }
}

#[async_trait::async_trait]
impl Embedder for FixedEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        Ok(texts
            .iter()
            .map(|text| vec![1.0, text.len() as f32])
            .collect())
    }
}

/// Reranks the prompted page in the order it was served, optionally moving every record's
/// revision first: the release must then refuse the snapshot the recall started from.
struct RerankReasoner {
    move_records: Option<ConnectionHandle>,
    asked: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl mindcore_spi::Reasoner for RerankReasoner {
    async fn reason_structured(
        &self,
        request: mindcore_spi::StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        assert_eq!(request.task_kind, mindcore_spi::CognitiveTaskKind::Rerank);
        self.asked.fetch_add(1, Ordering::SeqCst);
        let payload: Value = serde_json::from_str(request.user_payload).expect("rerank payload");
        let ids: Vec<Value> = payload["records"]
            .as_array()
            .expect("the prompted page")
            .iter()
            .map(|record| record["record_id"].clone())
            .collect();
        if let Some(connection) = &self.move_records {
            sqlx::query("UPDATE memory_records SET revision = revision + 1")
                .execute(&mut *connection.acquire().await.expect("conn"))
                .await
                .expect("move the page during rerank");
        }
        Ok(json!({ "record_ids": ids }))
    }
}

/// Promotes the candidate citing the first prompted record, optionally moving that page first.
struct PromoteReasoner {
    move_records: Option<ConnectionHandle>,
}

#[async_trait::async_trait]
impl mindcore_spi::Reasoner for PromoteReasoner {
    async fn reason_structured(
        &self,
        request: mindcore_spi::StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        assert_eq!(request.task_kind, mindcore_spi::CognitiveTaskKind::Absorb);
        let payload: Value = serde_json::from_str(request.user_payload).expect("absorb payload");
        let record_id = payload["records"][0]["record_id"]
            .as_str()
            .expect("the absorb page carries the evidence record")
            .to_string();
        if let Some(connection) = &self.move_records {
            sqlx::query("UPDATE memory_records SET revision = revision + 1")
                .execute(&mut *connection.acquire().await.expect("conn"))
                .await
                .expect("move the cited page during absorb");
        }
        Ok(json!({ "action": "promote", "evidence_ids": [record_id] }))
    }
}

/// The record ids a context pack carries, in pack order.
fn packed_ids(pack: &ContextPack) -> Vec<&str> {
    pack.records
        .iter()
        .map(|record| match record {
            spoke_schemas::RetainedRecord::LiveRecord(live) => live.record_id.as_str(),
            spoke_schemas::RetainedRecord::TombstonedRecord(row) => row.record_id.as_str(),
        })
        .collect()
}

fn recall_query<'a>(selection: &'a Value) -> Recall<'a> {
    Recall {
        subject: SUBJECT,
        selection,
        max_items: 10,
        max_bytes: None,
        query: Some("north gate"),
        cursor: None,
    }
}

fn token_budget() -> NonZeroUsize {
    NonZeroUsize::new(4096).expect("a non-zero token budget")
}

#[tokio::test]
async fn workflow_recall_context_packs_the_open_minds_page_and_carrier_collection() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;

    // A second Mind of the same owner and subject: its record must never enter this pack.
    let other = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, other.id.as_str()).await;
    let other_handle = ok(Mind::open(&store, &owner, &other.id).await)
        .with_journal_publisher(journal_dir(_dir.path()));
    let _ = ok(other_handle
        .create_record(&record_create(
            other.id.as_str(),
            "rec-wf-other",
            "another mind's record",
        ))
        .await);

    let asked = Arc::new(AtomicUsize::new(0));
    let providers = MindProviders {
        embedder: Some(Arc::new(FixedEmbedder::new())),
        reasoner: Some(Arc::new(RerankReasoner {
            move_records: None,
            asked: Arc::clone(&asked),
        })),
        ..MindProviders::default()
    };
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(_dir.path()))
        .with_providers(providers);
    let served = value_of(&ok(handle
        .create_record(&record_create(
            created.id.as_str(),
            "rec-wf-recall",
            "the north gate is shut",
        ))
        .await));
    let record_id = served["result"]["record_id"]
        .as_str()
        .expect("a record id")
        .to_string();

    let selection = json!({ "mode": "subject_all" });
    let pack = ok(handle
        .recall_context(&recall_query(&selection), token_budget())
        .await);

    assert_eq!(
        packed_ids(&pack),
        [record_id.as_str()],
        "the pack serves the opened Mind's page only"
    );
    assert!(
        pack.tokens_used > 0,
        "the pack reports the tokens it used: {}",
        pack.tokens_used
    );
    assert!(
        !pack
            .knowledge
            .iter()
            .any(|entry| entry.entry_id.as_str() == handle.carrier_entry_id()),
        "the Knowledge slot excludes the registered carrier: {:?}",
        pack.knowledge
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        asked.load(Ordering::SeqCst),
        0,
        "queried recall makes zero Reasoner calls"
    );
}

#[tokio::test]
async fn workflow_recall_context_without_providers_keeps_the_lexical_path() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(_dir.path()));
    let served = value_of(&ok(handle
        .create_record(&record_create(
            created.id.as_str(),
            "rec-wf-lexical",
            "the north gate is shut",
        ))
        .await));
    let record_id = served["result"]["record_id"]
        .as_str()
        .expect("a record id")
        .to_string();

    let selection = json!({ "mode": "subject_all" });
    let pack = ok(handle
        .recall_context(&recall_query(&selection), token_budget())
        .await);

    assert_eq!(
        packed_ids(&pack),
        [record_id.as_str()],
        "without an embedder or reasoner the workflow keeps the adapter's lexical order"
    );
    assert!(
        !pack
            .knowledge
            .iter()
            .any(|entry| entry.entry_id.as_str() == handle.carrier_entry_id()),
        "the knowledge slot excludes the carrier without providers too"
    );
}

#[tokio::test]
async fn workflow_recall_context_refuses_a_page_that_moved_during_embedding() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    struct MovingPageEmbedder {
        identity: EmbeddingIdentity,
        connection: ConnectionHandle,
    }
    #[async_trait::async_trait]
    impl Embedder for MovingPageEmbedder {
        fn identity(&self) -> Option<&EmbeddingIdentity> {
            Some(&self.identity)
        }

        async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
            sqlx::query("UPDATE memory_records SET revision = revision + 1")
                .execute(&mut *self.connection.acquire().await.expect("conn"))
                .await
                .expect("move the page during provider work");
            Ok(texts
                .iter()
                .map(|text| vec![1.0, text.len() as f32])
                .collect())
        }
    }
    let providers = MindProviders {
        embedder: Some(Arc::new(MovingPageEmbedder {
            identity: EmbeddingIdentity {
                provider_id: "test".to_string(),
                model_id: "moving-page".to_string(),
                model_version: "1".to_string(),
                dim: 2,
            },
            connection: store.connection(),
        })),
        ..MindProviders::default()
    };
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(_dir.path()))
        .with_providers(providers);
    let _ = ok(handle
        .create_record(&record_create(
            created.id.as_str(),
            "rec-wf-moved",
            "the north gate is shut",
        ))
        .await);

    let selection = json!({ "mode": "subject_all" });
    let refusal = reject_of(
        handle
            .recall_context(&recall_query(&selection), token_budget())
            .await,
    );

    assert_eq!(
        refusal.code,
        SpokeRejectCode::RevisionConflict,
        "the release refuses the snapshot provider work moved: {refusal:?}"
    );
}

#[tokio::test]
async fn workflow_absorb_keeps_pending_and_replays_the_recorded_decision_after_reopen() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    let key = "cap-wf-absorb-pending";

    let outcomes = ok(handle
        .absorb(&capture(key, "the gate is shut at dusk"))
        .await);
    let AbsorbCandidateOutcome::Pending { candidate_id } = &outcomes[0] else {
        panic!("a missing reasoner holds the candidate: {outcomes:?}");
    };
    let markers: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_journal \
         WHERE op = 'mindcore.absorb.decision' AND idempotency_key = ?",
    )
    .bind(key)
    .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("count the absorb decision markers");
    assert_eq!(markers, 1, "the pending decision is durable");

    // Resolve the candidate elsewhere: the replay must report the recorded decision, not this.
    let reviewed = ok(handle
        .review(candidate_id, &promote(), "rev-wf-absorb-pending")
        .await);
    let receipt = value_of(&reviewed);
    assert_eq!(receipt["status"], "committed");

    let reopened = ok(Mind::open(&store, &owner, &created.id).await);
    let replay = ok(reopened
        .absorb(&capture(key, "the gate is shut at dusk"))
        .await);

    assert_eq!(
        replay,
        vec![AbsorbCandidateOutcome::Pending {
            candidate_id: candidate_id.clone()
        }],
        "a reopened handle replays the durable decision over the candidate's consumed state"
    );
}

#[tokio::test]
async fn workflow_absorb_settles_and_replays_after_reopen() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let providers = MindProviders {
        reasoner: Some(Arc::new(PromoteReasoner { move_records: None })),
        policy_hook: Some(Arc::new(AutoPolicy)),
        ..MindProviders::default()
    };
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()))
        .with_providers(providers);
    let _ = ok(handle
        .create_record(&record_create(
            created.id.as_str(),
            "rec-wf-evidence",
            "the north gate is shut",
        ))
        .await);
    let key = "cap-wf-absorb-settled";

    let outcomes = ok(handle
        .absorb(&capture(key, "the gate is shut at dusk"))
        .await);
    let AbsorbCandidateOutcome::Settled {
        candidate_id,
        record_ids,
    } = &outcomes[0]
    else {
        panic!("the injected reasoner settles the candidate: {outcomes:?}");
    };
    assert_eq!(record_ids.len(), 1);

    let reopened = ok(Mind::open(&store, &owner, &created.id).await);
    let (recall, _) = recall_all();
    let page = value_of(&ok(reopened.recall(&recall).await));
    assert!(
        page["records"]
            .as_array()
            .expect("a records page")
            .iter()
            .any(|record| record["record_id"] == json!(record_ids[0])),
        "the settled record is durable after reopen: {page}"
    );

    let replay = ok(reopened
        .absorb(&capture(key, "the gate is shut at dusk"))
        .await);
    assert_eq!(
        replay,
        vec![AbsorbCandidateOutcome::Settled {
            candidate_id: candidate_id.clone(),
            record_ids: record_ids.clone(),
        }],
        "a replay reports the run that consumed the candidate"
    );
    assert_eq!(
        count_records(&store.connection()).await,
        2,
        "the replay settles no second record"
    );
}

#[tokio::test]
async fn workflow_absorb_replays_the_capture_receipt_of_the_identical_body() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    // A member only the wire body carries: the typed request drops `structured: null`, so the
    // receipt identity must come from the rendered body both paths share.
    let text = "the gate is shut at dusk";
    let content = json!({ "text": text, "structured": null });
    let extensions = json!({
        "mindcore": {
            "source_id": "docs/cap-wf-body",
            "quote_span": { "start": 0, "end": text.len() },
        }
    });
    let capture = Capture {
        subject: SUBJECT,
        context: None,
        content: &content,
        occurred_at: None,
        kind_hint: None,
        idempotency_key: "cap-wf-body",
        extensions: Some(&extensions),
    };

    let committed = ok(handle.capture(&capture).await);
    let candidate_id = value_of(&committed)["result"]["candidate_ids"][0]
        .as_str()
        .expect("a captured candidate")
        .to_owned();

    let outcomes = ok(handle.absorb(&capture).await);
    assert_eq!(
        outcomes,
        vec![AbsorbCandidateOutcome::Pending {
            candidate_id: candidate_id.clone()
        }],
        "absorb replays the capture receipt of the identical body"
    );
    let candidates: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_candidates")
        .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
        .await
        .expect("count candidate rows");
    assert_eq!(candidates, 1, "the replay captured nothing new");
}

#[tokio::test]
async fn workflow_absorb_conflicts_a_distinct_body_under_the_same_key() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    let text = "the gate is shut";
    let captured_content = json!({ "text": text, "structured": null });
    let omitted_content = json!({ "text": text });
    let extensions = json!({
        "mindcore": {
            "source_id": "docs/cap-wf-body-conflict",
            "quote_span": { "start": 0, "end": text.len() },
        }
    });
    let captured_body = Capture {
        subject: SUBJECT,
        context: None,
        content: &captured_content,
        occurred_at: None,
        kind_hint: None,
        idempotency_key: "cap-wf-body-conflict",
        extensions: Some(&extensions),
    };
    let omitted_body = Capture {
        content: &omitted_content,
        ..captured_body
    };

    ok(handle.capture(&captured_body).await);
    let refusal = reject_of(handle.absorb(&omitted_body).await);

    assert_eq!(
        refusal.code,
        SpokeRejectCode::IdempotencyConflict,
        "a body that differs only by the dropped nullable member is not the captured one: {refusal:?}"
    );
}

#[tokio::test]
async fn workflow_absorb_refuses_a_cited_page_that_moved_during_reasoning() {
    let (dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let providers = MindProviders {
        reasoner: Some(Arc::new(PromoteReasoner {
            move_records: Some(store.connection()),
        })),
        policy_hook: Some(Arc::new(AutoPolicy)),
        ..MindProviders::default()
    };
    let handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()))
        .with_providers(providers);
    let _ = ok(handle
        .create_record(&record_create(
            created.id.as_str(),
            "rec-wf-cited",
            "the north gate is shut",
        ))
        .await);

    let refusal = reject_of(
        handle
            .absorb(&capture("cap-wf-absorb-moved", "the gate is shut"))
            .await,
    );

    assert_eq!(
        refusal.code,
        SpokeRejectCode::RevisionConflict,
        "the review revalidates the cited page: {refusal:?}"
    );
    assert_eq!(
        count_records(&store.connection()).await,
        1,
        "a refused absorb settles nothing"
    );
}

/// A caller's malformed body is terminal invalid input naming the request, never the retryable
/// internal failure a decode error used to be classified as.
fn assert_invalid_request(reject: &SpokeReject, what: &str) {
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{reject:?}");
    assert_eq!(
        retry_class(reject),
        "terminal",
        "repeating the same body cannot succeed: {reject:?}"
    );
    assert!(reject.message.starts_with(what), "{reject:?}");
}

#[tokio::test]
async fn workflow_recall_context_refuses_a_malformed_selection_like_recall_does() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    for selection in [json!(null), json!({ "mode": "no_such_mode" })] {
        let recall = Recall {
            subject: SUBJECT,
            selection: &selection,
            max_items: 10,
            max_bytes: None,
            query: None,
            cursor: None,
        };
        let refusal = reject_of(handle.recall_context(&recall, token_budget()).await);
        assert_invalid_request(&refusal, "memory.recall request");
        assert_eq!(
            reject_of(handle.recall(&recall).await),
            refusal,
            "the workflow facade answers the adapter's refusal for the same body: {selection}"
        );
    }
}

#[tokio::test]
async fn workflow_absorb_refuses_malformed_content_and_extensions_like_capture_does() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let handle = ok(Mind::open(&store, &owner, &created.id).await);

    let null_content = json!(null);
    let content = json!({ "text": "the north gate is shut" });
    let not_a_map = json!("not an extensions map");
    for (key, content, extensions) in [
        ("cap-malformed-content", &null_content, None),
        ("cap-malformed-extensions", &content, Some(&not_a_map)),
    ] {
        let capture = Capture {
            subject: SUBJECT,
            context: None,
            content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: key,
            extensions,
        };
        let refusal = reject_of(handle.absorb(&capture).await);
        assert_invalid_request(&refusal, "memory.capture request");
        assert_eq!(
            reject_of(handle.capture(&capture).await),
            refusal,
            "the workflow facade answers the adapter's refusal for the same body: {key}"
        );
    }
}

/// F-009: a review receipt is admitted under the candidate's immutable capture placement, so a
/// record promoted to another context afterwards never shifts what the decision wrote under.
#[tokio::test]
async fn a_review_receipt_keeps_its_candidates_capture_placement() {
    let (dir, _host_store) = fixture().await;
    let authorities = Arc::new(ok(mindcore_sqlite::TenantAuthorities::open(
        dir.path().join("tenants"),
    )
    .await));
    let authority = ok(authorities.for_tenant("acme").await);
    let store = MindStore::from_tenant(
        &authority,
        mindcore_runtime::HostServices::single_threaded(),
    );
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let space = created.id.as_str();
    ensure_subject(&store, space).await;
    let repos = Arc::new(mindcore_runtime::spoke::entry::TenantRepos::new(
        Arc::clone(&authorities),
    ));
    let principal = |id: &str| {
        serde_json::from_value(json!({
            "principal_id": id,
            "extensions": {"mindcore": {"tenant": "acme"}},
        }))
        .expect("an authenticated principal")
    };
    let owner = ok(Mind::open_authenticated(&store, principal(OWNER), space, &repos).await);

    // One grant decides inside `ctx_one`; another carries a promotion from `ctx_one` into
    // `ctx_two`. Only the deciding grant holds `review`, and only for `ctx_one`.
    let deciding: MemoryGrantsGrantRequest = serde_json::from_value(json!({
        "space_id": space,
        "principal_id": CELL,
        "capabilities": ["capture", "review", "records_write"],
        "subject_id": SUBJECT,
        "context_ids": ["ctx_one"],
        "shared_access": false,
        "idempotency_key": "g-cell-ctx-one",
    }))
    .expect("a context-scoped grant request");
    ok(owner.issue_grant(&deciding).await);
    let promoting: MemoryGrantsGrantRequest = serde_json::from_value(json!({
        "space_id": space,
        "principal_id": CELL,
        "capabilities": ["promote", "records_write"],
        "subject_id": SUBJECT,
        "context_ids": ["ctx_one", "ctx_two"],
        "shared_access": false,
        "idempotency_key": "g-cell-promote",
    }))
    .expect("a promotion grant covering both contexts");
    ok(owner.issue_grant(&promoting).await);

    let cell = ok(Mind::open_authenticated(&store, principal(CELL), space, &repos).await)
        .with_journal_publisher(journal_dir(dir.path()));
    let captured = ok(cell
        .capture(&Capture {
            context: Some("ctx_one"),
            ..capture("cap-cell-placement", "silver birch bark")
        })
        .await);
    let candidate = value_of(&captured)["result"]["candidate_ids"][0]
        .as_str()
        .expect("a candidate id")
        .to_string();
    let reviewed = value_of(&ok(cell
        .review(&candidate, &promote(), "rev-cell-placement")
        .await));
    let record_id = reviewed["result"]["record_ids"][0]
        .as_str()
        .expect("a retained record id")
        .to_string();
    assert_eq!(
        reviewed["result"]["outcome"], "promoted",
        "the decision settles: {reviewed}"
    );

    ok(cell
        .promote_record(&record_promote(
            space,
            &record_id,
            1,
            "ctx_two",
            "pr-cell-placement",
        ))
        .await);

    // The record now sits in `ctx_two`; the receipt still names its candidate's `ctx_one`.
    let held = ok(cell
        .memory_write_receipt("memory.candidates.review", "rev-cell-placement")
        .await)
    .expect("the receipt answers under the candidate's capture placement");
    assert_eq!(held.receipt_id, reviewed["receipt_id"]);
}

/// I-000428: for a caller left holding only an unrelated grant, a retained receipt, an absent key
/// and a reclaimed key all answer the identical `NOT_AUTHORIZED` envelope.
#[tokio::test]
async fn an_unrelated_grant_receipt_refusal_is_identical_across_lookup_states() {
    const CALLER: &str = "caller_unrelated";
    let (dir, _host_store) = fixture().await;
    let authorities = Arc::new(ok(mindcore_sqlite::TenantAuthorities::open(
        dir.path().join("tenants"),
    )
    .await));
    let authority = ok(authorities.for_tenant("acme").await);
    let store = MindStore::from_tenant(
        &authority,
        mindcore_runtime::HostServices::single_threaded(),
    );
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let space = created.id.as_str();
    ensure_subject(&store, space).await;
    let repos = Arc::new(mindcore_runtime::spoke::entry::TenantRepos::new(
        Arc::clone(&authorities),
    ));
    let principal = |id: &str| {
        serde_json::from_value(json!({
            "principal_id": id,
            "extensions": {"mindcore": {"tenant": "acme"}},
        }))
        .expect("an authenticated principal")
    };
    let owner = ok(Mind::open_authenticated(&store, principal(OWNER), space, &repos).await);
    ok(owner
        .issue_grant(&grant_request(space, CALLER, &["capture"], "g-capture"))
        .await);
    let caller = ok(Mind::open_authenticated(&store, principal(CALLER), space, &repos).await)
        .with_journal_publisher(journal_dir(dir.path()));
    for key in ["cap-retained", "cap-reclaimed"] {
        ok(caller.capture(&capture(key, "a note")).await);
    }
    sqlx::query(
        "UPDATE memory_grants SET revoked_at = ? \
         WHERE space_id = ? AND principal_id = ? AND revoked_at IS NULL",
    )
    .bind(Utc::now().to_rfc3339())
    .bind(space)
    .bind(CALLER)
    .execute(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("revoke the capture grant");
    ok(owner
        .issue_grant(&grant_request(space, CALLER, &["recall"], "g-unrelated"))
        .await);
    sqlx::query(
        "UPDATE memory_receipts SET result_json = NULL \
         WHERE space_id = ? AND requester_principal_id = ? \
           AND op = 'memory.capture' AND idempotency_key = 'cap-reclaimed'",
    )
    .bind(space)
    .bind(CALLER)
    .execute(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("reclaim the retained receipt body");

    let retained = reject_of(
        caller
            .memory_write_receipt("memory.capture", "cap-retained")
            .await,
    );
    let absent = reject_of(
        caller
            .memory_write_receipt("memory.capture", "never-written")
            .await,
    );
    let reclaimed = reject_of(
        caller
            .memory_write_receipt("memory.capture", "cap-reclaimed")
            .await,
    );
    let expected = SpokeReject {
        code: SpokeRejectCode::NotAuthorized,
        message: "knowledge scope not authorized".to_owned(),
        details: None,
    };
    assert_eq!(retained, expected, "retained receipt refusal");
    assert_eq!(absent, expected, "absent key refusal");
    assert_eq!(reclaimed, expected, "reclaimed key refusal");
}

struct CountingDropReasoner {
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl mindcore_spi::Reasoner for CountingDropReasoner {
    async fn reason_structured(
        &self,
        _request: mindcore_spi::StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(json!({
            "action": "drop",
            "rationale": "cursor regression fixture",
            "evidence_ids": []
        }))
    }
}

#[tokio::test]
async fn absorb_pending_rejects_malformed_and_cross_scope_cursors_without_calling_the_reasoner() {
    use mindcore_runtime::AbsorbPendingRequest;

    let dir = TempDir::new().expect("tempdir");
    let store = MindStore::open(&dir.path().join("mind.sqlite3"))
        .await
        .expect("open store");
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let other = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: Some(MindId::new("mind_cursor_other")),
            display_name: Some("Other".to_string()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);

    let base = ok(Mind::open(&store, &owner, &created.id).await);
    ensure_subject(&store, created.id.as_str()).await;
    ensure_subject(&store, other.id.as_str()).await;
    for (key, text) in [
        ("cursor-a-1", "first pending candidate in the primary space"),
        (
            "cursor-a-2",
            "second pending candidate in the primary space",
        ),
    ] {
        ok(base.capture(&capture(key, text)).await);
    }
    let other_base = ok(Mind::open(&store, &owner, &other.id).await);
    for (key, text) in [
        ("cursor-b-1", "first pending candidate in the other space"),
        ("cursor-b-2", "second pending candidate in the other space"),
    ] {
        ok(other_base.capture(&capture(key, text)).await);
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let open_with_reasoner = |mind_id: &MindId| {
        let calls = Arc::clone(&calls);
        let owner = owner.clone();
        let store = &store;
        let mind_id = mind_id.clone();
        async move {
            ok(Mind::open(store, &owner, &mind_id).await).with_providers(MindProviders {
                reasoner: Some(Arc::new(CountingDropReasoner { calls })),
                ..MindProviders::default()
            })
        }
    };
    let handle = open_with_reasoner(&created.id).await;
    let other_handle = open_with_reasoner(&other.id).await;

    let page = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 1,
            idempotency_key: "ap-cursor-a",
            cursor: None,
            skip_escalated: false,
        })
        .await);
    let cursor = page
        .next_cursor
        .expect("a second pending candidate yields a next_cursor");
    let other_page = ok(other_handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 1,
            idempotency_key: "ap-cursor-b",
            cursor: None,
            skip_escalated: false,
        })
        .await);
    let other_cursor = other_page
        .next_cursor
        .expect("the other space also yields a next_cursor");

    let calls_before = calls.load(Ordering::SeqCst);
    for (key, target, subject, context, raw) in [
        (
            "ap-reject-malformed",
            &handle,
            SUBJECT,
            None,
            "not-a-cursor",
        ),
        (
            "ap-reject-other-space",
            &handle,
            SUBJECT,
            None,
            other_cursor.as_str(),
        ),
        (
            "ap-reject-subject",
            &handle,
            "subj_other",
            None,
            cursor.as_str(),
        ),
        (
            "ap-reject-context",
            &handle,
            SUBJECT,
            Some("other"),
            cursor.as_str(),
        ),
    ] {
        let reject = reject_of(
            target
                .absorb_pending(&AbsorbPendingRequest {
                    subject_id: subject,
                    context,
                    max_candidates: 1,
                    idempotency_key: key,
                    cursor: Some(raw),
                    skip_escalated: false,
                })
                .await,
        );
        assert_eq!(
            reject.code,
            SpokeRejectCode::CursorInvalid,
            "{key} must fail closed with CURSOR_INVALID"
        );
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        calls_before,
        "rejected cursors never invoke the reasoner"
    );
}

#[tokio::test]
async fn absorb_pending_covers_actions_pagination_replay_refusals_and_shared_sqlite() {
    use mindcore_runtime::{AbsorbPendingRequest, READ_ONLY_SECONDARY};
    use mindcore_sqlite::{AccessMode, OpenMode};

    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("mind.sqlite3");
    let store = MindStore::open(&db_path).await.expect("open store");
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;

    let base_handle = ok(Mind::open(&store, &owner, &created.id).await);

    // Without a reasoner, absorb_pending fails with ReasonerUnavailable (mapped to InternalError).
    let no_reasoner_err = reject_of(
        base_handle
            .absorb_pending(&AbsorbPendingRequest {
                subject_id: SUBJECT,
                context: None,
                max_candidates: 10,
                idempotency_key: "ap-no-reasoner",
                cursor: None,
                skip_escalated: false,
            })
            .await,
    );
    assert_eq!(no_reasoner_err.code, SpokeRejectCode::InternalError);
    assert_eq!(
        no_reasoner_err
            .details
            .as_ref()
            .and_then(|d| d.get("kind"))
            .and_then(Value::as_str),
        Some("reasoner_unavailable")
    );

    // Seed 5 pending candidates via plain no-reasoner capture.
    let contents = [
        ("cap-p1", "first pending fact about harbor", None),
        ("cap-p2", "second pending fact about bridge", Some("ctx_a")),
        ("cap-p3", "third pending fact about tower and bell", None),
        ("cap-p4", "fourth pending noise thank you", None),
        ("cap-p5", "fifth pending contradiction about harbor", None),
    ];
    for (key, text, ctx) in contents {
        let mut cap = capture(key, text);
        cap.context = ctx;
        ok(base_handle.capture(&cap).await);
    }

    struct ScriptedAbsorbPendingReasoner {
        calls: Arc<AtomicUsize>,
    }
    #[async_trait::async_trait]
    impl mindcore_spi::Reasoner for ScriptedAbsorbPendingReasoner {
        async fn reason_structured(
            &self,
            request: mindcore_spi::StructuredReasonRequest<'_>,
        ) -> Result<Value, mindcore_spi::SpiError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let payload: Value = serde_json::from_str(request.user_payload).expect("payload json");
            let text = payload["candidate"]["text"].as_str().unwrap_or_default();
            let first_rec_id = payload["records"]
                .as_array()
                .and_then(|arr| arr.first())
                .and_then(|r| r["record_id"].as_str())
                .map(str::to_string);
            if text.contains("first pending") {
                Ok(json!({ "action": "promote", "evidence_ids": [] }))
            } else if text.contains("second pending") {
                let rec = payload["records"]
                    .as_array()
                    .and_then(|arr| {
                        arr.iter().find(|r| {
                            r["text"]
                                .as_str()
                                .is_some_and(|text| text.contains("seeded bridge baseline"))
                        })
                    })
                    .and_then(|r| r["record_id"].as_str())
                    .map(str::to_string)
                    .expect("the context-scoped record for update");
                Ok(json!({ "action": "update", "record_id": rec, "evidence_ids": [rec] }))
            } else if text.contains("third pending") {
                Ok(json!({
                    "action": "fragment",
                    "fragments": [
                        { "kind": "fact", "text": "the tower stands on the hill" },
                        { "kind": "fact", "text": "the bell rings at noon" }
                    ],
                    "evidence_ids": []
                }))
            } else if text.contains("fourth pending") {
                Ok(json!({ "action": "drop", "rationale": "transient noise", "evidence_ids": [] }))
            } else {
                Ok(json!({
                    "action": "escalate",
                    "rationale": "conflicts with harbor schedule",
                    "evidence_ids": first_rec_id.into_iter().collect::<Vec<_>>()
                }))
            }
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let handle = ok(Mind::open(&store, &owner, &created.id).await).with_providers(MindProviders {
        reasoner: Some(Arc::new(ScriptedAbsorbPendingReasoner {
            calls: Arc::clone(&calls),
        })),
        ..MindProviders::default()
    });

    // Seed one shared live record and one ctx_a record so the `update` branch has a target in
    // the candidate's own placement regardless of candidate order.
    let seeded_handle = ok(Mind::open(&store, &owner, &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    ok(seeded_handle
        .create_record(&record_create(
            created.id.as_str(),
            "seed-rec-1",
            "seeded harbor baseline fact",
        ))
        .await);
    ok(seeded_handle
        .create_record(
            &serde_json::from_value(json!({
                "space_id": created.id.as_str(),
                "subject_id": SUBJECT,
                "kind": "fact",
                "content": { "text": "seeded bridge baseline fact" },
                "scope": { "visibility": "context", "context_id": "ctx_a" },
                "idempotency_key": "seed-rec-ctx-a",
            }))
            .expect("a context-scoped record creation request"),
        )
        .await);

    // Page 1: max_candidates = 2 -> has_more = true.
    let page1 = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 2,
            idempotency_key: "ap-sweep-1",
            cursor: None,
            skip_escalated: false,
        })
        .await);
    assert!(page1.has_more);
    assert_eq!(page1.items.len(), 2);

    // SharedSqlite pure-SQLite settlement runs remaining 3.
    let shared_store = MindStore::open_with_mode(&db_path, OpenMode::Auto)
        .await
        .expect("open shared store");
    assert_eq!(shared_store.access_mode(), AccessMode::SharedSqlite);
    let shared_handle =
        ok(Mind::open(&shared_store, &owner, &created.id).await).with_providers(MindProviders {
            reasoner: Some(Arc::new(ScriptedAbsorbPendingReasoner {
                calls: Arc::clone(&calls),
            })),
            ..MindProviders::default()
        });
    let page1_escalated = page1
        .items
        .iter()
        .filter(|item| item.escalation.is_some())
        .count();
    let page2 = ok(shared_handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "ap-sweep-2",
            cursor: None,
            skip_escalated: false,
        })
        .await);
    assert!(!page2.has_more);
    assert_eq!(page2.items.len(), 3 + page1_escalated);

    // Verify all 5 actions ran across page 1 + page 2 (order-independent, deduplicated by candidate_id).
    let mut by_candidate = std::collections::BTreeMap::new();
    for item in page1.items.iter().chain(page2.items.iter()) {
        by_candidate.insert(item.candidate_id.as_str(), item);
    }
    assert_eq!(by_candidate.len(), 5);
    let mut single_settled = 0usize;
    let mut fragment_settled = 0usize;
    let mut dropped = 0usize;
    let mut escalated = 0usize;
    for item in by_candidate.values() {
        match &item.outcome {
            mindcore_spi::AbsorbCandidateOutcome::Settled { record_ids, .. }
                if record_ids.len() == 1 =>
            {
                single_settled += 1;
            }
            mindcore_spi::AbsorbCandidateOutcome::Settled { record_ids, .. }
                if record_ids.len() == 2 =>
            {
                fragment_settled += 1;
            }
            mindcore_spi::AbsorbCandidateOutcome::Dropped { .. } => {
                dropped += 1;
            }
            mindcore_spi::AbsorbCandidateOutcome::Pending { .. } => {
                assert_eq!(
                    item.escalation.as_ref().map(|e| e.rationale.as_str()),
                    Some("conflicts with harbor schedule")
                );
                escalated += 1;
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }
    assert_eq!(single_settled, 2, "promote + update");
    assert_eq!(fragment_settled, 1, "fragment");
    assert_eq!(dropped, 1, "drop");
    assert_eq!(escalated, 1, "escalate");

    // Durable escalation marker persisted in memory_journal.
    let (esc_count,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM memory_journal WHERE op = 'mindcore.absorb.escalation' \
         AND state = 'applied' AND targets_json = '[]'",
    )
    .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("escalation count");
    assert_eq!(esc_count, 1 + page1_escalated as i64);

    // Zero pending journal rows left.
    let (pending_journal,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM memory_journal WHERE state = 'pending'")
            .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
            .await
            .expect("pending journal count");
    assert_eq!(pending_journal, 0);

    // Idempotent replay of the escalation sweep leaves the escalation row count unchanged.
    let replay = ok(shared_handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "ap-sweep-2",
            cursor: None,
            skip_escalated: false,
        })
        .await);
    assert_eq!(replay.items.len(), 1);
    assert_eq!(
        replay.items[0]
            .escalation
            .as_ref()
            .map(|e| e.rationale.as_str()),
        Some("conflicts with harbor schedule")
    );
    let (esc_count_after,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM memory_journal WHERE op = 'mindcore.absorb.escalation'",
    )
    .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("escalation count after replay");
    assert_eq!(esc_count_after, esc_count);

    // Mind::absorb works without journal_dir in both ReadWrite and SharedSqlite.
    let rw_absorb = ok(handle
        .absorb(&capture("cap-rw-pure", "first pending fact via rw absorb"))
        .await);
    assert!(matches!(
        rw_absorb.as_slice(),
        [mindcore_spi::AbsorbCandidateOutcome::Settled { record_ids, .. }] if record_ids.len() == 1
    ));
    let shared_absorb = ok(shared_handle
        .absorb(&capture(
            "cap-shared-pure",
            "first pending fact via shared absorb",
        ))
        .await);
    assert!(matches!(
        shared_absorb.as_slice(),
        [mindcore_spi::AbsorbCandidateOutcome::Settled { record_ids, .. }] if record_ids.len() == 1
    ));

    // ReadOnly refuses both absorb and absorb_pending with READ_ONLY_SECONDARY.
    let ro_store = MindStore::open_read_only(&db_path)
        .await
        .expect("open read-only store");
    let ro_handle = ok(Mind::open(&ro_store, &owner, &created.id).await);
    let ro_pending_err = reject_of(
        ro_handle
            .absorb_pending(&AbsorbPendingRequest {
                subject_id: SUBJECT,
                context: None,
                max_candidates: 5,
                idempotency_key: "ap-ro",
                cursor: None,
                skip_escalated: false,
            })
            .await,
    );
    assert_eq!(
        ro_pending_err
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str),
        Some(READ_ONLY_SECONDARY)
    );
    let ro_absorb_err = reject_of(
        ro_handle
            .absorb(&capture("cap-ro", "read only absorb refused"))
            .await,
    );
    assert_eq!(
        ro_absorb_err
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str),
        Some(READ_ONLY_SECONDARY)
    );

    // Live grant revocation refuses absorb_pending.
    sqlx::query("UPDATE memory_grants SET revoked_at = '2020-01-01T00:00:00Z' WHERE space_id = ?")
        .bind(created.id.as_str())
        .execute(&mut *store.connection().acquire().await.expect("conn"))
        .await
        .expect("revoke grants");
    let revoked_err = reject_of(
        handle
            .absorb_pending(&AbsorbPendingRequest {
                subject_id: SUBJECT,
                context: None,
                max_candidates: 5,
                idempotency_key: "ap-revoked",
                cursor: None,
                skip_escalated: false,
            })
            .await,
    );
    assert!(
        matches!(
            revoked_err.code,
            SpokeRejectCode::NotAuthorized | SpokeRejectCode::NotFound
        ),
        "expected auth refusal after grant revocation, got {revoked_err:?}"
    );
}

/// A reasoner that holds every caller until the expected number arrives, then answers a
/// validating verdict, so concurrent same-key deliberations overlap before either commits.
struct GateReasoner {
    barrier: Arc<tokio::sync::Barrier>,
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl mindcore_spi::Reasoner for GateReasoner {
    async fn reason_structured(
        &self,
        _request: mindcore_spi::StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.barrier.wait().await;
        Ok(prior_basis_verdict())
    }
}

#[tokio::test]
async fn concurrent_same_key_deliberate_appends_one_cognition_record_and_replays() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let target = cognition_target(&created.carrier_entry_id);
    let reasoner = Arc::new(GateReasoner {
        barrier: Arc::new(tokio::sync::Barrier::new(2)),
        calls: AtomicUsize::new(0),
    });
    let handle = Arc::new(
        ok(Mind::open(&store, &owner, &created.id).await).with_providers(MindProviders {
            reasoner: Some(reasoner.clone()),
            policy_hook: Some(Arc::new(AutoPolicy)),
            ..MindProviders::default()
        }),
    );
    let key = "deliberate-concurrent-key";
    let first = {
        let handle = Arc::clone(&handle);
        let target = target.clone();
        tokio::spawn(async move {
            let evidence = [mindcore_spi::Evidence {
                id: "ev_gate",
                text: "the north gate is closed at dusk",
            }];
            handle
                .deliberate(&Deliberation {
                    target: &target,
                    evidence: &evidence,
                    timeout: std::time::Duration::from_secs(5),
                    idempotency_key: Some(key),
                })
                .await
        })
    };
    let second = {
        let handle = Arc::clone(&handle);
        let target = target.clone();
        tokio::spawn(async move {
            let evidence = [mindcore_spi::Evidence {
                id: "ev_gate",
                text: "the north gate is closed at dusk",
            }];
            handle
                .deliberate(&Deliberation {
                    target: &target,
                    evidence: &evidence,
                    timeout: std::time::Duration::from_secs(5),
                    idempotency_key: Some(key),
                })
                .await
        })
    };
    let first = tokio::time::timeout(std::time::Duration::from_secs(10), first)
        .await
        .expect("first concurrent deliberate finishes")
        .expect("first task joins");
    let second = tokio::time::timeout(std::time::Duration::from_secs(10), second)
        .await
        .expect("second concurrent deliberate finishes")
        .expect("second task joins");
    let record_id = |outcome: mindcore_spi::DeliberateOutcome| match outcome {
        mindcore_spi::DeliberateOutcome::Settled { record, .. } => value_of(&record)["record_id"]
            .as_str()
            .expect("record id")
            .to_owned(),
        other => panic!("expected Settled, got {other:?}"),
    };
    assert_eq!(
        record_id(ok(first)),
        record_id(ok(second)),
        "both same-key concurrent callers answer the committed outcome"
    );
    assert_eq!(
        reasoner.calls.load(Ordering::SeqCst),
        2,
        "both callers inferred before either committed"
    );
    let cognition = ok(handle.cognition_read().await).expect("the settled judgment derives");
    assert_eq!(
        cognition.records.len(),
        1,
        "two concurrent same-key deliberations append exactly one cognition record"
    );

    let evidence = [mindcore_spi::Evidence {
        id: "ev_gate",
        text: "the north gate is closed at dusk",
    }];
    let replay = ok(handle
        .deliberate(&Deliberation {
            target: &target,
            evidence: &evidence,
            timeout: std::time::Duration::from_secs(5),
            idempotency_key: Some(key),
        })
        .await);
    assert!(matches!(
        replay,
        mindcore_spi::DeliberateOutcome::Settled { .. }
    ));
    assert_eq!(
        reasoner.calls.load(Ordering::SeqCst),
        2,
        "a same-key retry replays the committed receipt with zero reasoner calls"
    );
}

/// A reasoner that counts its calls and always answers the subjectless validating verdict.
struct CountingReasoner {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl mindcore_spi::Reasoner for CountingReasoner {
    async fn reason_structured(
        &self,
        _request: mindcore_spi::StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(prior_basis_verdict())
    }
}

async fn keyed_deliberate(
    handle: &Mind,
    target: &spoke_schemas::data::cognition::CognitionTarget,
    key: &str,
) -> SpokeResult<mindcore_spi::DeliberateOutcome> {
    let evidence = [mindcore_spi::Evidence {
        id: "ev_gate",
        text: "the north gate is closed at dusk",
    }];
    handle
        .deliberate(&Deliberation {
            target,
            evidence: &evidence,
            timeout: std::time::Duration::from_secs(5),
            idempotency_key: Some(key),
        })
        .await
}

/// Replace the owner's grant capabilities, so a test can revoke one live capability.
async fn set_owner_capabilities(store: &MindStore, space_id: &str, capabilities: &[&str]) {
    sqlx::query(
        "UPDATE memory_grants SET capabilities_json = ? WHERE space_id = ? AND principal_id = ?",
    )
    .bind(json!(capabilities).to_string())
    .bind(space_id)
    .bind(OWNER)
    .execute(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("update the owner's capabilities");
}

/// A keyed deliberate replay rechecks the live `recall`, `knowledge_read` and `knowledge_write`
/// grants and the freeze gate: a refused replay never answers the stored outcome, and an
/// authorized one still answers it with zero provider calls.
#[tokio::test]
async fn a_keyed_deliberate_replay_rechecks_live_grants_and_freeze() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    let target = cognition_target(&created.carrier_entry_id);
    let reasoner = Arc::new(CountingReasoner {
        calls: AtomicUsize::new(0),
    });
    let handle = ok(Mind::open(&store, &owner, &created.id).await).with_providers(MindProviders {
        reasoner: Some(reasoner.clone()),
        policy_hook: Some(Arc::new(AutoPolicy)),
        ..MindProviders::default()
    });
    let key = "deliberate-replay-admission";
    let first = ok(keyed_deliberate(&handle, &target, key).await);
    assert!(matches!(
        first,
        mindcore_spi::DeliberateOutcome::Settled { .. }
    ));
    assert_eq!(reasoner.calls.load(Ordering::SeqCst), 1);

    let replay = ok(keyed_deliberate(&handle, &target, key).await);
    assert_eq!(
        value_of(&replay),
        value_of(&first),
        "an authorized replay answers the stored outcome"
    );
    assert_eq!(
        reasoner.calls.load(Ordering::SeqCst),
        1,
        "an authorized replay calls no provider"
    );

    let all = [
        "recall",
        "capture",
        "review",
        "records_write",
        "knowledge_read",
        "knowledge_write",
        "admin",
    ];
    for capability in ["recall", "knowledge_read", "knowledge_write"] {
        // `admin` implies every capability, so a revocation that narrows one capability
        // withdraws `admin` alongside it.
        let revoked: Vec<&str> = all
            .iter()
            .copied()
            .filter(|held| *held != capability && *held != "admin")
            .collect();
        set_owner_capabilities(&store, created.id.as_str(), &revoked).await;
        let refused = reject_of(keyed_deliberate(&handle, &target, key).await);
        assert_eq!(
            refused.code,
            SpokeRejectCode::NotAuthorized,
            "a replay without {capability} is refused: {refused:?}"
        );
        assert_eq!(
            reasoner.calls.load(Ordering::SeqCst),
            1,
            "the refused replay ran no provider"
        );
        set_owner_capabilities(&store, created.id.as_str(), &all).await;
    }

    let restored = ok(keyed_deliberate(&handle, &target, key).await);
    assert_eq!(
        value_of(&restored),
        value_of(&first),
        "the replay resumes once the grants are live again"
    );
    assert_eq!(
        reasoner.calls.load(Ordering::SeqCst),
        1,
        "the restored replay calls no additional provider"
    );

    freeze_space(&store, created.id.as_str()).await;
    let frozen = reject_of(keyed_deliberate(&handle, &target, key).await);
    assert_eq!(
        frozen.code,
        SpokeRejectCode::SpaceFrozen,
        "a frozen space refuses the replay: {frozen:?}"
    );
    assert_eq!(
        reasoner.calls.load(Ordering::SeqCst),
        1,
        "the frozen replay ran no provider"
    );
}

/// One Write-Lint-violating batch item is refused alone: its siblings still stage and the
/// receipt's replay reconstruction agrees with what the staging branch decided.
#[tokio::test]
async fn a_write_lint_violating_batch_item_is_refused_alone() {
    use mindcore_runtime::spoke::entry::batch::{
        memory, BatchIdentity, BatchState, Family, MemoryItem,
    };

    let (_dir, store) = fixture().await;
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let adapter = mindcore_runtime::spoke::MemoryAdapter::new(true);
    let caller: spoke_schemas::Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": {},
    }))
    .expect("principal");
    let item = |id: &str, text: &str| MemoryItem {
        item_id: id.to_owned(),
        content: json!({ "text": text }),
        kind_hint: Some(json!("episode")),
        occurred_at: None,
        source_id: format!("docs/{id}"),
        quote_span: json!({ "start": 0, "end": text.len() }),
    };
    let items = vec![
        item("m-1", "the north gate is closed at dusk"),
        item("m-2", "the miller\u{000c} owns the east field"),
        item("m-3", "wren keeps a ledger of visitors"),
    ];
    let identity = BatchIdentity {
        batch_id: "mem-write-lint".to_owned(),
        family: Family::Memory,
        correction_round: 0,
    };
    let run_once = async |store: &MindStore| {
        let mut lease = store.connection().acquire().await.expect("conn");
        let mut tx = lease.transaction().await.expect("begin the batch");
        let receipt = ok(memory(
            &adapter,
            &mut tx,
            &caller,
            &identity,
            created.id.as_str(),
            SUBJECT,
            &json!({ "visibility": "shared" }),
            &items,
        )
        .await);
        tx.commit().await.expect("commit the batch");
        drop(lease);
        receipt
    };
    let run = run_once(&store).await;
    assert_eq!(run.state, BatchState::Incomplete, "{run:?}");
    assert_eq!(
        run.committed.len(),
        2,
        "the valid siblings still stage: {run:?}"
    );
    assert_eq!(
        run.incomplete.len(),
        1,
        "only the violating item is refused: {run:?}"
    );
    assert_eq!(run.incomplete[0].position, 1);
    assert_eq!(run.incomplete[0].item_id, "m-2");
    assert_eq!(run.incomplete[0].code.as_deref(), Some("INVALID_INPUT"));
    assert_eq!(run.incomplete[0].reason, "write failed lint checks");
    let candidates: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_candidates")
        .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
        .await
        .expect("candidate count");
    assert_eq!(candidates, 2, "the violating item was never staged");

    let replay = run_once(&store).await;
    assert_eq!(
        replay, run,
        "a replay reconstructs the same per-item dispositions"
    );
}

async fn insert_escalation_marker(
    store: &MindStore,
    space_id: &str,
    subject_id: &str,
    marker_id: &str,
) {
    let now = Utc::now().to_rfc3339();
    let row = MemoryJournalRow {
        seq: 0,
        receipt_id: marker_id.to_string(),
        space_id: SpaceId::new(space_id),
        subject_id: SubjectId::new(subject_id),
        requester: CallerId::new(OWNER),
        operation: "mindcore.consolidate.escalation".to_string(),
        idempotency_key: None,
        state: "applied".to_string(),
        targets: Vec::new(),
        result: Some(json!({ "rationale": "held for human review", "cited_ids": [] })),
        created_at: now.clone(),
        updated_at: now,
    };
    let mut lease = store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin marker write");
    SqliteMemoryRepository
        .insert_journal_intent(&mut tx, &row)
        .await
        .expect("insert escalation marker");
    tx.commit().await.expect("commit escalation marker");
    drop(lease);
}

#[tokio::test]
async fn list_escalations_skips_fenced_subject_markers_and_keeps_them_dismissible() {
    let (_dir, store) = fixture().await;
    let owner = CallerId::new(OWNER);
    let created = ok(minds::create(&store, &request(OWNER)).await);
    ensure_subject(&store, created.id.as_str()).await;
    let handle = ok(Mind::open(&store, &owner, &created.id).await);
    insert_escalation_marker(&store, created.id.as_str(), SUBJECT, "esc-fenced").await;
    insert_escalation_marker(&store, created.id.as_str(), "subj_other", "esc-live").await;
    ok(handle
        .fence_subject(&subjects_fence(
            created.id.as_str(),
            "fence",
            1,
            "fence-escalation-subject",
        ))
        .await);

    let listed = ok(handle.list_escalations().await);
    let ids: Vec<&str> = listed
        .iter()
        .map(|escalation| escalation.escalation_id.as_str())
        .collect();
    assert_eq!(
        ids,
        vec!["esc-live"],
        "a fenced subject's escalation is hidden without refusing the rest of the queue"
    );

    let dismissed = ok(handle.dismiss_escalation("esc-fenced").await);
    assert_eq!(
        dismissed.escalation_id, "esc-fenced",
        "a fenced subject's marker stays dismissible"
    );
    let after = ok(handle.list_escalations().await);
    assert!(
        after
            .iter()
            .any(|escalation| escalation.escalation_id == "esc-live"),
        "other subjects' escalations remain readable after the dismissal"
    );
}
