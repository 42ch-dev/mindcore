use super::fixture::*;
use crate::spoke::served_review::*;

/// A second call cannot enter while the holder's transaction is open: it waits, then answers the
/// receipt the holder committed.
#[tokio::test]
async fn a_second_call_waits_for_the_holder_and_then_answers_its_receipt() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, target) = key_and_target(&fixture).await;
    let caller = principal();
    let request_scope = scope();
    let document = fixture.document();

    let (arrived, mut reached) = unbounded_channel();
    let (release, parked) = unbounded_channel();
    let root = fixture.park_root().await;
    faults::arm(faults::WRITE, &root, arrived, parked);
    let first = {
        let review = fixture.review();
        let port = fixture.port();
        let caller = caller.clone();
        let request_scope = request_scope.clone();
        let document = document.clone();
        let key = key.clone();
        let target = target.clone();
        tokio::spawn(async move {
            review
                .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                .await
        })
    };
    let _ = reached.recv().await;
    let mut second = {
        let review = fixture.review();
        let port = fixture.port();
        let caller = caller.clone();
        let request_scope = request_scope.clone();
        let document = document.clone();
        let key = key.clone();
        let target = target.clone();
        tokio::spawn(async move {
            review
                .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                .await
        })
    };
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(150), &mut second)
            .await
            .is_err(),
        "the second call cannot enter the guard the first one holds"
    );
    let _ = release.send(());
    let first = expect_ok(
        first.await.expect("the first call's task"),
        "the call that held the guard",
    );
    let second = expect_ok(
        second.await.expect("the second call's task"),
        "the call that waited",
    );
    assert_eq!(first.revision, 2);
    assert_eq!(
        second.revision, 2,
        "the waiter answers the committed receipt"
    );
    assert_eq!(
        fixture.owner_row("ke_fact").await.1,
        2,
        "one write, not two"
    );
    assert_eq!(fixture.count("finding_review_decisions").await, 1);
    assert_eq!(
        fixture.operation().await,
        Some(("written".to_owned(), Some(2)))
    );
}

/// An anchor another writer moved to the target carries no generation of this operation, so a
/// fresh call refuses it rather than claiming a write nobody recorded.
#[tokio::test]
async fn a_foreign_anchor_is_never_claimed_as_the_operations_write() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, target) = key_and_target(&fixture).await;
    fixture.move_anchor_by_another_writer(anchor(2)).await;
    let before = fixture.owner_row("ke_fact").await.1;

    let refused = expect_refused(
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
        "a foreign anchor at the target",
    );
    assert_eq!(reason_of(&refused), ALREADY_AT_TARGET, "{refused:?}");
    assert_eq!(fixture.owner_row("ke_fact").await.1, before);
    assert_eq!(fixture.count("finding_review_decisions").await, 0);
    assert_eq!(fixture.count("finding_reanchor_operations").await, 0);
}

/// An operation migrated with a generation its anchor never carried cannot prove a write: the
/// retry writes once under that generation and only then records.
#[tokio::test]
async fn a_migrated_operation_without_a_provenance_is_written_again() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, target) = key_and_target(&fixture).await;
    fixture
        .insert_pending_operation(&key, &target, "rgn_migrated")
        .await;
    // The migrated anchor already names the target but carries no generation.
    fixture.move_anchor_by_another_writer(anchor(2)).await;
    let before = fixture.owner_row("ke_fact").await.1;
    assert_eq!(fixture.count("finding_review_decisions").await, 0);

    let reanchored = expect_ok(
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
        "the retry of a migrated operation",
    );
    assert_eq!(
        fixture.owner_row("ke_fact").await.1,
        before + 1,
        "the unproven write is made again"
    );
    assert_eq!(reanchored.revision, before as u64 + 1);
    assert_eq!(
        fixture.owner_payload().await["source_anchor"]["extensions"]["mindcore"]["document_anchor"]
            ["generation"],
        json!("rgn_migrated"),
        "the written anchor carries the operation's own generation"
    );
    assert_eq!(
        fixture.operation().await,
        Some(("written".to_owned(), Some(before + 1)))
    );
    assert_eq!(fixture.count("finding_review_decisions").await, 1);
}

/// The re-anchor writes through the configured port's wrapped store: a wrapper around that store
/// sees the in-transaction write, so the path is the boundary and not a bypass.
#[tokio::test]
async fn a_configured_wrapper_observes_the_reanchors_write() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, target) = key_and_target(&fixture).await;
    let seen = Arc::new(Seen::default());
    let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&fixture.authorities)));
    let wrapper: Arc<dyn ScopedKnowledgeBoundary> = Arc::new(Recording {
        inner: routed.clone(),
        seen: Arc::clone(&seen),
    });
    let port = MindKnowledgePort::new(
        Arc::clone(&fixture.authorities),
        Arc::clone(&fixture.repos),
        wrapper,
        routed.clone(),
    );

    let reanchored = expect_ok(
        fixture
            .review()
            .reanchor(
                &port,
                &principal(),
                &scope(),
                &fixture.document(),
                &key,
                &target,
            )
            .await,
        "the re-anchor through the configured wrapper",
    );
    assert_eq!(reanchored.revision, 2);
    assert_eq!(
        seen.in_tx.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the configured wrapper's in-transaction write received the re-anchor"
    );
    assert_eq!(fixture.owner_row("ke_fact").await.1, 2);
}

/// A wrapper that implements only the guarded method applies its policy to both write paths: the
/// ordinary put and the re-anchor meet it once each and answer its refusal, so nothing bypasses it.
#[tokio::test]
async fn a_wrapper_policy_covers_the_ordinary_put_and_the_reanchor_once() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, target) = key_and_target(&fixture).await;
    let seen = Arc::new(Seen::default());
    let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&fixture.authorities)));
    let wrapper: Arc<dyn ScopedKnowledgeBoundary> = Arc::new(Refusing {
        inner: routed.clone(),
        seen: Arc::clone(&seen),
    });
    let port = MindKnowledgePort::new(
        Arc::clone(&fixture.authorities),
        Arc::clone(&fixture.repos),
        wrapper,
        routed.clone(),
    );
    let request_scope = scope();
    let caller = principal();
    let document = fixture.document();

    let entry = KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody::default(),
        canonical_name: KnowledgeEntryCanonicalName::try_from("ke_fact name".to_owned())
            .expect("a canonical name"),
        created_at: None,
        disclosure: None,
        entry_id: "ke_fact".to_owned(),
        entry_type: "claim".to_owned(),
        extensions: Default::default(),
        modules: Default::default(),
        owner: None,
        revision: None,
        schema_version: std::num::NonZeroU64::new(1).expect("a non-zero schema"),
        source_anchor: Some(
            serde_json::from_value(json!({
                "schema_version": 1,
                "source_id": "docs/spec.source",
                "extensions": {"mindcore": {"document_anchor": anchor(1)}},
            }))
            .expect("the anchor shape parses"),
        ),
        status: "confirmed".to_owned(),
        updated_at: None,
    };
    let ordinary = expect_refused(
        port.put_scoped_knowledge_entry(&request_scope, entry, None)
            .await,
        "the ordinary put through the wrapper",
    );
    let reanchored = expect_refused(
        fixture
            .review()
            .reanchor(&port, &caller, &request_scope, &document, &key, &target)
            .await,
        "the re-anchor through the wrapper",
    );
    assert_eq!(
        (ordinary.code, ordinary.message),
        (reanchored.code, reanchored.message),
        "one policy, one refusal, for both write paths"
    );
    assert_eq!(
        seen.in_tx.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "each write path met the guarded method once"
    );
    assert_eq!(
        fixture.owner_row("ke_fact").await.1,
        1,
        "nothing was written"
    );
}

/// A target section the version does not carry is refused before the boundary writes anything.
#[tokio::test]
async fn a_target_section_the_version_does_not_carry_is_refused() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, _) = key_and_target(&fixture).await;
    let owner = fixture.owner_row("ke_fact").await;

    let refused = expect_refused(
        fixture
            .review()
            .reanchor(
                &fixture.port(),
                &principal(),
                &scope(),
                &fixture.document(),
                &key,
                &AnchorTarget {
                    version: 2,
                    section: Some("nope".to_owned()),
                },
            )
            .await,
        "a target section the version does not carry",
    );
    assert_eq!(reason_of(&refused), TARGET_SECTION_MISSING, "{refused:?}");
    assert_eq!(fixture.owner_row("ke_fact").await, owner);
    assert_eq!(fixture.count("finding_review_decisions").await, 0);
    assert_eq!(fixture.count("finding_reanchor_operations").await, 0);
}

/// A withdrawal between the probe and the boundary leaves no mutation: the guard re-checks the
/// caller's live grant in the transaction that would record the decision.
#[tokio::test]
async fn a_withdrawal_before_the_boundary_leaves_no_mutation() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, target) = key_and_target(&fixture).await;
    let review = fixture.review();
    let port = fixture.port();
    let caller = principal();
    let request_scope = scope();
    let document = fixture.document();
    let owner = fixture.owner_row("ke_fact").await;

    let (arrived, mut reached) = unbounded_channel();
    let (release, parked) = unbounded_channel();
    let root = fixture.park_root().await;
    faults::arm(faults::BEFORE_GUARD, &root, arrived, parked);
    let reanchor = review.reanchor(&port, &caller, &request_scope, &document, &key, &target);
    let withdraw = async {
        let _ = reached.recv().await;
        sqlx::query("UPDATE memory_grants SET revoked_at = '2026-12-04T10:00:00.000Z'")
            .execute(
                &mut *fixture
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("the withdrawal");
        let _ = release.send(());
    };
    let (answer, ()) = tokio::join!(reanchor, withdraw);
    let refused = expect_refused(answer, "a re-anchor after the grant was withdrawn");
    assert_eq!(refused.code, SpokeRejectCode::NotAuthorized, "{refused:?}");
    assert_eq!(
        fixture.owner_row("ke_fact").await,
        owner,
        "nothing was written"
    );
    assert_eq!(fixture.count("finding_review_decisions").await, 0);
    assert_eq!(fixture.count("finding_reanchor_operations").await, 0);
}

/// Two reviewers that both probe before the operation exists: the one that enters the guard first
/// opens it, and the other — whose probe saw nothing — is refused by the recorded reviewer and
/// records nothing.
#[tokio::test]
async fn two_reviewers_probing_before_the_operation_exists_leave_one_operation() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, target) = key_and_target(&fixture).await;
    fixture.grant_named("p_other").await;
    let review = fixture.review();
    let port = fixture.port();
    let document = fixture.document();

    let (arrived, mut reached) = unbounded_channel();
    let (release, parked) = unbounded_channel();
    let root = fixture.park_root().await;
    faults::arm(faults::BEFORE_GUARD, &root, arrived, parked);
    let caller = principal();
    let request_scope = scope();
    let first = review.reanchor(&port, &caller, &request_scope, &document, &key, &target);
    let second = async {
        let _ = reached.recv().await;
        let answer = review
            .reanchor(
                &port,
                &principal_named("p_other"),
                &scope_named("p_other"),
                &document,
                &key,
                &target,
            )
            .await;
        let _ = release.send(());
        answer
    };
    let (first, second) = tokio::join!(first, second);
    let second = expect_ok(second, "the caller that entered the guard first");
    assert_eq!(second.revision, 2);
    let refused = expect_refused(first, "the caller whose probe saw no operation");
    assert_eq!(reason_of(&refused), REANCHOR_OWNED_ELSEWHERE, "{refused:?}");

    let reviewer: String = sqlx::query_scalar(
        "SELECT reviewer FROM finding_reanchor_operations WHERE owner_entry_id = 'ke_fact'",
    )
    .fetch_one(
        &mut *fixture
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the operation's reviewer");
    assert_eq!(reviewer, "p_other", "one operation, owned by its opener");
    let deciders: Vec<String> = sqlx::query_scalar("SELECT reviewer FROM finding_review_decisions")
        .fetch_all(
            &mut *fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the decision reviewers");
    assert_eq!(
        deciders,
        vec!["p_other".to_owned()],
        "one decision, by its owner"
    );
    assert_eq!(fixture.owner_row("ke_fact").await.1, 2, "one write");
}

/// A recorded operation is bound to its target: the same reviewer naming another target refuses
/// instead of rewriting the row.
#[tokio::test]
async fn a_different_target_on_a_recorded_operation_is_refused() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, target) = key_and_target(&fixture).await;
    let review = fixture.review();
    let port = fixture.port();
    let document = fixture.document();
    expect_ok(
        review
            .reanchor(&port, &principal(), &scope(), &document, &key, &target)
            .await,
        "the recorded re-anchor",
    );
    let owner = fixture.owner_row("ke_fact").await;

    let refused = expect_refused(
        review
            .reanchor(
                &port,
                &principal(),
                &scope(),
                &document,
                &key,
                &AnchorTarget {
                    version: 2,
                    section: Some("beta".to_owned()),
                },
            )
            .await,
        "a second target on a recorded operation",
    );
    assert_eq!(reason_of(&refused), REANCHOR_RECORDED, "{refused:?}");
    assert_eq!(fixture.owner_row("ke_fact").await, owner);
    assert_eq!(fixture.count("finding_review_decisions").await, 1);
}

/// A crashed operation whose document advanced cannot be completed: it refuses and keeps the
/// record, because the write it may have made is the only evidence of it.
#[tokio::test]
async fn a_crashed_operation_whose_head_advanced_refuses_with_the_operation_intact() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, target) = key_and_target(&fixture).await;
    fixture.insert_interrupted_operation(&key, &target).await;
    fixture
        .publish_unfenced(&bytes("spec.source", "alpha body, revised again"))
        .await;

    let refused = expect_refused(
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
        "a crashed operation whose head advanced",
    );
    assert_eq!(reason_of(&refused), TARGET_NOT_HEAD, "{refused:?}");
    assert_eq!(
        fixture.operation().await.map(|row| row.0),
        Some("pending".to_owned()),
        "the operation is kept until its write is proven finished or restored"
    );
    assert_eq!(fixture.count("finding_review_decisions").await, 0);
}
