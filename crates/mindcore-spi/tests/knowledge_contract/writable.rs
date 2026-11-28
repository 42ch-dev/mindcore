//! group: writable publication — root create, tombstone, related sets, the
//! revoked/expired recipes, and the lineage and atomicity preconditions.

use mindcore_spi::{
    CommitRef, DocumentRef, DocumentStore, KnowledgeError, LineageBinding, LineageRecord,
    PublishOutcome, StageRequest, StagedCandidate, StagingCredential, UnpublishedReason,
};

use super::{doc, document, key, record, stage, version, CAPABILITY_ATOMIC, V1};

/// A record naming one document, so a record that conflicts with
/// [`super::record`] under the same operation id can be built.
fn binding_record(operation_id: &str, document: &DocumentRef) -> LineageRecord {
    LineageRecord {
        operation_id: operation_id.to_owned(),
        bindings: vec![LineageBinding {
            document: document.clone(),
            from_section: "Alpha".to_owned(),
            to_section: "Gamma".to_owned(),
        }],
    }
}

/// Every publication obligation: root create, tombstone, related sets, the
/// revoked/expired recipes, and the lineage and atomicity preconditions.
pub(super) async fn writable_publication_group(store: &dyn DocumentStore) {
    let attempt = store.begin_attempt().await.expect("attempt");

    // A root create targets an absent head; ids are never reused.
    let root = doc("root");
    assert_eq!(store.head(&root).await.expect("head"), None);
    let created = stage(store, &attempt, &root, None, b"# Root\n\nbody\n").await;
    assert_eq!(created.version, 1);
    assert_eq!(
        store.publish(&attempt, &created).await.expect("publish"),
        version(&root, 1)
    );
    assert_eq!(
        store.blob(&version(&root, 1)).await.expect("blob"),
        b"# Root\n\nbody\n".to_vec()
    );
    assert_eq!(
        store
            .stage(StageRequest {
                document: &root,
                path: "docs/root.md",
                bytes: b"# Root\n\nbody\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await,
        Err(KnowledgeError::AlreadyExists("root".to_owned()))
    );

    // A zero-byte candidate is the tombstone version.
    let stone = doc("stone");
    let stone_v1 = stage(store, &attempt, &stone, None, b"# Stone\n").await;
    store.publish(&attempt, &stone_v1).await.expect("publish");
    let stone_v2 = stage(store, &attempt, &stone, Some(1), b"").await;
    store.publish(&attempt, &stone_v2).await.expect("publish");
    let head = store.head(&stone).await.expect("head").expect("head");
    assert_eq!(head.version, 2);
    assert!(head.deleted);
    assert_eq!(store.blob(&version(&stone, 2)).await, Ok(Vec::new()));
    let changes = store.changes(&stone).await.expect("changes");
    assert!(changes[1].deleted && !changes[0].deleted);

    // AC5: two distinct stagings of one document under a non-strict batch. The
    // first publishes, the second answers `HeadMoved`; the set is not committed
    // and the document stops at the new version.
    let set = doc("set");
    let set_v1 = stage(store, &attempt, &set, None, b"# Set\n").await;
    store.publish(&attempt, &set_v1).await.expect("publish");
    let first = stage(store, &attempt, &set, Some(1), b"# Set\n\nfirst\n").await;
    let second = stage(store, &attempt, &set, Some(1), b"# Set\n\nsecond\n").await;
    assert_ne!(first.staging, second.staging);
    // AC12: staged by the deciding attempt *before* the decision and named by
    // no batch, so it is the control for what the decision retains.
    let spare = doc("spare");
    let spare_candidate = stage(store, &attempt, &spare, None, b"# Spare\n").await;
    let outcome = store
        .publish_batch("op-partial", &attempt, &[first.clone(), second.clone()], None, false)
        .await
        .expect("publish batch");
    assert!(!outcome.is_committed()); // AC5
    assert!(
        matches!(outcome.outcomes[0], PublishOutcome::Published { version: 2, .. }),
        "first target publishes: {:?}",
        outcome.outcomes[0]
    ); // AC5
    assert!(
        matches!(
            outcome.outcomes[1],
            PublishOutcome::Unpublished {
                reason: UnpublishedReason::HeadMoved,
                ..
            }
        ),
        "second target loses the fence: {:?}",
        outcome.outcomes[1]
    ); // AC5
    assert_eq!(
        store.head(&set).await.expect("head").map(|head| head.version),
        Some(2)
    ); // AC5
    assert_eq!(
        store.blob(&version(&set, 2)).await.expect("blob"),
        b"# Set\n\nfirst\n".to_vec()
    ); // AC5

    // AC12: a decided batch refuses `discard` and keeps every credential, so a
    // spent parent answers `StaleBase` — never `StagingExpired`.
    assert_eq!(
        store.discard(&attempt).await,
        Err(KnowledgeError::InvalidDocument(
            "attempt decided a batch".to_owned()
        ))
    ); // AC12
    // The strong form — an `Unpublished` target of a decided batch whose parent
    // is still current, so its retained credential publishes `Ok` — cannot be
    // built in S1. The batch's parent pre-check refuses an already-stale
    // candidate before the decision point, and one mutex admits no interleaving
    // between that pre-check and the per-target compare-and-swap, so the only
    // way into the `Unpublished` loop is an earlier candidate of the same batch
    // moving that head. Every batch-reported `Unpublished` therefore names a
    // parent the batch itself moved. What is asserted instead is the honest
    // weaker property: those credentials still resolve — never `StagingExpired`,
    // never `AttemptRevoked` — and are refused for that parent reason only.
    for candidate in [&first, &second] {
        assert!(
            matches!(
                store.publish(&attempt, candidate).await,
                Err(KnowledgeError::StaleBase {
                    expected: 1,
                    current: 2,
                    ..
                })
            ),
            "credential of {} is retained past the decision and resolves",
            key(&candidate.document)
        ); // AC12
    }
    // AC12, the reachable strong half: a credential the decision held but did
    // not include is untouched, so publishing it answers `Ok`. A provider that
    // expired the attempt's staging set at the decision point fails here.
    assert_eq!(
        store
            .publish(&attempt, &spare_candidate)
            .await
            .expect("a decided batch does not expire credentials it holds"),
        version(&spare, 1)
    ); // AC12

    // AC12: the decision ref survives too, so the operation id cannot decide twice.
    let late = store.begin_attempt().await.expect("attempt");
    let restaged = stage(store, &late, &set, Some(2), b"# Set\n\nthird\n").await;
    assert_eq!(
        store
            .publish_batch("op-partial", &late, &[restaged], None, false)
            .await,
        Err(KnowledgeError::AlreadyExists("op-partial".to_owned()))
    ); // AC12
    store.discard(&late).await.expect("discard");

    // AC6 recipe 2, AC15: a consumed credential answers `StagingExpired`, and
    // the expired check runs before the fence check.
    let escaped = doc("escaped");
    let escaped_v1 = stage(store, &attempt, &escaped, None, b"# Escaped\n").await;
    store.publish(&attempt, &escaped_v1).await.expect("publish");
    let spent = stage(store, &attempt, &escaped, Some(1), b"# Escaped\n\nnext\n").await;
    store.publish(&attempt, &spent).await.expect("publish");
    assert_eq!(
        store.publish(&attempt, &spent).await,
        Err(KnowledgeError::StagingExpired)
    ); // AC6 AC15

    // AC6 recipe 1, AC15: revoked wins over expired, and revoked is checked
    // before the fence, so even a stale `expected_base` answers `AttemptRevoked`.
    let revoked = store.begin_attempt().await.expect("attempt");
    let doomed = doc("doomed");
    let doomed_candidate = stage(store, &revoked, &doomed, None, b"# Doomed\n").await;
    store.discard(&revoked).await.expect("discard");
    assert_eq!(
        store.publish(&revoked, &doomed_candidate).await,
        Err(KnowledgeError::AttemptRevoked)
    ); // AC6
    assert_eq!(
        store
            .stage(StageRequest {
                document: &document(),
                path: "docs/alpha.md",
                bytes: V1,
                expected_base: Some(99),
                attempt: &revoked,
            })
            .await,
        Err(KnowledgeError::AttemptRevoked)
    ); // AC6 AC15
    assert_eq!(
        store
            .publish_batch("op-revoked", &revoked, &[doomed_candidate], None, false)
            .await,
        Err(KnowledgeError::AttemptRevoked)
    ); // AC6
    // A pre-decision refusal writes nothing: the head is still absent, and the
    // same operation id is still decidable by a live attempt.
    assert_eq!(store.head(&doomed).await.expect("head"), None); // AC15
    let retry = store.begin_attempt().await.expect("attempt");
    let retried = stage(store, &retry, &doomed, None, b"# Doomed\n").await;
    assert!(store
        .publish_batch("op-revoked", &retry, &[retried], None, false)
        .await
        .expect("decide")
        .is_committed()); // AC15
    // `discard` is idempotent and keeps the revocation marker.
    store.discard(&revoked).await.expect("discard is idempotent");
    assert_eq!(
        store.publish(&revoked, &StagedCandidate {
            document: doomed.clone(),
            commit: CommitRef("gone".to_owned()),
            version: 2,
            staging: StagingCredential("gone".to_owned()),
        }).await,
        Err(KnowledgeError::AttemptRevoked)
    ); // AC6

    // AC7: a lineage record outlives the staging set it described.
    let lineage_attempt = store.begin_attempt().await.expect("attempt");
    let lineaged = stage(store, &lineage_attempt, &doc("lineage"), None, b"# Lineage\n").await;
    let lineage_record = record("op-lineage");
    store
        .write_lineage(&lineage_record)
        .await
        .expect("write_lineage");
    store
        .discard(&lineage_attempt)
        .await
        .expect("discard the staging set");
    assert_eq!(
        store.lineage("op-lineage").await.expect("lineage"),
        Some(lineage_record)
    ); // AC7
    assert_eq!(store.lineage("op-unknown").await.expect("lineage"), None);
    // The staging set it described is gone with the attempt.
    assert_eq!(
        store.publish(&lineage_attempt, &lineaged).await,
        Err(KnowledgeError::AttemptRevoked)
    ); // AC7

    // AC13: the lineage write precedes the batch decision ref.
    let pre_a = doc("pre-a");
    let pre_b = doc("pre-b");
    let pre_attempt = store.begin_attempt().await.expect("attempt");
    let a = stage(store, &pre_attempt, &pre_a, None, b"# Pre A\n").await;
    let b = stage(store, &pre_attempt, &pre_b, None, b"# Pre B\n").await;

    // A batch handed a record that conflicts with one already stored is
    // refused, and it wrote no decision ref: the retry under the same
    // operation id, with the record that is stored, still decides. A provider
    // that wrote the ref first would answer `AlreadyExists` on the retry.
    let stored = record("op-pre");
    store.write_lineage(&stored).await.expect("write_lineage");
    let conflicting = binding_record("op-pre", &pre_a);
    assert_eq!(
        store
            .publish_batch(
                "op-pre",
                &pre_attempt,
                &[a.clone(), b.clone()],
                Some(&conflicting),
                false,
            )
            .await,
        Err(KnowledgeError::AlreadyExists("op-pre".to_owned()))
    ); // AC13
    assert_eq!(store.head(&pre_a).await.expect("head"), None); // AC13
    assert_eq!(store.head(&pre_b).await.expect("head"), None); // AC13
    assert_eq!(
        store.lineage("op-pre").await.expect("lineage"),
        Some(stored.clone())
    ); // AC13
    let decided = store
        .publish_batch("op-pre", &pre_attempt, &[a, b], Some(&stored), false)
        .await
        .expect("the refusal wrote no decision ref, so the retry decides");
    assert!(decided.is_committed()); // AC13

    // A record that does not exist yet is written *by the batch*: absent before
    // the decision, and exactly this record after it.
    let fresh_attempt = store.begin_attempt().await.expect("attempt");
    let fresh_a = stage(store, &fresh_attempt, &doc("fresh-a"), None, b"# Fresh A\n").await;
    let fresh_b = stage(store, &fresh_attempt, &doc("fresh-b"), None, b"# Fresh B\n").await;
    let fresh = binding_record("op-fresh", &pre_a);
    assert_eq!(store.lineage("op-fresh").await.expect("lineage"), None); // AC13
    assert!(store
        .publish_batch(
            "op-fresh",
            &fresh_attempt,
            &[fresh_a, fresh_b],
            Some(&fresh),
            false,
        )
        .await
        .expect("the batch decides")
        .is_committed()); // AC13
    assert_eq!(
        store.lineage("op-fresh").await.expect("lineage"),
        Some(fresh)
    ); // AC13

    // AC15: one staging credential publishes once, whatever the atomicity
    // demand, and the refusal leaves the credential intact.
    let dup_attempt = store.begin_attempt().await.expect("attempt");
    let duplicated = stage(store, &dup_attempt, &doc("duplicate"), None, b"# Duplicate\n").await;
    assert_eq!(
        store
            .publish_batch(
                "op-duplicate",
                &dup_attempt,
                &[duplicated.clone(), duplicated.clone()],
                None,
                false,
            )
            .await,
        Err(KnowledgeError::InvalidDocument(
            "duplicate staging credential".to_owned()
        ))
    ); // AC15
    assert!(store
        .publish_batch("op-duplicate", &dup_attempt, &[duplicated], None, false)
        .await
        .expect("the same operation id decides")
        .is_committed()); // AC15

    // AC14: a strict batch is refused before any write on a provider without
    // the capability; on one that has it, a moved parent is refused instead.
    if store.capabilities().atomic_multi_publish {
        let atomic = doc("atomic");
        let blocked = store.begin_attempt().await.expect("attempt");
        let stale = stage(store, &blocked, &atomic, None, b"# Atomic\n").await;
        let mover = store.begin_attempt().await.expect("attempt");
        let moved = stage(store, &mover, &atomic, None, b"# Atomic\n\nother\n").await;
        store.publish(&mover, &moved).await.expect("publish");
        assert!(
            matches!(
                store
                    .publish_batch("op-atomic", &blocked, &[stale], None, true)
                    .await,
                Err(KnowledgeError::StaleBase {
                    expected: 0,
                    current: 1,
                    ..
                })
            ),
            "a strict batch refuses a moved parent before the decision point"
        ); // AC14
        assert_eq!(
            store.head(&atomic).await.expect("head").map(|h| h.version),
            Some(1)
        ); // AC14
        // No decision ref was written: the same operation id still decides.
        let restaged = stage(store, &blocked, &atomic, Some(1), b"# Atomic\n\nthird\n").await;
        assert!(store
            .publish_batch("op-atomic", &blocked, &[restaged], None, true)
            .await
            .expect("the same operation id decides")
            .is_committed()); // AC14 AC15
    } else {
        let atomic = doc("atomic");
        let strict_attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage(store, &strict_attempt, &atomic, None, b"# Atomic\n").await;
        // AC14: the refusal precedes every write, the lineage record included.
        // The record is absent before the call and must still be absent after
        // it; a provider that stored the caller's lineage before checking the
        // capability fails here.
        let refused_lineage = binding_record("op-atomic", &atomic);
        assert_eq!(store.lineage("op-atomic").await.expect("lineage"), None); // AC14
        assert_eq!(
            store
                .publish_batch(
                    "op-atomic",
                    &strict_attempt,
                    std::slice::from_ref(&candidate),
                    Some(&refused_lineage),
                    true
                )
                .await,
            Err(KnowledgeError::CapabilityUnavailable(CAPABILITY_ATOMIC))
        ); // AC14
        assert_eq!(store.lineage("op-atomic").await.expect("lineage"), None); // AC14
        assert_eq!(store.head(&atomic).await.expect("head"), None); // AC14
        // Nothing was written: the credential and the operation id survive.
        assert!(store
            .publish_batch("op-atomic", &strict_attempt, &[candidate], None, false)
            .await
            .expect("the same operation id decides")
            .is_committed()); // AC14 AC15
    }
}
