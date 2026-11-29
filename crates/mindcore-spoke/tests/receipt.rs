//! The receipt decider's acceptance cases: every §2.1 state and every read the spec orders.
//!
//! Each case builds the durable state a crash would leave — a dropped single publish, a decided
//! batch, a settled batch, a live or revoked attempt — and asserts the answer the decider's read
//! order gives. The negatives (another principal, another request's head, a revoked marker) exist
//! so the positive answers are proved by the checks that exclude them, not by their absence.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use mindcore_knowledge::store::{Attribution, GitDocumentStore};
use mindcore_spi::knowledge::{DocumentRef, DocumentStore, StageRequest, StagedCandidate};
use mindcore_spoke::entry::intent::{self, Admission};
use mindcore_spoke::entry::receipt::{receipt, Outcome, Receipt};
use mindcore_spoke::entry::TenantRepos;
use mindcore_sqlite::entry::{
    read_claim, read_intent, settle_intent, AdmittedTarget, ClaimState, ClaimTarget, IntentState,
    NewIntent, ReceiptState, TargetOperation,
};
use mindcore_sqlite::{TenantAuthorities, TenantDb};
use spoke_operations::SpokeResult;
use sqlx::SqlitePool;
use tempfile::TempDir;

const PRINCIPAL: &str = "peer.acme";
const COLLECTION: &str = "mind_wren";
const REQUEST: &str = "req-0001";
const LEASE: &str = "2030-01-01T00:00:00.000000000Z";

static STAGES: AtomicUsize = AtomicUsize::new(0);

struct Tenant {
    _temp: TempDir,
    root: std::path::PathBuf,
    _authorities: Arc<TenantAuthorities>,
    _repos: TenantRepos,
    db: Arc<TenantDb>,
    store: Arc<GitDocumentStore>,
}

struct Opened {
    authorities: Arc<TenantAuthorities>,
    repos: TenantRepos,
    db: Arc<TenantDb>,
    store: Arc<GitDocumentStore>,
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

async fn open(root: &Path) -> Opened {
    let authorities = Arc::new(expect_ok(
        TenantAuthorities::open(root.to_path_buf()).await,
        "the authority root",
    ));
    let repos = TenantRepos::new(Arc::clone(&authorities));
    let db = expect_ok(authorities.for_tenant("acme").await, "acme");
    let store = expect_ok(repos.for_tenant("acme").await, "acme's store");
    Opened {
        authorities,
        repos,
        db,
        store,
    }
}

async fn tenant() -> Tenant {
    let temp = TempDir::new().expect("temporary root");
    let root = temp.path().join("root");
    let opened = open(&root).await;
    Tenant {
        _temp: temp,
        root,
        _authorities: opened.authorities,
        _repos: opened.repos,
        db: opened.db,
        store: opened.store,
    }
}

fn document(entry_id: &str) -> DocumentRef {
    DocumentRef {
        collection: COLLECTION.to_string(),
        entry_id: entry_id.to_string(),
    }
}

fn attribution(principal: &str, request_id: &str) -> Attribution {
    Attribution {
        principal: principal.to_string(),
        session: "session-7".to_string(),
        request_id: request_id.to_string(),
        digest: "0".repeat(64),
        tool: "knowledge-port".to_string(),
        compiler: "canonical-knowledge/2".to_string(),
        dependencies: Vec::new(),
    }
}

fn targets<'a>(entry_ids: &[&'a str]) -> Vec<AdmittedTarget<'a>> {
    entry_ids
        .iter()
        .map(|entry_id| AdmittedTarget {
            collection: COLLECTION,
            entry_id,
            operation: TargetOperation::Create,
        })
        .collect()
}

/// Admit one request the way the gate's step 1b does.
async fn admit(pool: &SqlitePool, principal_id: &str, request_id: &str, entry_ids: &[&str]) {
    let digest = "0".repeat(64);
    let admitted = targets(entry_ids);
    let intent = NewIntent {
        principal_id,
        request_id,
        session_id: "session-7",
        request_digest: &digest,
        tool: "knowledge-port",
        compiler: "canonical-knowledge/2",
        targets: &admitted,
        dependencies: &[],
        lease_expires_at: LEASE,
    };
    assert_eq!(
        expect_ok(intent::admit(pool, &intent).await, "the admission"),
        Admission::Fresh
    );
}

async fn stage(
    store: &GitDocumentStore,
    attempt: &mindcore_spi::knowledge::AttemptCredential,
    entry_id: &str,
    principal_id: &str,
    request_id: &str,
    base: Option<u64>,
) -> StagedCandidate {
    let document = document(entry_id);
    let path = format!("spec/{entry_id}");
    // Two candidates for one target must differ, or the store refuses the repeated credential.
    let bytes = format!("# {entry_id} {}\n", STAGES.fetch_add(1, Ordering::Relaxed));
    store
        .stage_attributed(
            StageRequest {
                document: &document,
                path: &path,
                bytes: bytes.as_bytes(),
                expected_base: base,
                attempt,
            },
            &attribution(principal_id, request_id),
        )
        .await
        .expect("stage")
}

async fn row(
    pool: &SqlitePool,
    principal_id: &str,
    request_id: &str,
) -> mindcore_sqlite::entry::WriteIntent {
    expect_ok(
        read_intent(pool, principal_id, request_id).await,
        "the write intent",
    )
    .expect("the write intent exists")
}

async fn decide(tenant: &Tenant, principal_id: &str, request_id: &str) -> Receipt {
    expect_ok(
        receipt(&tenant.db.pool, &tenant.store, principal_id, request_id).await,
        "the receipt",
    )
}

fn published(entry_id: &str, version: u64, commit: String) -> Outcome {
    Outcome {
        collection: COLLECTION.to_string(),
        entry_id: entry_id.to_string(),
        published: true,
        version: Some(version),
        commit: Some(commit),
        reason: None,
    }
}

/// Row 5: the head commit is the only witness a crash between the head swap and I2 left behind.
#[tokio::test]
async fn a_dropped_single_answer_is_committed_and_repaired() {
    let tenant = tenant().await;
    admit(&tenant.db.pool, PRINCIPAL, REQUEST, &["spec.policy"]).await;
    let attempt = tenant.store.begin_attempt().await.expect("attempt");
    let candidate = stage(
        &tenant.store,
        &attempt,
        "spec.policy",
        PRINCIPAL,
        REQUEST,
        None,
    )
    .await;
    tenant
        .store
        .publish(&attempt, &candidate)
        .await
        .expect("the publish");

    let answer = decide(&tenant, PRINCIPAL, REQUEST).await;
    let committed = published("spec.policy", 1, candidate.commit.0.clone());
    assert_eq!(answer, Receipt::Committed(vec![committed.clone()]));

    let stored = row(&tenant.db.pool, PRINCIPAL, REQUEST).await;
    assert_eq!(stored.state, IntentState::Settled);
    assert_eq!(stored.receipt, Some(ReceiptState::Committed));
    assert_eq!(
        serde_json::from_str::<Vec<Outcome>>(stored.outcomes.as_deref().expect("outcomes"))
            .expect("stored outcomes"),
        vec![committed],
        "the repair stores the same outcomes it answers"
    );
    let claim = expect_ok(
        read_claim(&tenant.db.pool, COLLECTION, "spec.policy").await,
        "the claim",
    )
    .expect("the claim exists");
    assert_eq!(claim.state, ClaimState::Published);
}

/// Row 4 before row 5: every head here already carries this request's attribution, and the batch
/// has not settled, so a committed answer would report a decision that still owes its settlement.
#[tokio::test]
async fn a_decided_batch_answers_in_flight_until_it_settles() {
    let tenant = tenant().await;
    admit(&tenant.db.pool, PRINCIPAL, REQUEST, &["spec.a", "spec.b"]).await;
    let attempt = tenant.store.begin_attempt().await.expect("attempt");
    let a = stage(&tenant.store, &attempt, "spec.a", PRINCIPAL, REQUEST, None).await;
    let b = stage(&tenant.store, &attempt, "spec.b", PRINCIPAL, REQUEST, None).await;
    let decided = tenant
        .store
        .publish_batch(REQUEST, &attempt, &[a.clone(), b.clone()], None, false)
        .await
        .expect("the decision");
    assert!(decided.is_committed(), "both targets published");

    assert_eq!(decide(&tenant, PRINCIPAL, REQUEST).await, Receipt::InFlight);
    assert_eq!(
        row(&tenant.db.pool, PRINCIPAL, REQUEST).await.receipt,
        None,
        "in_flight is never stored"
    );

    assert_eq!(
        tenant.store.settle_pending().expect("settlement"),
        vec![REQUEST.to_string()]
    );
    let answer = decide(&tenant, PRINCIPAL, REQUEST).await;
    assert_eq!(
        answer,
        Receipt::Committed(vec![
            published("spec.a", 1, a.commit.0.clone()),
            published("spec.b", 1, b.commit.0.clone()),
        ])
    );
    assert_eq!(
        row(&tenant.db.pool, PRINCIPAL, REQUEST).await.receipt,
        Some(ReceiptState::Committed)
    );
}

/// Row 3 with an incomplete record: the batch settled with one candidate unpublished, so the
/// answer carries the target's published outcome and the receipt says `incomplete`, never
/// `committed`.
#[tokio::test]
async fn a_batch_settled_incomplete_answers_incomplete_with_its_outcomes() {
    let tenant = tenant().await;
    admit(&tenant.db.pool, PRINCIPAL, REQUEST, &["spec.a", "spec.b"]).await;
    let attempt = tenant.store.begin_attempt().await.expect("attempt");
    let a = stage(&tenant.store, &attempt, "spec.a", PRINCIPAL, REQUEST, None).await;
    let b_first = stage(&tenant.store, &attempt, "spec.b", PRINCIPAL, REQUEST, None).await;
    let b_second = stage(&tenant.store, &attempt, "spec.b", PRINCIPAL, REQUEST, None).await;

    // Two candidates for one target: the first swap moves the head, so the second's swap loses
    // and the batch records one unpublished candidate. The batch is decided, never committed.
    let decided = tenant
        .store
        .publish_batch(
            REQUEST,
            &attempt,
            &[a.clone(), b_first.clone(), b_second],
            None,
            false,
        )
        .await
        .expect("the decision");
    assert!(!decided.is_committed(), "one candidate lost its swap");
    assert_eq!(
        tenant.store.settle_pending().expect("settlement"),
        vec![REQUEST.to_string()]
    );

    let answer = decide(&tenant, PRINCIPAL, REQUEST).await;
    assert_eq!(
        answer,
        Receipt::Incomplete(vec![
            published("spec.a", 1, a.commit.0.clone()),
            published("spec.b", 1, b_first.commit.0.clone()),
        ])
    );
    let stored = row(&tenant.db.pool, PRINCIPAL, REQUEST).await;
    assert_eq!(stored.receipt, Some(ReceiptState::Incomplete));
    assert_eq!(stored.state, IntentState::Settled);
}

/// Row 1 before every store read: the same request id under another principal is another key.
#[tokio::test]
async fn another_principals_request_is_unknown_even_with_a_settled_batch() {
    let tenant = tenant().await;
    admit(&tenant.db.pool, PRINCIPAL, REQUEST, &["spec.a", "spec.b"]).await;
    let attempt = tenant.store.begin_attempt().await.expect("attempt");
    let a = stage(&tenant.store, &attempt, "spec.a", PRINCIPAL, REQUEST, None).await;
    let b = stage(&tenant.store, &attempt, "spec.b", PRINCIPAL, REQUEST, None).await;
    tenant
        .store
        .publish_batch(REQUEST, &attempt, &[a, b], None, false)
        .await
        .expect("the decision");
    assert_eq!(
        tenant.store.settle_pending().expect("settlement"),
        vec![REQUEST.to_string()]
    );

    assert_eq!(
        decide(&tenant, "peer.globex", REQUEST).await,
        Receipt::Unknown,
        "a settled record under this id is not the other principal's receipt"
    );
}

/// Row 5's evidence must name this request *and* this principal; a head alone is not a receipt.
#[tokio::test]
async fn a_head_naming_another_request_or_principal_is_not_commit_proof() {
    let tenant = tenant().await;

    // Same principal, a head this request did not publish.
    admit(&tenant.db.pool, PRINCIPAL, "req-other", &["spec.d"]).await;
    let attempt = tenant.store.begin_attempt().await.expect("attempt");
    let d = stage(
        &tenant.store,
        &attempt,
        "spec.d",
        PRINCIPAL,
        "req-foreign",
        None,
    )
    .await;
    tenant.store.publish(&attempt, &d).await.expect("publish");
    assert_eq!(
        decide(&tenant, PRINCIPAL, "req-other").await,
        Receipt::Unknown
    );

    // Same request id, a head another principal published.
    admit(&tenant.db.pool, "peer.globex", "req-shared", &["spec.c"]).await;
    let attempt = tenant.store.begin_attempt().await.expect("attempt");
    let c = stage(
        &tenant.store,
        &attempt,
        "spec.c",
        PRINCIPAL,
        "req-shared",
        None,
    )
    .await;
    tenant.store.publish(&attempt, &c).await.expect("publish");
    assert_eq!(
        decide(&tenant, "peer.globex", "req-shared").await,
        Receipt::Unknown
    );
}

/// Row 6 answers `in_flight` only for a live marker; the revoked sentinel removes the state.
#[tokio::test]
async fn a_live_attempt_answers_in_flight_and_a_revoked_one_never_does() {
    let tenant = tenant().await;
    admit(&tenant.db.pool, PRINCIPAL, "req-live", &["spec.live"]).await;
    let observed = row(&tenant.db.pool, PRINCIPAL, "req-live").await;
    let attempt = tenant.store.begin_attempt().await.expect("attempt");
    let retried = targets(&["spec.live"]);
    let advanced = expect_ok(
        intent::retry(&tenant.db.pool, &observed, &attempt.0, LEASE, &retried).await,
        "the retry",
    );
    assert_eq!(advanced, Some(1), "the observed sequence advanced once");

    assert_eq!(
        decide(&tenant, PRINCIPAL, "req-live").await,
        Receipt::InFlight
    );

    tenant
        .store
        .discard(&attempt)
        .await
        .expect("the revocation");
    assert_eq!(
        decide(&tenant, PRINCIPAL, "req-live").await,
        Receipt::Unknown,
        "a revoked attempt can no longer publish"
    );
}

/// The stored receipt moves once and never again, so the answer survives every restart.
#[tokio::test]
async fn a_persisted_receipt_answers_the_same_state_after_a_restart() {
    let tenant = tenant().await;
    admit(&tenant.db.pool, PRINCIPAL, REQUEST, &["spec.policy"]).await;
    let attempt = tenant.store.begin_attempt().await.expect("attempt");
    let candidate = stage(
        &tenant.store,
        &attempt,
        "spec.policy",
        PRINCIPAL,
        REQUEST,
        None,
    )
    .await;
    tenant
        .store
        .publish(&attempt, &candidate)
        .await
        .expect("the publish");

    let answer = decide(&tenant, PRINCIPAL, REQUEST).await;
    let repaired = row(&tenant.db.pool, PRINCIPAL, REQUEST).await;

    // A later legitimate write moves the head, so row 5 can no longer answer this request; the
    // persisted receipt must still be the answer.
    let later = tenant.store.begin_attempt().await.expect("attempt");
    let next = stage(
        &tenant.store,
        &later,
        "spec.policy",
        PRINCIPAL,
        "req-later",
        Some(1),
    )
    .await;
    tenant.store.publish(&later, &next).await.expect("publish");

    let reopened = open(&tenant.root).await;
    let restarted = expect_ok(
        receipt(&reopened.db.pool, &reopened.store, PRINCIPAL, REQUEST).await,
        "the receipt after a restart",
    );
    assert_eq!(restarted, answer, "row 2 answers the persisted state");
    assert_eq!(
        row(&reopened.db.pool, PRINCIPAL, REQUEST).await,
        repaired,
        "a second read rewrites no column, `updated_at` included"
    );
}

/// Transaction I2's guard: the receipt is written by the first repair and by no later one.
#[tokio::test]
async fn the_receipt_is_written_once_and_a_later_settle_changes_nothing() {
    let tenant = tenant().await;
    admit(&tenant.db.pool, PRINCIPAL, "req-once", &["spec.once"]).await;
    let claim = [ClaimTarget {
        collection: COLLECTION,
        entry_id: "spec.once",
    }];

    let first = expect_ok(
        settle_intent(
            &tenant.db.pool,
            PRINCIPAL,
            "req-once",
            ReceiptState::Committed,
            "[]",
            &claim,
            &[],
        )
        .await,
        "the first settle",
    );
    assert!(first, "the first repair writes the receipt");
    let settled = row(&tenant.db.pool, PRINCIPAL, "req-once").await;
    assert_eq!(settled.receipt, Some(ReceiptState::Committed));

    let second = expect_ok(
        settle_intent(
            &tenant.db.pool,
            PRINCIPAL,
            "req-once",
            ReceiptState::Committed,
            "[]",
            &claim,
            &[],
        )
        .await,
        "the second settle",
    );
    assert!(!second, "a settled row matches nothing");
    assert_eq!(
        row(&tenant.db.pool, PRINCIPAL, "req-once").await,
        settled,
        "the second repair rewrites no column"
    );
}

/// The unpublished half of I2: a target the settled record leaves unpublished loses its
/// reservation, and the stored row answers that outcome after a restart.
#[tokio::test]
async fn an_incomplete_repair_releases_the_unpublished_targets_reservation() {
    let tenant = tenant().await;
    admit(&tenant.db.pool, PRINCIPAL, "req-half", &["spec.half"]).await;
    let claim = [ClaimTarget {
        collection: COLLECTION,
        entry_id: "spec.half",
    }];
    let outcomes = [Outcome {
        collection: COLLECTION.to_string(),
        entry_id: "spec.half".to_string(),
        published: false,
        version: None,
        commit: None,
        reason: Some("head_moved".to_string()),
    }];

    let written = expect_ok(
        settle_intent(
            &tenant.db.pool,
            PRINCIPAL,
            "req-half",
            ReceiptState::Incomplete,
            &serde_json::to_string(&outcomes).expect("outcomes"),
            &[],
            &claim,
        )
        .await,
        "the incomplete repair",
    );
    assert!(written);
    assert_eq!(
        expect_ok(
            read_claim(&tenant.db.pool, COLLECTION, "spec.half").await,
            "spec.half's claim"
        ),
        None,
        "the unpublished target's reservation is released"
    );

    assert_eq!(
        decide(&tenant, PRINCIPAL, "req-half").await,
        Receipt::Incomplete(outcomes.to_vec())
    );
}
