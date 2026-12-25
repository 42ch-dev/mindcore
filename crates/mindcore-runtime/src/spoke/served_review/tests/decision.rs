use super::fixture::*;
use crate::spoke::served_review::*;

/// A cognition record's finding is decided through the record, not through its carrier's own
/// anchor: a live record validates, and a removed record refuses without a decision.
#[tokio::test]
async fn a_cognition_records_finding_is_decided_and_a_removed_record_is_not() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    fixture.grant().await;
    fixture
        .seed_cognition_record("ke_record_host", "rec_belief", anchor(1))
        .await;
    let findings = expect_ok(
        fixture
            .review()
            .findings(&principal(), &scope(), &fixture.document())
            .await,
        "the cognition listing",
    );
    let key = findings
        .items
        .iter()
        .find(|item| item.evidence.key.owner_kind == "cognition_record")
        .map(|item| item.evidence.key.clone())
        .expect("the record's drift is a finding");

    let decided = expect_ok(
        fixture
            .review()
            .decide(
                &principal(),
                &scope(),
                &fixture.document(),
                &key,
                DecisionStatus::Acknowledged,
                None,
            )
            .await,
        "a decision on a live cognition finding",
    );
    assert_eq!(decided.status, DecisionStatus::Acknowledged);
    assert_eq!(decided.reviewer, "p_reviewer");

    // The record row is what owns the finding: gone, the key names nothing decidable.
    fixture.remove_cognition_record("rec_belief").await;
    let before = fixture.count("finding_review_decisions").await;
    let refused = expect_refused(
        fixture
            .review()
            .decide(
                &principal(),
                &scope(),
                &fixture.document(),
                &key,
                DecisionStatus::Dismissed,
                None,
            )
            .await,
        "a decision on a removed record",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
    assert_eq!(reason_of(&refused), FINDING_NOT_FOUND);
    assert_eq!(
        fixture.count("finding_review_decisions").await,
        before,
        "no decision was recorded"
    );
}

/// An owner re-cited to a version the head's section matches is no longer the drifted evidence
/// the key describes, even though its anchor still lags the head.
#[tokio::test]
async fn a_decision_on_a_recitation_that_matches_the_head_refuses_without_mutation() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open_tenant().await;
    expect_ok(
        crate::spoke::entry::activation::activate(&fixture.connection).await,
        "the empty tenant's activation",
    );
    expect_ok(
        fixture
            .gate_publish(vec![(
                "spec.source",
                None,
                bytes("spec.source", "alpha one"),
            )])
            .await,
        "the create",
    );
    expect_ok(
        fixture
            .gate_publish(vec![(
                "spec.source",
                Some(1),
                bytes("spec.source", "alpha two"),
            )])
            .await,
        "the second version",
    );
    expect_ok(
        fixture
            .gate_publish(vec![(
                "spec.source",
                Some(2),
                bytes("spec.source", "alpha two"),
            )])
            .await,
        "the third version",
    );
    fixture.seed_owner(anchor(1)).await;
    fixture.grant().await;
    let findings = expect_ok(
        fixture
            .review()
            .findings(&principal(), &scope(), &fixture.document())
            .await,
        "the listing",
    );
    assert_eq!(
        findings.items.len(),
        1,
        "the v1 citation drifts from head v3"
    );
    let key = findings.items[0].evidence.key.clone();

    // The owner re-cites v2, whose alpha matches the head: the anchor still lags, the evidence
    // does not.
    fixture.repair_owner(anchor(2)).await;
    let before = fixture.count("finding_review_decisions").await;
    let refused = expect_refused(
        fixture
            .review()
            .decide(
                &principal(),
                &scope(),
                &fixture.document(),
                &key,
                DecisionStatus::Accepted,
                None,
            )
            .await,
        "a decision on a re-cited owner",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
    assert_eq!(reason_of(&refused), FINDING_NOT_FOUND);
    assert_eq!(
        fixture.count("finding_review_decisions").await,
        before,
        "no decision was recorded"
    );
}

/// A decision whose owner row is gone is still this document's review state; one whose owner is
/// present but hidden stays invisible, so the orphan rules cannot leak a peer's decision.
#[tokio::test]
async fn a_decision_whose_owner_is_gone_is_still_reported_and_a_hidden_one_is_not() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, _target) = key_and_target(&fixture).await;
    expect_ok(
        fixture
            .review()
            .decide(
                &principal(),
                &scope(),
                &fixture.document(),
                &key,
                DecisionStatus::Dismissed,
                None,
            )
            .await,
        "the decision",
    );

    // The owner row is gone; the decision survives and is reported.
    fixture.remove_owner_row().await;
    let findings = expect_ok(
        fixture
            .review()
            .findings(&principal(), &scope(), &fixture.document())
            .await,
        "the orphaned listing",
    );
    let orphan = findings
        .orphaned
        .iter()
        .find(|decision| decision.key == key)
        .expect("the decision outlives its owner");
    assert_eq!(orphan.status, DecisionStatus::Dismissed);

    // A withdrawn owner still has a storage row: it is withheld, not reported.
    let revoked = Fixture::open().await;
    let (revoked_key, _) = key_and_target(&revoked).await;
    expect_ok(
        revoked
            .review()
            .decide(
                &principal(),
                &scope(),
                &revoked.document(),
                &revoked_key,
                DecisionStatus::Acknowledged,
                None,
            )
            .await,
        "the revoked owner's decision",
    );
    revoked.revoke_owner().await;
    let findings = expect_ok(
        revoked
            .review()
            .findings(&principal(), &scope(), &revoked.document())
            .await,
        "the revoked listing",
    );
    assert!(
        findings
            .orphaned
            .iter()
            .all(|decision| decision.key != revoked_key),
        "a revoked owner's decision is withheld"
    );

    // A successor replaced the owner: its row is there, so the decision is withheld too.
    let superseded = Fixture::open().await;
    let (superseded_key, _) = key_and_target(&superseded).await;
    expect_ok(
        superseded
            .review()
            .decide(
                &principal(),
                &scope(),
                &superseded.document(),
                &superseded_key,
                DecisionStatus::Acknowledged,
                None,
            )
            .await,
        "the superseded owner's decision",
    );
    superseded.supersede_owner().await;
    let findings = expect_ok(
        superseded
            .review()
            .findings(&principal(), &scope(), &superseded.document())
            .await,
        "the superseded listing",
    );
    assert!(
        findings
            .orphaned
            .iter()
            .all(|decision| decision.key != superseded_key),
        "a superseded owner's decision is withheld"
    );

    // A present but hidden owner keeps its decision out of the listing.
    let hidden = Fixture::open().await;
    let (hidden_key, _) = key_and_target(&hidden).await;
    expect_ok(
        hidden
            .review()
            .decide(
                &principal(),
                &scope(),
                &hidden.document(),
                &hidden_key,
                DecisionStatus::Accepted,
                None,
            )
            .await,
        "the hidden owner's decision",
    );
    let (mut payload, _) = hidden.owner_row("ke_fact").await;
    if let Some(object) = payload.as_object_mut() {
        object.remove("owner");
        object.insert("disclosure".to_owned(), json!("owner-private"));
    }
    sqlx::query(
        "UPDATE knowledge_entries SET payload = ? \
             WHERE collection = ? AND entry_id = 'ke_fact'",
    )
    .bind(payload.to_string())
    .bind(&hidden.collection)
    .execute(
        &mut *hidden
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the owner made hidden");
    let findings = expect_ok(
        hidden
            .review()
            .findings(&principal(), &scope(), &hidden.document())
            .await,
        "the hidden listing",
    );
    assert!(
        findings
            .orphaned
            .iter()
            .all(|decision| decision.key != hidden_key),
        "a hidden owner's decision is not listed"
    );
}

/// A key listed before an ordinary owner repair describes evidence the document no longer
/// carries: the decision refuses without writing, even though the projection still names it.
#[tokio::test]
async fn a_decision_on_a_repaired_owner_refuses_without_mutation() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, _target) = key_and_target(&fixture).await;
    let findings = expect_ok(
        fixture
            .review()
            .findings(&principal(), &scope(), &fixture.document())
            .await,
        "the listing",
    );
    assert_eq!(findings.items.len(), 1, "the drifted anchor is listed");

    // The owner repairs itself to the head through the ordinary row writer: no rebuild runs.
    fixture.repair_owner(anchor(2)).await;
    let before = fixture.count("finding_review_decisions").await;

    let refused = expect_refused(
        fixture
            .review()
            .decide(
                &principal(),
                &scope(),
                &fixture.document(),
                &key,
                DecisionStatus::Accepted,
                None,
            )
            .await,
        "a decision on a repaired owner",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
    assert_eq!(reason_of(&refused), FINDING_NOT_FOUND);
    assert_eq!(
        fixture.count("finding_review_decisions").await,
        before,
        "no decision was recorded"
    );
}

/// A replay answers the recorded receipt and never rewrites an existing decision.
#[tokio::test]
async fn a_replay_never_rewrites_an_existing_decision() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, target) = key_and_target(&fixture).await;
    let review = fixture.review();
    let port = fixture.port();
    let caller = principal();
    let request_scope = scope();
    let document = fixture.document();
    let first = expect_ok(
        review
            .reanchor(&port, &caller, &request_scope, &document, &key, &target)
            .await,
        "the re-anchor",
    );
    // A later manual decision on the same key (an operator's override) must survive a replay.
    sqlx::query("UPDATE finding_review_decisions SET status = 'dismissed', reviewer = 'p_manual'")
        .execute(
            &mut *fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the manual decision");
    let replay = expect_ok(
        review
            .reanchor(&port, &caller, &request_scope, &document, &key, &target)
            .await,
        "the replay",
    );
    assert_eq!(replay.revision, first.revision);
    assert_eq!(replay.decision.status, DecisionStatus::Reanchored);
    let (status, reviewer): (String, String) =
        sqlx::query_as("SELECT status, reviewer FROM finding_review_decisions")
            .fetch_one(
                &mut *fixture
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("the decision row");
    assert_eq!(
        (status.as_str(), reviewer.as_str()),
        ("dismissed", "p_manual"),
        "the replay wrote no decision"
    );
}
