//! The receipt decider's acceptance cases: every §2.1 state and every read the spec orders.
//!
//! Each case builds the durable state a crash would leave — a dropped single publish, a decided
//! batch, a settled batch, a live or revoked attempt — and asserts the answer the decider's read
//! order gives. The negatives (another principal, another request's head, a revoked marker) exist
//! so the positive answers are proved by the checks that exclude them, not by their absence.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use mindcore_runtime::knowledge::store::{operation_id, Attribution, GitDocumentStore};
use mindcore_runtime::spoke::entry::intent::{self, Admission};
use mindcore_runtime::spoke::entry::receipt::{receipt, Outcome, Receipt};
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_spi::knowledge::{DocumentRef, DocumentStore, StageRequest, StagedCandidate};
use mindcore_sqlite::entry::{
    read_claim, read_findings, read_intent, read_staged_commits, record_staged_commits,
    settle_intent, AdmittedTarget, ClaimState, ClaimTarget, Dependency, DependencyMove, FindingRow,
    IntentState, NewIntent, ReceiptState, Settlement, StagedCommit, TargetOperation,
};
use mindcore_sqlite::ConnectionHandle;
use mindcore_sqlite::{TenantAuthorities, TenantDb};
use spoke_operations::SpokeResult;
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

/// The principal-qualified operation id every decided batch is named by (§2.5).
fn operation(
    principal_id: &str,
    request_id: &str,
) -> mindcore_runtime::knowledge::store::OperationId {
    operation_id(principal_id, request_id).expect("the operation id")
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
async fn admit(
    connection: &ConnectionHandle,
    principal_id: &str,
    request_id: &str,
    entry_ids: &[&str],
) {
    admit_as(
        connection,
        principal_id,
        request_id,
        entry_ids,
        TargetOperation::Create,
    )
    .await;
}

/// Admit a request whose targets already exist, as an update of each.
async fn admit_as(
    connection: &ConnectionHandle,
    principal_id: &str,
    request_id: &str,
    entry_ids: &[&str],
    operation: TargetOperation,
) {
    let digest = "0".repeat(64);
    let admitted: Vec<AdmittedTarget<'_>> = entry_ids
        .iter()
        .map(|entry_id| AdmittedTarget {
            collection: COLLECTION,
            entry_id,
            operation,
        })
        .collect();
    let intent = NewIntent {
        collection: COLLECTION,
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
        expect_ok(intent::admit(connection, &intent).await, "the admission"),
        Admission::Fresh
    );
}

/// Admit a request that declares dependencies, the way the gate's step 1b does.
async fn admit_declaring(
    connection: &ConnectionHandle,
    principal_id: &str,
    request_id: &str,
    entry_ids: &[&str],
    dependencies: &[Dependency],
) {
    let digest = "0".repeat(64);
    let admitted: Vec<AdmittedTarget<'_>> = entry_ids
        .iter()
        .map(|entry_id| AdmittedTarget {
            collection: COLLECTION,
            entry_id,
            operation: TargetOperation::Create,
        })
        .collect();
    let intent = NewIntent {
        collection: COLLECTION,
        principal_id,
        request_id,
        session_id: "session-7",
        request_digest: &digest,
        tool: "knowledge-port",
        compiler: "canonical-knowledge/2",
        targets: &admitted,
        dependencies,
        lease_expires_at: LEASE,
    };
    assert_eq!(
        expect_ok(intent::admit(connection, &intent).await, "the admission"),
        Admission::Fresh
    );
}

/// Record step 4b's witness for one target, as the gate does before publishing.
async fn witness(
    connection: &ConnectionHandle,
    principal_id: &str,
    request_id: &str,
    attempt_seq: i64,
    entry_id: &str,
    base: Option<&str>,
    commit: &str,
) {
    let commits = [StagedCommit {
        collection: COLLECTION.to_string(),
        entry_id: entry_id.to_string(),
        base: base.map(str::to_string),
        commit: commit.to_string(),
    }];
    assert!(
        expect_ok(
            record_staged_commits(connection, principal_id, request_id, attempt_seq, &commits)
                .await,
            "the witness",
        ),
        "the intent still belongs to the attempt that staged it"
    );
}

/// QC2 finding 2 / D35: the witness belongs to the attempt that staged the candidates. An older
/// attempt that resumes after a release and a retry is refused, and the newer attempt's witness
/// stands even when the older one writes afterwards.
#[tokio::test]
async fn a_stale_attempt_cannot_overwrite_a_newer_witness() {
    let tenant = tenant().await;
    admit(&tenant.db.connection, PRINCIPAL, REQUEST, &["spec.policy"]).await;
    let first = tenant.store.begin_attempt().await.expect("attempt");
    let old = stage(
        &tenant.store,
        &first,
        "spec.policy",
        PRINCIPAL,
        REQUEST,
        None,
    )
    .await;
    // Attempt A records its witness at sequence 0.
    witness(
        &tenant.db.connection,
        PRINCIPAL,
        REQUEST,
        0,
        "spec.policy",
        None,
        &old.commit.0,
    )
    .await;

    // A is revoked and the row advances to attempt B (sequence 1), which records its own candidate.
    tenant.store.discard(&first).await.expect("revocation");
    let observed = row(&tenant.db.connection, PRINCIPAL, REQUEST).await;
    let second = tenant.store.begin_attempt().await.expect("attempt");
    let advertised = [AdmittedTarget {
        collection: COLLECTION,
        entry_id: "spec.policy",
        operation: TargetOperation::Create,
    }];
    let advanced = expect_ok(
        intent::retry(
            &tenant.db.connection,
            &observed,
            &second.0,
            LEASE,
            &advertised,
        )
        .await,
        "the retry",
    );
    assert_eq!(advanced, Some(1));
    let fresh = stage(
        &tenant.store,
        &second,
        "spec.policy",
        PRINCIPAL,
        REQUEST,
        None,
    )
    .await;
    witness(
        &tenant.db.connection,
        PRINCIPAL,
        REQUEST,
        1,
        "spec.policy",
        None,
        &fresh.commit.0,
    )
    .await;

    // A's late write at the old sequence is refused and changes nothing.
    let stale = [StagedCommit {
        collection: COLLECTION.to_string(),
        entry_id: "spec.policy".to_string(),
        base: None,
        commit: old.commit.0.clone(),
    }];
    assert!(
        !expect_ok(
            record_staged_commits(&tenant.db.connection, PRINCIPAL, REQUEST, 0, &stale).await,
            "the stale witness",
        ),
        "a stale attempt cannot overwrite a newer witness"
    );
    // The witness is append-only: the earlier attempt's candidate stays, the newer one joins it,
    // and the stale write adds nothing. What a stale attempt cannot do is erase evidence.
    let stored = expect_ok(
        read_staged_commits(
            &tenant.db.connection,
            PRINCIPAL,
            REQUEST,
            COLLECTION,
            "spec.policy",
        )
        .await,
        "the stored witness",
    );
    assert_eq!(stored.len(), 2, "both attempts' candidates survive");
    assert_eq!(stored[0].commit, old.commit.0);
    assert_eq!(stored[1].commit, fresh.commit.0);
}

/// D37: an in-flight update whose head is still the staging base proves non-publication with one
/// ref read — no ancestry query, so a poll that repeats while the attempt is live stays cheap.
#[tokio::test]
async fn an_in_flight_update_runs_no_ancestry_query() {
    let tenant = tenant().await;
    // Publish v1 by another request, so the update stages against a real base.
    let base_attempt = tenant.store.begin_attempt().await.expect("attempt");
    let v1 = stage(
        &tenant.store,
        &base_attempt,
        "spec.policy",
        "peer.globex",
        "req-base",
        None,
    )
    .await;
    tenant
        .store
        .publish(&base_attempt, &v1)
        .await
        .expect("publish v1");

    admit_as(
        &tenant.db.connection,
        PRINCIPAL,
        REQUEST,
        &["spec.policy"],
        TargetOperation::Update,
    )
    .await;
    let observed = row(&tenant.db.connection, PRINCIPAL, REQUEST).await;
    let attempt = tenant.store.begin_attempt().await.expect("attempt");
    let advertised = [AdmittedTarget {
        collection: COLLECTION,
        entry_id: "spec.policy",
        operation: TargetOperation::Update,
    }];
    let advanced = expect_ok(
        intent::retry(
            &tenant.db.connection,
            &observed,
            &attempt.0,
            LEASE,
            &advertised,
        )
        .await,
        "the retry",
    );
    assert_eq!(advanced, Some(1));
    let candidate = stage(
        &tenant.store,
        &attempt,
        "spec.policy",
        PRINCIPAL,
        REQUEST,
        Some(1),
    )
    .await;
    witness(
        &tenant.db.connection,
        PRINCIPAL,
        REQUEST,
        1,
        "spec.policy",
        Some(&v1.commit.0),
        &candidate.commit.0,
    )
    .await;

    tenant.store.reset_ancestry_queries();
    // The attempt is live and has not published: the head is the witness's base.
    assert_eq!(
        decide(&tenant, PRINCIPAL, REQUEST).await,
        Receipt::InFlight,
        "the attempt is live and the head has not moved"
    );
    assert_eq!(
        tenant.store.ancestry_queries(),
        0,
        "head == base answers not-published without an ancestry query"
    );
}

/// QC1-r3 P2 / precedence 3: a live attempt is not evidence of non-publication. A published
/// single-document write whose I2 never landed, with the marker still live and the head superseded,
/// answers `committed` at the candidate's version — never `in_flight`.
#[tokio::test]
async fn a_live_marker_does_not_hide_a_published_superseded_write() {
    let tenant = tenant().await;
    admit(&tenant.db.connection, PRINCIPAL, REQUEST, &["spec.policy"]).await;
    let attempt = tenant.store.begin_attempt().await.expect("attempt");
    let observed = row(&tenant.db.connection, PRINCIPAL, REQUEST).await;
    let advertised = [AdmittedTarget {
        collection: COLLECTION,
        entry_id: "spec.policy",
        operation: TargetOperation::Create,
    }];
    let advanced = expect_ok(
        intent::retry(
            &tenant.db.connection,
            &observed,
            &attempt.0,
            LEASE,
            &advertised,
        )
        .await,
        "the retry",
    );
    assert_eq!(advanced, Some(1));
    let candidate = stage(
        &tenant.store,
        &attempt,
        "spec.policy",
        PRINCIPAL,
        REQUEST,
        None,
    )
    .await;
    witness(
        &tenant.db.connection,
        PRINCIPAL,
        REQUEST,
        1,
        "spec.policy",
        None,
        &candidate.commit.0,
    )
    .await;
    tenant
        .store
        .publish(&attempt, &candidate)
        .await
        .expect("the publish");

    // A later legitimate write supersedes the head; I2 never ran and the attempt stays live.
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
    tenant
        .store
        .publish(&later, &next)
        .await
        .expect("publish v2");
    assert_eq!(
        tenant.store.attempt_state(&attempt.0).expect("marker"),
        Some(mindcore_runtime::knowledge::store::AttemptState::Live)
    );

    assert_eq!(
        decide(&tenant, PRINCIPAL, REQUEST).await,
        Receipt::Committed(vec![published(
            "spec.policy",
            1,
            candidate.commit.0.clone()
        )]),
        "the published candidate outranks the live marker"
    );
    assert_eq!(
        row(&tenant.db.connection, PRINCIPAL, REQUEST).await.receipt,
        Some(ReceiptState::Committed)
    );
}

/// Publish `count` later versions of one document through their own attempts.
async fn advance_versions(store: &GitDocumentStore, entry_id: &str, from: u64, count: usize) {
    for version in from..from + count as u64 {
        let attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage(
            store,
            &attempt,
            entry_id,
            "peer.globex",
            "req-later",
            Some(version),
        )
        .await;
        store
            .publish(&attempt, &candidate)
            .await
            .expect("a later publish");
    }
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
    connection: &ConnectionHandle,
    principal_id: &str,
    request_id: &str,
) -> mindcore_sqlite::entry::WriteIntent {
    expect_ok(
        read_intent(connection, principal_id, request_id).await,
        "the write intent",
    )
    .expect("the write intent exists")
}

async fn decide(tenant: &Tenant, principal_id: &str, request_id: &str) -> Receipt {
    expect_ok(
        receipt(
            &tenant.db.connection,
            &tenant.store,
            COLLECTION,
            principal_id,
            request_id,
        )
        .await,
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
    admit(&tenant.db.connection, PRINCIPAL, REQUEST, &["spec.policy"]).await;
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
    witness(
        &tenant.db.connection,
        PRINCIPAL,
        REQUEST,
        0,
        "spec.policy",
        None,
        &candidate.commit.0,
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

    let stored = row(&tenant.db.connection, PRINCIPAL, REQUEST).await;
    assert_eq!(stored.state, IntentState::Settled);
    assert_eq!(stored.receipt, Some(ReceiptState::Committed));
    assert_eq!(
        serde_json::from_str::<Vec<Outcome>>(stored.outcomes.as_deref().expect("outcomes"))
            .expect("stored outcomes"),
        vec![committed],
        "the repair stores the same outcomes it answers"
    );
    let claim = expect_ok(
        read_claim(&tenant.db.connection, COLLECTION, "spec.policy").await,
        "the claim",
    )
    .expect("the claim exists");
    assert_eq!(claim.state, ClaimState::Published);
}

/// Precedence 3 before precedence 4: the heads already carry this request's attribution, so the
/// publication is the stronger fact even though the batch is still decided and unsettled. The
/// decision's later settlement changes nothing about the answer.
#[tokio::test]
async fn a_decided_batch_with_published_heads_answers_committed_at_once() {
    let tenant = tenant().await;
    admit(
        &tenant.db.connection,
        PRINCIPAL,
        REQUEST,
        &["spec.a", "spec.b"],
    )
    .await;
    let attempt = tenant.store.begin_attempt().await.expect("attempt");
    let a = stage(&tenant.store, &attempt, "spec.a", PRINCIPAL, REQUEST, None).await;
    let b = stage(&tenant.store, &attempt, "spec.b", PRINCIPAL, REQUEST, None).await;
    // Step 4b writes the whole witness set in one call: one entry per target.
    let witnesses = [
        StagedCommit {
            collection: COLLECTION.to_string(),
            entry_id: "spec.a".to_string(),
            base: None,
            commit: a.commit.0.clone(),
        },
        StagedCommit {
            collection: COLLECTION.to_string(),
            entry_id: "spec.b".to_string(),
            base: None,
            commit: b.commit.0.clone(),
        },
    ];
    assert!(expect_ok(
        record_staged_commits(&tenant.db.connection, PRINCIPAL, REQUEST, 0, &witnesses).await,
        "the witness set",
    ));
    let decided = tenant
        .store
        .publish_batch_typed(
            &operation(PRINCIPAL, REQUEST),
            &attempt,
            &[a.clone(), b.clone()],
            None,
            false,
        )
        .await
        .expect("the decision");
    assert!(decided.is_committed(), "both targets published");

    let answer = decide(&tenant, PRINCIPAL, REQUEST).await;
    assert_eq!(
        answer,
        Receipt::Committed(vec![
            published("spec.a", 1, a.commit.0.clone()),
            published("spec.b", 1, b.commit.0.clone()),
        ]),
        "a published head outranks a decided-but-unsettled batch"
    );
    assert_eq!(
        row(&tenant.db.connection, PRINCIPAL, REQUEST).await.receipt,
        Some(ReceiptState::Committed)
    );
    assert_eq!(
        tenant.store.pending_batches().expect("pending batches"),
        vec![operation(PRINCIPAL, REQUEST)],
        "the decision ref survives until settlement"
    );

    assert_eq!(
        tenant.store.settle_pending().expect("settlement"),
        vec![operation(PRINCIPAL, REQUEST)]
    );
    assert_eq!(decide(&tenant, PRINCIPAL, REQUEST).await, answer);
    assert_eq!(
        row(&tenant.db.connection, PRINCIPAL, REQUEST).await.receipt,
        Some(ReceiptState::Committed)
    );
}

/// Row 3 where a target was re-staged: the store records two candidates for one target and calls the
/// batch `incomplete`, but every target the intent names is published, so the receipt is
/// `committed` and agrees with its own outcomes (§2.1 classifies targets, not candidates).
#[tokio::test]
async fn a_re_staged_target_answers_committed_when_every_target_published() {
    let tenant = tenant().await;
    admit(
        &tenant.db.connection,
        PRINCIPAL,
        REQUEST,
        &["spec.a", "spec.b"],
    )
    .await;
    let attempt = tenant.store.begin_attempt().await.expect("attempt");
    let a = stage(&tenant.store, &attempt, "spec.a", PRINCIPAL, REQUEST, None).await;
    let b_first = stage(&tenant.store, &attempt, "spec.b", PRINCIPAL, REQUEST, None).await;
    let b_second = stage(&tenant.store, &attempt, "spec.b", PRINCIPAL, REQUEST, None).await;

    // Two candidates for one target: the first swap moves the head, so the second's swap loses
    // and the batch records one unpublished candidate. The batch is decided, never committed.
    let decided = tenant
        .store
        .publish_batch_typed(
            &operation(PRINCIPAL, REQUEST),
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
        vec![operation(PRINCIPAL, REQUEST)]
    );

    let answer = decide(&tenant, PRINCIPAL, REQUEST).await;
    assert_eq!(
        answer,
        Receipt::Committed(vec![
            published("spec.a", 1, a.commit.0.clone()),
            published("spec.b", 1, b_first.commit.0.clone()),
        ])
    );
    let stored = row(&tenant.db.connection, PRINCIPAL, REQUEST).await;
    assert_eq!(stored.receipt, Some(ReceiptState::Committed));
    assert_eq!(stored.state, IntentState::Settled);
}

/// §2.5: the request segment is a digest, so the schema's 128-byte maximum, and an id whose escaped
/// form would exceed one ref component, both name a valid operation — and the decider answers from
/// that operation's settled record.
#[tokio::test]
async fn a_request_id_too_long_to_escape_reads_its_own_settled_record() {
    let tenant = tenant().await;
    for (request, entry) in [
        ("a".repeat(128), "spec.long-ascii"),
        ("é".repeat(40), "spec.long-escaped"),
    ] {
        admit(&tenant.db.connection, PRINCIPAL, &request, &[entry]).await;
        let attempt = tenant.store.begin_attempt().await.expect("attempt");
        let candidate = stage(&tenant.store, &attempt, entry, PRINCIPAL, &request, None).await;
        let op = operation(PRINCIPAL, &request);
        tenant
            .store
            .publish_batch_typed(&op, &attempt, std::slice::from_ref(&candidate), None, false)
            .await
            .expect("the decision");
        assert_eq!(tenant.store.settle_pending().expect("settlement"), vec![op]);
        assert_eq!(
            decide(&tenant, PRINCIPAL, &request).await,
            Receipt::Committed(vec![published(entry, 1, candidate.commit.0.clone())])
        );
    }
}

/// Row 5 accepts a superseded publication through the recorded witness: a later legitimate write
/// moved the head, so the head no longer names this request, and the candidate recorded at step 4b
/// is still an ancestor of it.
#[tokio::test]
async fn a_superseded_publication_is_recovered_from_the_witness() {
    let tenant = tenant().await;
    admit(&tenant.db.connection, PRINCIPAL, REQUEST, &["spec.policy"]).await;
    let first = tenant.store.begin_attempt().await.expect("attempt");
    let v1 = stage(
        &tenant.store,
        &first,
        "spec.policy",
        PRINCIPAL,
        REQUEST,
        None,
    )
    .await;
    witness(
        &tenant.db.connection,
        PRINCIPAL,
        REQUEST,
        0,
        "spec.policy",
        None,
        &v1.commit.0,
    )
    .await;
    tenant.store.publish(&first, &v1).await.expect("publish v1");

    let later = tenant.store.begin_attempt().await.expect("attempt");
    let v2 = stage(
        &tenant.store,
        &later,
        "spec.policy",
        PRINCIPAL,
        "req-later",
        Some(1),
    )
    .await;
    tenant.store.publish(&later, &v2).await.expect("publish v2");

    assert_eq!(
        decide(&tenant, PRINCIPAL, REQUEST).await,
        Receipt::Committed(vec![published("spec.policy", 1, v1.commit.0.clone())])
    );
    assert_eq!(
        row(&tenant.db.connection, PRINCIPAL, REQUEST).await.receipt,
        Some(ReceiptState::Committed)
    );

    // A request that never published against the same history stays unknown.
    admit_as(
        &tenant.db.connection,
        PRINCIPAL,
        "req-never",
        &["spec.policy"],
        TargetOperation::Update,
    )
    .await;
    assert_eq!(
        decide(&tenant, PRINCIPAL, "req-never").await,
        Receipt::Unknown
    );
}

/// D43: with no recorded witness the decider falls back to the attribution walk, which is positive
/// evidence only. This request's v1 sits below a head another request superseded, so the walk finds
/// the publication without the witness and the answer is `committed` — not the resend
/// authorization `unknown`, which a witness-only path would have given for a write that landed.
#[tokio::test]
async fn a_request_without_a_witness_is_proved_by_the_attribution_walk() {
    let tenant = tenant().await;
    admit(&tenant.db.connection, PRINCIPAL, REQUEST, &["spec.policy"]).await;
    let first = tenant.store.begin_attempt().await.expect("attempt");
    let v1 = stage(
        &tenant.store,
        &first,
        "spec.policy",
        PRINCIPAL,
        REQUEST,
        None,
    )
    .await;
    tenant.store.publish(&first, &v1).await.expect("publish v1");

    let later = tenant.store.begin_attempt().await.expect("attempt");
    let v2 = stage(
        &tenant.store,
        &later,
        "spec.policy",
        PRINCIPAL,
        "req-later",
        Some(1),
    )
    .await;
    tenant.store.publish(&later, &v2).await.expect("publish v2");
    tenant.store.discard(&first).await.expect("the revocation");

    // No witness row was ever recorded for this request, so the answer rests on the walk alone.
    assert_eq!(
        decide(&tenant, PRINCIPAL, REQUEST).await,
        Receipt::Committed(vec![published("spec.policy", 1, v1.commit.0.clone())]),
        "the attribution walk proves the publication the witness does not record"
    );
    assert_eq!(
        tenant.store.ancestry_queries(),
        0,
        "the fallback walks attribution, not reachability"
    );
}

/// A retry installs its attempt before step 4b, so a row that names the old attempt can be followed
/// by a candidate this call never sees. While the newer attempt has staged nothing the answer is
/// `in_flight`; once it records 4b and publishes, the candidate answers `committed`.
#[tokio::test]
async fn a_newer_generation_answers_in_flight_until_its_candidate_is_visible() {
    let tenant = tenant().await;
    admit(&tenant.db.connection, PRINCIPAL, REQUEST, &["spec.policy"]).await;
    let first = tenant.store.begin_attempt().await.expect("attempt");
    let observed = row(&tenant.db.connection, PRINCIPAL, REQUEST).await;
    let advertised = [AdmittedTarget {
        collection: COLLECTION,
        entry_id: "spec.policy",
        operation: TargetOperation::Create,
    }];
    let advanced = expect_ok(
        intent::retry(
            &tenant.db.connection,
            &observed,
            &first.0,
            LEASE,
            &advertised,
        )
        .await,
        "the retry",
    );
    assert_eq!(advanced, Some(1));
    assert_eq!(
        decide(&tenant, PRINCIPAL, REQUEST).await,
        Receipt::InFlight,
        "the newer attempt is live and has staged nothing yet"
    );

    let staged = stage(
        &tenant.store,
        &first,
        "spec.policy",
        PRINCIPAL,
        REQUEST,
        None,
    )
    .await;
    witness(
        &tenant.db.connection,
        PRINCIPAL,
        REQUEST,
        1,
        "spec.policy",
        None,
        &staged.commit.0,
    )
    .await;
    tenant
        .store
        .publish(&first, &staged)
        .await
        .expect("publish");
    assert_eq!(
        decide(&tenant, PRINCIPAL, REQUEST).await,
        Receipt::Committed(vec![published("spec.policy", 1, staged.commit.0.clone())]),
        "the newer generation's candidate answers from the witness"
    );
}

/// D40: the witness is append-only. A retry of one request reuses the request key, so a second
/// attempt's step 4b must not overwrite the candidate that the first attempt published — for a
/// single-document write that row is the only record of the publication.
#[tokio::test]
async fn a_retry_cannot_erase_the_candidate_the_earlier_attempt_published() {
    let tenant = tenant().await;
    admit(&tenant.db.connection, PRINCIPAL, REQUEST, &["spec.policy"]).await;
    let first = tenant.store.begin_attempt().await.expect("attempt");
    let observed = row(&tenant.db.connection, PRINCIPAL, REQUEST).await;
    let advertised = [AdmittedTarget {
        collection: COLLECTION,
        entry_id: "spec.policy",
        operation: TargetOperation::Create,
    }];
    let advanced = expect_ok(
        intent::retry(
            &tenant.db.connection,
            &observed,
            &first.0,
            LEASE,
            &advertised,
        )
        .await,
        "the retry",
    );
    assert_eq!(advanced, Some(1));
    let a = stage(
        &tenant.store,
        &first,
        "spec.policy",
        PRINCIPAL,
        REQUEST,
        None,
    )
    .await;
    witness(
        &tenant.db.connection,
        PRINCIPAL,
        REQUEST,
        1,
        "spec.policy",
        None,
        &a.commit.0,
    )
    .await;
    tenant.store.publish(&first, &a).await.expect("publish a");

    // The same request retries again; I2 never ran, so its witness is the only evidence.
    let again = row(&tenant.db.connection, PRINCIPAL, REQUEST).await;
    let second = tenant.store.begin_attempt().await.expect("attempt");
    let advanced = expect_ok(
        intent::retry(&tenant.db.connection, &again, &second.0, LEASE, &advertised).await,
        "the retry",
    );
    assert_eq!(advanced, Some(2));
    let b = stage(
        &tenant.store,
        &second,
        "spec.policy",
        PRINCIPAL,
        REQUEST,
        Some(1),
    )
    .await;
    witness(
        &tenant.db.connection,
        PRINCIPAL,
        REQUEST,
        2,
        "spec.policy",
        Some(&a.commit.0),
        &b.commit.0,
    )
    .await;

    assert_eq!(
        decide(&tenant, PRINCIPAL, REQUEST).await,
        Receipt::Committed(vec![published("spec.policy", 1, a.commit.0.clone())]),
        "the earlier attempt's candidate survives the retry's witness"
    );
}

/// §2.5: one request id under two principals is two operation ids, so each principal answers from
/// its own records — one committed, one unknown — and neither reads the other's settled batch.
#[tokio::test]
async fn two_principals_with_one_request_id_each_answer_from_their_own_records() {
    let tenant = tenant().await;
    admit(
        &tenant.db.connection,
        PRINCIPAL,
        REQUEST,
        &["spec.a", "spec.b"],
    )
    .await;
    let attempt = tenant.store.begin_attempt().await.expect("attempt");
    let a = stage(&tenant.store, &attempt, "spec.a", PRINCIPAL, REQUEST, None).await;
    let b = stage(&tenant.store, &attempt, "spec.b", PRINCIPAL, REQUEST, None).await;
    tenant
        .store
        .publish_batch_typed(
            &operation(PRINCIPAL, REQUEST),
            &attempt,
            &[a, b],
            None,
            false,
        )
        .await
        .expect("the decision");
    assert_eq!(
        tenant.store.settle_pending().expect("settlement"),
        vec![operation(PRINCIPAL, REQUEST)]
    );

    assert!(matches!(
        decide(&tenant, PRINCIPAL, REQUEST).await,
        Receipt::Committed(_)
    ));

    // The other principal admitted the same request id for its own target and never published it.
    admit(&tenant.db.connection, "peer.globex", REQUEST, &["spec.c"]).await;
    assert_eq!(
        decide(&tenant, "peer.globex", REQUEST).await,
        Receipt::Unknown,
        "the first principal's settled record is not this principal's receipt"
    );
}

/// Row 5's evidence must name this request *and* this principal; a head alone is not a receipt.
#[tokio::test]
async fn a_head_naming_another_request_or_principal_is_not_commit_proof() {
    let tenant = tenant().await;

    // Same principal, a head this request did not publish.
    admit(&tenant.db.connection, PRINCIPAL, "req-other", &["spec.d"]).await;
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
    admit(
        &tenant.db.connection,
        "peer.globex",
        "req-shared",
        &["spec.c"],
    )
    .await;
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
    admit(&tenant.db.connection, PRINCIPAL, "req-live", &["spec.live"]).await;
    let observed = row(&tenant.db.connection, PRINCIPAL, "req-live").await;
    let attempt = tenant.store.begin_attempt().await.expect("attempt");
    let retried = targets(&["spec.live"]);
    let advanced = expect_ok(
        intent::retry(
            &tenant.db.connection,
            &observed,
            &attempt.0,
            LEASE,
            &retried,
        )
        .await,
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
    admit(&tenant.db.connection, PRINCIPAL, REQUEST, &["spec.policy"]).await;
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
    witness(
        &tenant.db.connection,
        PRINCIPAL,
        REQUEST,
        0,
        "spec.policy",
        None,
        &candidate.commit.0,
    )
    .await;
    tenant
        .store
        .publish(&attempt, &candidate)
        .await
        .expect("the publish");

    let answer = decide(&tenant, PRINCIPAL, REQUEST).await;
    assert_eq!(
        answer,
        Receipt::Committed(vec![published(
            "spec.policy",
            1,
            candidate.commit.0.clone()
        )])
    );

    // Git evidence is gone: 65 later versions hide the witness behind the fallback's depth, the
    // witness column is cleared, and the attempt is revoked — so nothing but row 2 can answer.
    advance_versions(&tenant.store, "spec.policy", 1, 65).await;
    let cleared = sqlx::query(
        "DELETE FROM knowledge_staged_commits WHERE principal_id = ? AND request_id = ?",
    )
    .bind(PRINCIPAL)
    .bind(REQUEST)
    .execute(
        &mut *tenant
            .db
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("clear the witness");
    assert_eq!(cleared.rows_affected(), 1);
    tenant
        .store
        .discard(&attempt)
        .await
        .expect("the revocation");
    let repaired = row(&tenant.db.connection, PRINCIPAL, REQUEST).await;
    let _ = tenant.db.connection.close().await;

    let reopened = open(&tenant.root).await;
    let restarted = expect_ok(
        receipt(
            &reopened.db.connection,
            &reopened.store,
            COLLECTION,
            PRINCIPAL,
            REQUEST,
        )
        .await,
        "the receipt after a restart",
    );
    assert_eq!(
        restarted, answer,
        "row 2 answers the persisted state with no Git evidence left"
    );
    assert_eq!(
        row(&reopened.db.connection, PRINCIPAL, REQUEST).await,
        repaired,
        "a second read rewrites no column, `updated_at` included"
    );
}

/// Transaction I2's guard: the receipt is written by the first repair and by no later one.
#[tokio::test]
async fn the_receipt_is_written_once_and_a_later_settle_changes_nothing() {
    let tenant = tenant().await;
    admit(&tenant.db.connection, PRINCIPAL, "req-once", &["spec.once"]).await;
    let claim = [ClaimTarget {
        collection: COLLECTION,
        entry_id: "spec.once",
    }];

    let first = expect_ok(
        settle_intent(
            &tenant.db.connection,
            &Settlement {
                collection: COLLECTION,
                principal_id: PRINCIPAL,
                request_id: "req-once",
                receipt: ReceiptState::Committed,
                outcomes: "[]",
                published: &claim,
                unpublished: &[],
                findings: &[],
                moves: &[],
            },
        )
        .await,
        "the first settle",
    );
    assert!(first, "the first repair writes the receipt");
    let settled = row(&tenant.db.connection, PRINCIPAL, "req-once").await;
    assert_eq!(settled.receipt, Some(ReceiptState::Committed));

    let second = expect_ok(
        settle_intent(
            &tenant.db.connection,
            &Settlement {
                collection: COLLECTION,
                principal_id: PRINCIPAL,
                request_id: "req-once",
                receipt: ReceiptState::Committed,
                outcomes: "[]",
                published: &claim,
                unpublished: &[],
                findings: &[],
                moves: &[],
            },
        )
        .await,
        "the second settle",
    );
    assert!(!second, "a settled row matches nothing");
    assert_eq!(
        row(&tenant.db.connection, PRINCIPAL, "req-once").await,
        settled,
        "the second repair rewrites no column"
    );
}

/// QC2 finding 3: the receipt transition gates the finding write. A loser of the exactly-once guard
/// commits no finding, and the winner's empty set is what the request keeps.
#[tokio::test]
async fn a_losing_repair_writes_no_finding() {
    let tenant = tenant().await;
    admit(
        &tenant.db.connection,
        PRINCIPAL,
        "req-loser",
        &["spec.loser"],
    )
    .await;
    let claim = [ClaimTarget {
        collection: COLLECTION,
        entry_id: "spec.loser",
    }];
    let moves = [DependencyMove {
        collection: COLLECTION.to_string(),
        entry_id: "spec.dep".to_string(),
        declared_version: 1,
        observed_version: 2,
    }];
    let finding = FindingRow {
        principal_id: PRINCIPAL,
        request_id: "req-loser",
        document_collection: COLLECTION,
        document_entry_id: "spec.loser",
        document_version: 1,
        document_commit: "5f1c2d9e07ab34c8d61e0b9a7f3c48e2d5107b6a",
    };

    // The winner: no dependency move, so its terminal set carries no finding.
    let winner = expect_ok(
        settle_intent(
            &tenant.db.connection,
            &Settlement {
                collection: COLLECTION,
                principal_id: PRINCIPAL,
                request_id: "req-loser",
                receipt: ReceiptState::Committed,
                outcomes: "[]",
                published: &claim,
                unpublished: &[],
                findings: &[],
                moves: &[],
            },
        )
        .await,
        "the winning settle",
    );
    assert!(winner);

    // The loser still holds an unsettled snapshot whose observation saw a move. Its guarded update
    // matches nothing, so its finding must not land after the receipt became terminal.
    let loser = expect_ok(
        settle_intent(
            &tenant.db.connection,
            &Settlement {
                collection: COLLECTION,
                principal_id: PRINCIPAL,
                request_id: "req-loser",
                receipt: ReceiptState::Committed,
                outcomes: "[]",
                published: &claim,
                unpublished: &[],
                findings: std::slice::from_ref(&finding),
                moves: &moves,
            },
        )
        .await,
        "the losing settle",
    );
    assert!(!loser, "the settled row matches nothing");
    assert!(
        expect_ok(
            read_findings(&tenant.db.connection, PRINCIPAL, "req-loser").await,
            "the findings",
        )
        .is_empty(),
        "a losing repair writes no finding"
    );
}

/// The unpublished half of I2: a target the settled record leaves unpublished loses its
/// reservation, and the stored row answers that outcome after a restart.
#[tokio::test]
async fn an_incomplete_repair_releases_the_unpublished_targets_reservation() {
    let tenant = tenant().await;
    admit(&tenant.db.connection, PRINCIPAL, "req-half", &["spec.half"]).await;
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
            &tenant.db.connection,
            &Settlement {
                collection: COLLECTION,
                principal_id: PRINCIPAL,
                request_id: "req-half",
                receipt: ReceiptState::Incomplete,
                outcomes: &serde_json::to_string(&outcomes).expect("outcomes"),
                published: &[],
                unpublished: &claim,
                findings: &[],
                moves: &[],
            },
        )
        .await,
        "the incomplete repair",
    );
    assert!(written);
    assert_eq!(
        expect_ok(
            read_claim(&tenant.db.connection, COLLECTION, "spec.half").await,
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

/// QC3-1/QC2-2: the witness recorded at step 4b proves a publication the head has left far behind.
///
/// The intent is published, I2 never runs, and 65 later versions supersede it. The attempt is then
/// revoked, so no batch record, no live marker and no bounded walk (64) can answer — only the
/// staged candidate's reachability can. A depth cap treated as absence would answer `unknown` here
/// and invite a resend of a write that landed.
#[tokio::test]
async fn a_published_witness_survives_sixty_five_later_versions() {
    let tenant = tenant().await;
    admit(&tenant.db.connection, PRINCIPAL, REQUEST, &["spec.policy"]).await;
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
    witness(
        &tenant.db.connection,
        PRINCIPAL,
        REQUEST,
        0,
        "spec.policy",
        None,
        &candidate.commit.0,
    )
    .await;
    tenant
        .store
        .publish(&attempt, &candidate)
        .await
        .expect("the publish");

    advance_versions(&tenant.store, "spec.policy", 1, 65).await;
    tenant
        .store
        .discard(&attempt)
        .await
        .expect("the revocation");

    let answer = decide(&tenant, PRINCIPAL, REQUEST).await;
    assert_eq!(
        answer,
        Receipt::Committed(vec![published(
            "spec.policy",
            1,
            candidate.commit.0.clone()
        )]),
        "the witness is proved by reachability, however deep the supersession"
    );
    assert_eq!(
        row(&tenant.db.connection, PRINCIPAL, REQUEST).await.receipt,
        Some(ReceiptState::Committed)
    );
}

/// QC1-2/QC2-4: a repair that runs before I2 records the post-publication finding with the receipt.
///
/// The dependency moves after the check; the write publishes; the process stops before I2. The
/// next read repairs the receipt **and** the finding in one I2, and a repeated read writes neither
/// again.
#[tokio::test]
async fn a_repair_records_the_dependency_finding_with_the_receipt() {
    let tenant = tenant().await;
    let dep_attempt = tenant.store.begin_attempt().await.expect("attempt");
    let dep = stage(
        &tenant.store,
        &dep_attempt,
        "spec.dep",
        "peer.globex",
        "req-dep",
        None,
    )
    .await;
    tenant
        .store
        .publish(&dep_attempt, &dep)
        .await
        .expect("the dependency");

    let dependencies = [Dependency {
        collection: COLLECTION.to_string(),
        entry_id: "spec.dep".to_string(),
        version: 1,
    }];
    admit_declaring(
        &tenant.db.connection,
        PRINCIPAL,
        REQUEST,
        &["spec.ours"],
        &dependencies,
    )
    .await;
    let attempt = tenant.store.begin_attempt().await.expect("attempt");
    let candidate = stage(
        &tenant.store,
        &attempt,
        "spec.ours",
        PRINCIPAL,
        REQUEST,
        None,
    )
    .await;
    witness(
        &tenant.db.connection,
        PRINCIPAL,
        REQUEST,
        0,
        "spec.ours",
        None,
        &candidate.commit.0,
    )
    .await;
    let intent = row(&tenant.db.connection, PRINCIPAL, REQUEST).await;
    expect_ok(
        mindcore_runtime::spoke::entry::deps::check_dependencies_sync(&tenant.store, &intent),
        "the passing check",
    );

    // The move lands after the check; the write publishes; I2 never runs.
    let mover = tenant.store.begin_attempt().await.expect("attempt");
    let moved = stage(
        &tenant.store,
        &mover,
        "spec.dep",
        "peer.globex",
        "req-dep2",
        Some(1),
    )
    .await;
    tenant
        .store
        .publish(&mover, &moved)
        .await
        .expect("the moved dependency");
    tenant
        .store
        .publish(&attempt, &candidate)
        .await
        .expect("the publication");

    let answer = decide(&tenant, PRINCIPAL, REQUEST).await;
    assert_eq!(
        answer,
        Receipt::Committed(vec![published("spec.ours", 1, candidate.commit.0.clone())])
    );
    let findings = expect_ok(
        read_findings(&tenant.db.connection, PRINCIPAL, REQUEST).await,
        "the findings",
    );
    assert_eq!(findings.len(), 1, "the repair records the finding once");
    assert_eq!(findings[0].document_entry_id, "spec.ours");
    assert_eq!(findings[0].document_version, 1);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&findings[0].moves).expect("the moves"),
        serde_json::json!([{
            "collection": COLLECTION,
            "entry_id": "spec.dep",
            "declared_version": 1,
            "observed_version": 2
        }])
    );

    // Row 2 answers now; the repair runs no second time and writes no second finding.
    assert_eq!(decide(&tenant, PRINCIPAL, REQUEST).await, answer);
    assert_eq!(
        expect_ok(
            read_findings(&tenant.db.connection, PRINCIPAL, REQUEST).await,
            "the findings after a repeat",
        )
        .len(),
        1
    );
}
