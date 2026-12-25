use super::fixture::*;
use crate::spoke::served_review::*;

/// A publication that lands before the boundary write is answered by a refusal that records
/// nothing: the claim, the operation row and the write are all inside the rolled-back guard.
#[tokio::test]
async fn a_publication_before_the_write_refuses_and_records_nothing() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, target) = key_and_target(&fixture).await;
    let review = fixture.review();
    let port = fixture.port();
    let caller = principal();
    let request_scope = scope();
    let document = fixture.document();

    let (arrived, mut reached) = unbounded_channel();
    let (release, parked) = unbounded_channel();
    let root = fixture.park_root().await;
    faults::arm(faults::WRITE, &root, arrived, parked);
    let reanchor = review.reanchor(&port, &caller, &request_scope, &document, &key, &target);
    let publish = async {
        let _ = reached.recv().await;
        fixture
            .publish_unfenced(&bytes("spec.source", "alpha body, revised again"))
            .await;
        let _ = release.send(());
    };
    let (answer, ()) = tokio::join!(reanchor, publish);
    let refused = expect_refused(answer, "a re-anchor under a moved head");
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
    assert_eq!(reason_of(&refused), HEAD_MOVED);
    assert_eq!(
        fixture.owner_row("ke_fact").await.1,
        1,
        "the owner write never lands"
    );
    assert_eq!(fixture.count("finding_review_decisions").await, 0);
    assert_eq!(
        fixture.count("finding_reanchor_operations").await,
        0,
        "the operation row the call opened is rolled back with it"
    );
}

/// A publication that lands after the write rolls the write back: the owner row, the operation and
/// the decision are one transaction, so a refused call changed nothing.
#[tokio::test]
async fn a_publication_after_the_write_rolls_the_write_back() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, target) = key_and_target(&fixture).await;
    let review = fixture.review();
    let port = fixture.port();
    let caller = principal();
    let request_scope = scope();
    let document = fixture.document();

    let (arrived, mut reached) = unbounded_channel();
    let (release, parked) = unbounded_channel();
    let root = fixture.park_root().await;
    faults::arm(faults::POST_WRITE, &root, arrived, parked);
    let reanchor = review.reanchor(&port, &caller, &request_scope, &document, &key, &target);
    let publish = async {
        let _ = reached.recv().await;
        fixture
            .publish_unfenced(&bytes("spec.source", "alpha body, revised again"))
            .await;
        let _ = release.send(());
    };
    let (answer, ()) = tokio::join!(reanchor, publish);
    let refused = expect_refused(answer, "a re-anchor whose head moved after its write");
    assert_eq!(reason_of(&refused), HEAD_MOVED, "{refused:?}");
    assert_eq!(
        fixture.owner_row("ke_fact").await.1,
        1,
        "the written row is rolled back, not compensated"
    );
    assert_eq!(
        fixture.owner_payload().await["source_anchor"]["extensions"]["mindcore"]["document_anchor"]
            ["version"],
        json!(1)
    );
    assert_eq!(fixture.count("finding_review_decisions").await, 0);
    assert_eq!(fixture.count("finding_reanchor_operations").await, 0);
}

/// A crash inside the guard rolls the claim and the owner write back: the operation is absent and
/// the row untouched, so the retry is the first attempt and writes once.
#[tokio::test]
async fn a_crash_rolls_back_the_claim_and_the_owner_write() {
    let _guard = fault_guard().await;
    let mut fixture = Fixture::open().await;
    let (key, target) = key_and_target(&fixture).await;
    let caller = principal();
    let request_scope = scope();
    let document = fixture.document();

    let (arrived, mut reached) = unbounded_channel();
    // The park is never released: the crash is the call being dropped while it waits there.
    let (_release, parked) = unbounded_channel();
    let root = fixture.park_root().await;
    faults::arm(faults::POST_WRITE, &root, arrived, parked);
    let first = {
        let review = fixture.review();
        let port = fixture.port();
        let caller = principal();
        let request_scope = scope();
        let document = fixture.document();
        let key = key.clone();
        let target = target.clone();
        tokio::spawn(async move {
            review
                .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                .await
        })
    };
    // The crash is a crash only once the call is inside its guard. A call dropped before the park
    // would leave the one-shot arm standing, and the retry would then wait on that arm for a
    // release nobody sends; a park that never arrives is disarmed before this test fails.
    let reached_the_write = matches!(
        tokio::time::timeout(std::time::Duration::from_secs(10), reached.recv()).await,
        Ok(Some(()))
    );
    if !reached_the_write {
        faults::disarm(faults::POST_WRITE, &root);
        panic!("the call never reached the write inside its guard");
    }
    first.abort();
    assert!(
        first.await.is_err(),
        "the call was dropped inside its guard"
    );
    // The cancelled call left its transaction owed, so its connection closes instead of serving
    // it; that close is what rolls the claim and the write back. Waiting for it takes the place of
    // sleeping at the rollback.
    match fixture.authorities.for_tenant(TENANT).await {
        SpokeResult::Ok(db) => db
            .connection
            .close()
            .await
            .expect("the crashed handle's close"),
        SpokeResult::Reject(reject) => panic!("the tenant after the crash: {reject:?}"),
    }
    // The crash closed the connection the dropped call held, so both the rollback check and the
    // retry run on a restarted process: one fresh authority root over the same directory.
    fixture.restart().await;
    assert_eq!(
        fixture.count("finding_reanchor_operations").await,
        0,
        "the claim is rolled back with the crash"
    );
    assert_eq!(
        fixture.owner_row("ke_fact").await.1,
        1,
        "the write is rolled back with it"
    );
    assert_eq!(fixture.count("finding_review_decisions").await, 0);

    let reanchored = expect_ok(
        fixture
            .review()
            .reanchor(
                &fixture.port(),
                &caller,
                &request_scope,
                &document,
                &key,
                &target,
            )
            .await,
        "the retry after the crash",
    );
    assert_eq!(reanchored.revision, 2, "the retry writes once");
    assert_eq!(fixture.owner_row("ke_fact").await.1, 2);
    assert_eq!(
        fixture.operation().await,
        Some(("written".to_owned(), Some(2)))
    );
    assert_eq!(fixture.count("finding_review_decisions").await, 1);
}

/// A finding that stops being evidence between the probe and the guard refuses there: the guard
/// recomputes the owner's findings inside its own transaction instead of trusting the probe.
#[tokio::test]
async fn a_finding_repaired_between_probe_and_guard_refuses_at_the_guard() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, target) = key_and_target(&fixture).await;

    let (arrived, mut reached) = unbounded_channel();
    let (release, parked) = unbounded_channel();
    let root = fixture.park_root().await;
    faults::arm(faults::BEFORE_GUARD, &root, arrived, parked);
    let reanchor = {
        let review = fixture.review();
        let port = fixture.port();
        let document = fixture.document();
        let key = key.clone();
        let target = target.clone();
        tokio::spawn(async move {
            review
                .reanchor(&port, &principal(), &scope(), &document, &key, &target)
                .await
        })
    };
    let _ = reached.recv().await;
    // Between the probe and the guard, the owner repairs its own anchor: the drift the key names
    // is gone, so the guard's recompute — a lineage successor acquiring its section would leave
    // the same trace — must refuse instead of recording the decision.
    fixture.repair_owner(anchor(2)).await;
    let repaired = fixture.owner_row("ke_fact").await;
    let _ = release.send(());

    let refused = expect_refused(
        reanchor.await.expect("the re-anchor's task"),
        "a re-anchor whose evidence left between probe and guard",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
    assert_eq!(reason_of(&refused), FINDING_NOT_FOUND);
    assert_eq!(
        fixture.owner_row("ke_fact").await,
        repaired,
        "the repaired owner is untouched"
    );
    assert_eq!(fixture.count("finding_review_decisions").await, 0);
    assert_eq!(fixture.count("finding_reanchor_operations").await, 0);
}

/// A tombstone published between admission and the written-receipt probe refuses there: the probe
/// re-admits on its own transaction, so the disclosure row that is still standing admits nothing.
#[tokio::test]
async fn a_tombstone_between_admission_and_the_written_probe_refuses() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, target) = key_and_target(&fixture).await;
    expect_ok(
        fixture
            .review()
            .reanchor(
                &fixture.port(),
                &principal(),
                &scope(),
                &fixture.document(),
                &key,
                &target,
            )
            .await,
        "the recorded re-anchor",
    );
    let owner = fixture.owner_row("ke_fact").await;

    let (arrived, mut reached) = unbounded_channel();
    let (release, parked) = unbounded_channel();
    let root = fixture.park_root().await;
    faults::arm(faults::AFTER_ADMISSION, &root, arrived, parked);
    let replay = {
        let review = fixture.review();
        let port = fixture.port();
        let document = fixture.document();
        let key = key.clone();
        let target = target.clone();
        tokio::spawn(async move {
            review
                .reanchor(&port, &principal(), &scope(), &document, &key, &target)
                .await
        })
    };
    let _ = reached.recv().await;
    // The document is deleted between admission and the probe, and its disclosure row is put
    // back by the metadata entry itself: only the probe's own head check can refuse this.
    expect_ok(
        fixture
            .gate_publish(vec![("spec.source", Some(2), Vec::new())])
            .await,
        "the delete",
    );
    expect_ok(
        fixture.try_seed_document("spec.source").await,
        "the disclosure row restored over a tombstone",
    );
    assert_eq!(fixture.rows_of("spec.source").await, 1);
    let _ = release.send(());

    let refused = expect_refused(
        replay.await.expect("the replay's task"),
        "the written receipt of a deleted document",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
    assert!(refused.details.is_none(), "the absence carries no details");
    assert_eq!(
        fixture.owner_row("ke_fact").await,
        owner,
        "the replay wrote nothing"
    );
    assert_eq!(fixture.count("finding_review_decisions").await, 1);
    assert_eq!(fixture.count("finding_reanchor_operations").await, 1);
}

/// A stale non-delete replay cannot recreate a row after the delete that removed it: step 8 holds
/// the publication fence from its head observation to its row write, so the delete that would
/// overtake it cannot land inside that window.
///
/// The metadata park runs inside step 8's synchronous fence, so it blocks the thread that runs the
/// store's inline worker — the test body itself on a current-thread runtime, which could never then
/// send the release. Two workers keep the body and the parked replay on different threads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_replays_metadata_row_cannot_outlive_the_delete_that_removed_it() {
    let _guard = fault_guard().await;
    let fixture = Arc::new(Fixture::open().await);
    // v3 through a request we can replay; the document is then deleted.
    let (replayed, digest) = request_identity();
    let third = bytes("spec.source", "alpha body, third");
    expect_ok(
        fixture
            .gate_write(
                &replayed,
                &digest,
                vec![("spec.source", Some(2), third.clone())],
            )
            .await,
        "the third version",
    );

    let (arrived, mut reached) = unbounded_channel();
    let (release, parked) = unbounded_channel();
    crate::spoke::entry::gate::faults::arm_metadata_park(&replayed, arrived, parked);
    // The replay parks inside step 8, holding the fence, after reading the non-deleted head.
    let replay = {
        let fixture = Arc::clone(&fixture);
        tokio::spawn(async move {
            fixture
                .gate_write(&replayed, &digest, vec![("spec.source", Some(2), third)])
                .await
        })
    };
    let _ = reached.recv().await;
    assert_eq!(
        fixture.head("spec.source").await,
        Some(3),
        "the replay observed a live head"
    );

    // The delete cannot land inside the replay's fence.
    let mut delete = {
        let fixture = Arc::clone(&fixture);
        tokio::spawn(async move {
            fixture
                .gate_publish(vec![("spec.source", Some(3), Vec::new())])
                .await
        })
    };
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(150), &mut delete)
            .await
            .is_err(),
        "the delete waits for the replay's metadata fence"
    );
    assert_eq!(
        fixture.head("spec.source").await,
        Some(3),
        "no head moved inside the fence"
    );
    let _ = release.send(());
    expect_ok(replay.await.expect("the replay's task"), "the replay");
    expect_ok(delete.await.expect("the delete's task"), "the delete");

    // The delete's own step 8 removed the row the replay wrote, because it ran after it.
    assert_eq!(fixture.head("spec.source").await, Some(4));
    assert_eq!(
        fixture.rows_of("spec.source").await,
        0,
        "the row did not outlive the delete"
    );
    assert_eq!(
        fixture.claim_state("spec.source").await.as_deref(),
        Some("published")
    );
}

/// A gate publication of the reviewed document cannot land inside a re-anchor's transaction:
/// the gate's admission waits for the guarded write's commit, so the target the re-anchor
/// records is that document's head at commit, and the publication follows it. The batch also
/// settles after its fence on the tenant's single connection, so the post-publish work the
/// fence must not cover is exercised rather than assumed.
#[tokio::test]
async fn a_gate_publication_waits_for_the_reanchors_transaction_and_lands_after_its_commit() {
    let _guard = fault_guard().await;
    let fixture = Arc::new(Fixture::open().await);
    // The batch's second target, so the gate settles after its publish (a settlement takes the
    // fence again). The reviewed document is the batch's first target.
    expect_ok(
        fixture
            .gate_publish(vec![(
                "spec.second",
                None,
                bytes("spec.second", "second body"),
            )])
            .await,
        "the sibling document",
    );
    let (key, target) = key_and_target(&fixture).await;
    let caller = principal();
    let request_scope = scope();
    let document = fixture.document();

    let (arrived, mut reached) = unbounded_channel();
    let (release, parked) = unbounded_channel();
    let root = fixture.park_root().await;
    faults::arm(faults::AFTER_FINISH, &root, arrived, parked);
    let reanchor = {
        let review = fixture.review();
        let port = fixture.port();
        tokio::spawn(async move {
            review
                .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                .await
        })
    };
    let _ = reached.recv().await;
    assert_eq!(
        fixture.head("spec.source").await,
        Some(2),
        "the reviewed head while the guarded write is held"
    );

    let mut publish = {
        let fixture = Arc::clone(&fixture);
        tokio::spawn(async move {
            fixture
                .gate_publish(vec![
                    (
                        "spec.source",
                        Some(2),
                        bytes("spec.source", "alpha body, published after the commit"),
                    ),
                    (
                        "spec.second",
                        Some(1),
                        bytes("spec.second", "second body, revised"),
                    ),
                ])
                .await
        })
    };
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(150), &mut publish)
            .await
            .is_err(),
        "the gate waits for the guarded write's transaction"
    );
    assert_eq!(
        fixture.head("spec.source").await,
        Some(2),
        "the reviewed head did not move inside the transaction"
    );

    let _ = release.send(());
    let reanchored = expect_ok(
        reanchor.await.expect("the re-anchor's task"),
        "the re-anchor under a waiting publication",
    );
    assert_eq!(
        reanchored.revision, 2,
        "the target was the reviewed document's head at commit"
    );
    assert_eq!(
        fixture.owner_payload().await["source_anchor"]["extensions"]["mindcore"]["document_anchor"]
            ["version"],
        json!(2),
        "the anchor the re-anchor wrote names the commit-time head"
    );

    let published = tokio::time::timeout(std::time::Duration::from_secs(30), publish)
        .await
        .expect("the gate must not deadlock on its own fence")
        .expect("the publication's task");
    let Receipt::Committed(outcomes) = expect_ok(published, "the gate's batch") else {
        panic!("the batch committed every target");
    };
    let moved = outcomes
        .iter()
        .find(|outcome| outcome.entry_id == "spec.source")
        .expect("the reviewed document's own target");
    assert!(moved.published, "{moved:?}");
    assert_eq!(
        moved.version,
        Some(3),
        "the publication landed after the commit: {moved:?}"
    );
    assert_eq!(fixture.head("spec.source").await, Some(3));
    assert_eq!(fixture.head("spec.second").await, Some(2));
    assert_eq!(fixture.count("finding_review_decisions").await, 1);
}
