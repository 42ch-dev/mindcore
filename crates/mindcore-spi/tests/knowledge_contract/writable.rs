//! group: writable publication — root create, tombstone, related sets, the
//! revoked/expired recipes, and the lineage and atomicity preconditions.

use mindcore_spi::{
    CommitRef, DocumentHead, DocumentRef, DocumentStore, KnowledgeError, PublishOutcome,
    StageRequest, StagedCandidate, StagingCredential, UnpublishedReason,
};

use super::{
    assert_published, binding_record, doc, document, label, record, stage, version,
    CAPABILITY_ATOMIC, V1,
};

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

    // C1: the address is two free strings, so `("a/b", "c")` and `("a", "b/c")`
    // are distinct documents that both print as `a/b/c`. Keying a chain by the
    // joined spelling lets the second see the first's head: the create answers
    // `AlreadyExists`, the blob returns the first's bytes, and no update can
    // reach the second's own version. Both publish here.
    let left = DocumentRef {
        collection: "a/b".to_owned(),
        entry_id: "c".to_owned(),
    };
    let right = DocumentRef {
        collection: "a".to_owned(),
        entry_id: "b/c".to_owned(),
    };
    let left_v1 = stage(store, &attempt, &left, None, b"# Left\n").await;
    let right_v1 = stage(store, &attempt, &right, None, b"# Right\n").await;
    let shared = store
        .publish_batch(
            "op-identity",
            &attempt,
            &[left_v1.clone(), right_v1.clone()],
            None,
            false,
        )
        .await
        .expect("both addresses publish");
    assert_published(
        store,
        &shared,
        &[(&left_v1, b"# Left\n"), (&right_v1, b"# Right\n")],
    )
    .await;
    let left_v2 = stage(store, &attempt, &left, Some(1), b"# Left\n\nmore\n").await;
    store
        .publish(&attempt, &left_v2)
        .await
        .expect("update left");
    assert_eq!(
        store.blob(&version(&left, 2)).await.expect("left blob"),
        b"# Left\n\nmore\n".to_vec()
    );
    assert_eq!(
        store
            .head(&right)
            .await
            .expect("right head")
            .map(|head| head.version),
        Some(1),
        "the left update must not move the right chain"
    );
    assert_eq!(
        store.blob(&version(&right, 1)).await.expect("right blob"),
        b"# Right\n".to_vec()
    );
    let right_v2 = stage(store, &attempt, &right, Some(1), b"# Right\n\nmore\n").await;
    store
        .publish(&attempt, &right_v2)
        .await
        .expect("update right");
    assert_eq!(store.changes(&left).await.expect("left changes").len(), 2);
    assert_eq!(store.changes(&right).await.expect("right changes").len(), 2);

    // The strict duplicate-target set must also key by structured identity:
    // a joined key would see `("a","b/c")` and `("a/b","c")` as one target and
    // refuse a batch that names two genuinely distinct documents. Only a
    // provider that advertises atomicity can answer this at all.
    if store.capabilities().atomic_multi_publish {
        let left_again = stage(store, &attempt, &left, Some(2), b"# Left\n\nmore\n\nx\n").await;
        let right_again = stage(store, &attempt, &right, Some(2), b"# Right\n\nmore\n\nx\n").await;
        let strict = store
            .publish_batch(
                "op-identity-strict",
                &attempt,
                &[left_again.clone(), right_again.clone()],
                None,
                true,
            )
            .await
            .expect("two distinct addresses are not a duplicate target under strict atomicity");
        assert_published(
            store,
            &strict,
            &[
                (&left_again, b"# Left\n\nmore\n\nx\n"),
                (&right_again, b"# Right\n\nmore\n\nx\n"),
            ],
        )
        .await;
    }

    // A zero-byte candidate is the tombstone version.
    let stone = doc("stone");
    let stone_v1 = stage(store, &attempt, &stone, None, b"# Stone\n").await;
    store.publish(&attempt, &stone_v1).await.expect("publish");
    let stone_v2 = stage(store, &attempt, &stone, Some(1), b"").await;
    assert_eq!(
        store.publish(&attempt, &stone_v2).await.expect("publish"),
        version(&stone, 2)
    );
    assert_eq!(
        store.head(&stone).await.expect("head"),
        Some(DocumentHead {
            document: stone.clone(),
            version: 2,
            deleted: true,
        }),
        "a zero-byte candidate is the tombstone version"
    );
    assert_eq!(store.blob(&version(&stone, 2)).await, Ok(Vec::new()));
    let changes = store.changes(&stone).await.expect("changes");
    assert_eq!(
        changes
            .iter()
            .map(|entry| (entry.version, entry.deleted))
            .collect::<Vec<_>>(),
        vec![(1, false), (2, true)],
        "the tombstone is the last of two ordered entries"
    );

    // C4: `Some(n)` names an existing version, so an update fence on an absent
    // head is refused — including `Some(0)`. Only `None` creates. A provider
    // that compares `Some(0)` against the absent-head zero sentinel creates a
    // document from an update fence here.
    let absent = doc("absent-fence");
    assert_eq!(
        store
            .stage(StageRequest {
                document: &absent,
                path: "docs/absent-fence.md",
                bytes: b"# Absent\n",
                expected_base: Some(0),
                attempt: &attempt,
            })
            .await,
        Err(KnowledgeError::StaleBase {
            document: label(&absent),
            expected: 0,
            current: 0,
        })
    );
    assert_eq!(store.head(&absent).await.expect("head"), None);

    // C4, the tombstone half: `None` refuses reuse of the dead id, while
    // `Some(tombstone_version)` is an ordinary fence that permits the next
    // write. The tombstone is at version 2.
    assert_eq!(
        store
            .stage(StageRequest {
                document: &stone,
                path: "docs/stone.md",
                bytes: b"# Stone\n\nrevived\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await,
        Err(KnowledgeError::AlreadyExists("stone".to_owned()))
    );
    let revived = stage(store, &attempt, &stone, Some(2), b"# Stone\n\nrevived\n").await;
    assert_eq!(
        store
            .publish(&attempt, &revived)
            .await
            .expect("publish over the tombstone"),
        version(&stone, 3)
    );
    assert_eq!(
        store.head(&stone).await.expect("head"),
        Some(DocumentHead {
            document: stone.clone(),
            version: 3,
            deleted: false,
        })
    );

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
        .publish_batch(
            "op-partial",
            &attempt,
            &[first.clone(), second.clone()],
            None,
            false,
        )
        .await
        .expect("publish batch");
    assert!(!outcome.is_committed()); // AC5
                                      // Exact ordered outcomes: a provider that reports an extra, missing or
                                      // reordered entry — or the wrong document, version or commit — fails here.
    assert_eq!(
        outcome.outcomes,
        vec![
            PublishOutcome::Published {
                document: set.clone(),
                version: 2,
                commit: first.commit.clone(),
            },
            PublishOutcome::Unpublished {
                document: set.clone(),
                reason: UnpublishedReason::HeadMoved,
            },
        ],
        "one outcome per candidate, in input order"
    ); // AC5
    assert_eq!(
        store
            .head(&set)
            .await
            .expect("head")
            .map(|head| head.version),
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
            label(&candidate.document)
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
    let decided = store
        .publish_batch(
            "op-revoked",
            &retry,
            std::slice::from_ref(&retried),
            None,
            false,
        )
        .await
        .expect("decide");
    assert_published(store, &decided, &[(&retried, b"# Doomed\n")]).await; // AC15
                                                                           // `discard` is idempotent and keeps the revocation marker.
    store
        .discard(&revoked)
        .await
        .expect("discard is idempotent");
    assert_eq!(
        store
            .publish(
                &revoked,
                &StagedCandidate {
                    document: doomed.clone(),
                    commit: CommitRef("gone".to_owned()),
                    version: 2,
                    staging: StagingCredential("gone".to_owned()),
                }
            )
            .await,
        Err(KnowledgeError::AttemptRevoked)
    ); // AC6

    // AC7: a lineage record outlives the staging set it described.
    let lineage_attempt = store.begin_attempt().await.expect("attempt");
    let lineaged_doc = doc("lineage");
    let lineaged = stage(store, &lineage_attempt, &lineaged_doc, None, b"# Lineage\n").await;
    // The record names the document the attempt actually staged, so a provider
    // that deleted lineage only for discarded documents would be caught.
    let lineage_record = binding_record("op-lineage", &lineaged_doc);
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

    // A decided operation id may not acquire a lineage record afterwards. This
    // is the shared probe, so every provider (the external witness included)
    // must answer the same way; the reference unit test is not the only guard.
    let decided_doc = doc("decided-lineage");
    let decided_attempt = store.begin_attempt().await.expect("attempt");
    let decided_candidate = stage(store, &decided_attempt, &decided_doc, None, b"# D\n").await;
    store
        .publish_batch(
            "op-decided-lineage",
            &decided_attempt,
            std::slice::from_ref(&decided_candidate),
            None,
            false,
        )
        .await
        .expect("decide without lineage");
    assert_eq!(
        store.lineage("op-decided-lineage").await.expect("lineage"),
        None
    );
    let late = binding_record("op-decided-lineage", &decided_doc);
    assert_eq!(
        store.write_lineage(&late).await,
        Err(KnowledgeError::AlreadyExists(
            "op-decided-lineage".to_owned()
        )),
        "a decided operation id may not acquire a lineage record"
    );
    assert_eq!(
        store.lineage("op-decided-lineage").await.expect("lineage"),
        None,
        "the refused direct write persists nothing"
    ); // AC13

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
        .publish_batch(
            "op-pre",
            &pre_attempt,
            &[a.clone(), b.clone()],
            Some(&stored),
            false,
        )
        .await
        .expect("the refusal wrote no decision ref, so the retry decides");
    // The same-id retry must publish both documents, not merely answer `Ok`.
    assert_published(store, &decided, &[(&a, b"# Pre A\n"), (&b, b"# Pre B\n")]).await; // AC13

    // A record that does not exist yet is written *by the batch*: absent before
    // the decision, and exactly this record after it.
    let fresh_attempt = store.begin_attempt().await.expect("attempt");
    let fresh_a = stage(store, &fresh_attempt, &doc("fresh-a"), None, b"# Fresh A\n").await;
    let fresh_b = stage(store, &fresh_attempt, &doc("fresh-b"), None, b"# Fresh B\n").await;
    let fresh = binding_record("op-fresh", &pre_a);
    assert_eq!(store.lineage("op-fresh").await.expect("lineage"), None); // AC13
    let decided = store
        .publish_batch(
            "op-fresh",
            &fresh_attempt,
            &[fresh_a.clone(), fresh_b.clone()],
            Some(&fresh),
            false,
        )
        .await
        .expect("the batch decides");
    assert_published(
        store,
        &decided,
        &[(&fresh_a, b"# Fresh A\n"), (&fresh_b, b"# Fresh B\n")],
    )
    .await; // AC13
    assert_eq!(
        store.lineage("op-fresh").await.expect("lineage"),
        Some(fresh)
    ); // AC13

    // AC15: one staging credential publishes once, whatever the atomicity
    // demand, and the refusal leaves the credential intact.
    let dup_attempt = store.begin_attempt().await.expect("attempt");
    let duplicated = stage(
        store,
        &dup_attempt,
        &doc("duplicate"),
        None,
        b"# Duplicate\n",
    )
    .await;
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
    let decided = store
        .publish_batch(
            "op-duplicate",
            &dup_attempt,
            std::slice::from_ref(&duplicated),
            None,
            false,
        )
        .await
        .expect("the same operation id decides");
    assert_published(store, &decided, &[(&duplicated, b"# Duplicate\n")]).await; // AC15

    // AC14: a strict batch is refused before any write on a provider without
    // the capability; on one that has it, a moved parent is refused instead.
    if store.capabilities().atomic_multi_publish {
        // QC3-01: two DISTINCT current staging credentials for one target under
        // a strict request. Both credentials are live and both parents are
        // current, so every pre-decision check but the duplicate-target rule
        // passes. A provider that ignores `require_atomic` and takes the
        // non-strict path would publish the first and report the second
        // `HeadMoved`; the strict contract requires the refusal and no head move.
        let strict_target = doc("strict-target");
        let strict_target_attempt = store.begin_attempt().await.expect("attempt");
        let first = stage(
            store,
            &strict_target_attempt,
            &strict_target,
            None,
            b"# T\n",
        )
        .await;
        let second = stage(
            store,
            &strict_target_attempt,
            &strict_target,
            None,
            b"# T two\n",
        )
        .await;
        let strict_refused = store
            .publish_batch(
                "op-strict-target",
                &strict_target_attempt,
                &[first.clone(), second.clone()],
                None,
                true,
            )
            .await;
        assert!(
            matches!(
                &strict_refused,
                Err(KnowledgeError::InvalidDocument(detail))
                    if detail.starts_with("duplicate target:")
            ),
            "strict mode must refuse two current candidates of one target, got {strict_refused:?}"
        );
        assert_eq!(
            store.head(&strict_target).await.expect("head"),
            None,
            "the refused strict batch moves no head"
        );
        assert_eq!(
            store.lineage("op-strict-target").await.expect("lineage"),
            None,
            "the refused strict batch writes no lineage"
        );
        // The operation id stays usable, so the refusal is before the decision.
        let decided_strict = store
            .publish_batch(
                "op-strict-target",
                &strict_target_attempt,
                std::slice::from_ref(&first),
                None,
                true,
            )
            .await
            .expect("the same operation id decides after the refusal");
        assert_published(store, &decided_strict, &[(&first, b"# T\n")]).await;

        // AC15, strict mode: a repeated credential is refused whatever the
        // atomicity demand. The reference unit test covers both modes; this is
        // the shared probe, so a provider whose strict path skipped the check
        // would consume one credential twice and be caught here.
        let strict_dup = store.begin_attempt().await.expect("attempt");
        let repeated = stage(store, &strict_dup, &doc("strict-duplicate"), None, b"# D\n").await;
        assert_eq!(
            store
                .publish_batch(
                    "op-strict-duplicate",
                    &strict_dup,
                    &[repeated.clone(), repeated.clone()],
                    None,
                    true,
                )
                .await,
            Err(KnowledgeError::InvalidDocument(
                "duplicate staging credential".to_owned()
            ))
        ); // AC15
        assert_eq!(
            store.head(&doc("strict-duplicate")).await.expect("head"),
            None
        );

        // AC14: the valid target is *first* and the stale one second. A
        // provider that publishes in input order and only discovers the stale
        // parent when it reaches it leaves the valid head moved — all-or-none
        // forbids that, so both heads must be unchanged after the refusal.
        let atomic = doc("atomic");
        let valid = doc("atomic-valid");
        let blocked = store.begin_attempt().await.expect("attempt");
        let stale = stage(store, &blocked, &atomic, None, b"# Atomic\n").await;
        let valid_candidate = stage(store, &blocked, &valid, None, b"# Atomic valid\n").await;
        let mover = store.begin_attempt().await.expect("attempt");
        let moved = stage(store, &mover, &atomic, None, b"# Atomic\n\nother\n").await;
        store.publish(&mover, &moved).await.expect("publish");
        assert!(
            matches!(
                store
                    .publish_batch(
                        "op-atomic",
                        &blocked,
                        &[valid_candidate.clone(), stale],
                        None,
                        true
                    )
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
            Some(1),
            "the stale target moved nothing"
        ); // AC14
        assert_eq!(
            store.head(&valid).await.expect("head"),
            None,
            "the valid target before the stale one moved nothing either"
        ); // AC14
           // No decision ref was written: the same operation id still decides, and
           // the retry publishes both heads.
        let restaged = stage(store, &blocked, &atomic, Some(1), b"# Atomic\n\nthird\n").await;
        let both_a = stage(store, &blocked, &valid, None, b"# Atomic valid\n").await;
        let decided = store
            .publish_batch(
                "op-atomic",
                &blocked,
                &[restaged.clone(), both_a.clone()],
                None,
                true,
            )
            .await
            .expect("the same operation id decides");
        assert_published(
            store,
            &decided,
            &[
                (&restaged, b"# Atomic\n\nthird\n"),
                (&both_a, b"# Atomic valid\n"),
            ],
        )
        .await; // AC14 AC15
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
                                                                    // Nothing was written: the credential and the operation id survive, and
                                                                    // the non-strict retry really publishes the candidate.
        let decided = store
            .publish_batch(
                "op-atomic",
                &strict_attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("the same operation id decides");
        assert_published(store, &decided, &[(&candidate, b"# Atomic\n")]).await;
        // AC14 AC15
    }

    // I-000192 residual (2), through the *shared* helper: publish a tombstone through
    // `publish_batch` so `assert_published` itself sees an empty candidate. The helper's
    // persisted-entry assertion then requires `entry.deleted == true` and the staged commit, so a
    // witness that hardcodes `deleted: false` — or that mints a fresh tombstone commit — fails
    // here rather than only in the Git-only history test.
    let buried = doc("buried");
    let burial_attempt = store.begin_attempt().await.expect("attempt");
    let alive = stage(store, &burial_attempt, &buried, None, b"# Buried\n").await;
    let decided = store
        .publish_batch(
            "op-burial",
            &burial_attempt,
            std::slice::from_ref(&alive),
            None,
            false,
        )
        .await
        .expect("publish the live version");
    assert_published(store, &decided, &[(&alive, b"# Buried\n")]).await;

    let tombstone = stage(store, &burial_attempt, &buried, Some(1), b"").await;
    let decided = store
        .publish_batch(
            "op-burial-2",
            &burial_attempt,
            std::slice::from_ref(&tombstone),
            None,
            false,
        )
        .await
        .expect("publish the tombstone");
    assert_published(store, &decided, &[(&tombstone, b"")]).await;

    // I-000192 residual (3): a diff over a tombstone target, and a heading delta that is not in
    // lexical order. A provider that compared section *sets*, or that sorted them, would report
    // a different delta or a different order here; one that returned an empty diff for a
    // tombstone would fail the deleted flag and the removals.
    //
    // The live delta is deliberately more than one heading each way, and neither the additions
    // nor the removals are in lexical or address order, so ordering by document order is the
    // only way to reproduce them. `Delta` is retained in both versions, so it appears in neither
    // list.
    let history = doc("history");
    let v1_bytes = b"# History\n\n## Zulu\n\nz\n\n## Delta\n\nd\n\n## Alpha\n\na\n";
    let v2_bytes = b"# History\n\n## Yankee\n\ny\n\n## Delta\n\nd\n\n## Beta\n\nb\n";
    let v1 = stage(store, &attempt, &history, None, v1_bytes).await;
    store.publish(&attempt, &v1).await.expect("publish v1");
    let v2 = stage(store, &attempt, &history, Some(1), v2_bytes).await;
    store.publish(&attempt, &v2).await.expect("publish v2");
    let delta = store
        .diff(&version(&history, 1), &version(&history, 2))
        .await
        .expect("diff");
    assert_eq!(
        delta.added_sections,
        vec!["Yankee".to_owned(), "Beta".to_owned()],
        "additions are in the target document's order: Yankee precedes Beta there, and neither \
         lexical nor address order reproduces it"
    );
    assert_eq!(
        delta.removed_sections,
        vec!["Zulu".to_owned(), "Alpha".to_owned()],
        "removals are in the source document's order: Zulu precedes Alpha there"
    );
    assert!(
        !delta.added_sections.contains(&"Delta".to_owned())
            && !delta.removed_sections.contains(&"Delta".to_owned()),
        "the retained heading appears in neither list"
    );
    assert!(!delta.deleted);

    // The reverse direction: v2 -> v1 is a legal diff with the endpoints swapped, not a
    // newest-first refusal. The additions are what v1 has and v2 lacks, in v1's order.
    let backward = store
        .diff(&version(&history, 2), &version(&history, 1))
        .await
        .expect("diff backwards");
    assert_eq!(
        backward.from,
        version(&history, 2),
        "the endpoints are echoed in caller order"
    );
    assert_eq!(backward.to, version(&history, 1));
    assert_eq!(
        backward.added_sections,
        vec!["Zulu".to_owned(), "Alpha".to_owned()],
        "going backwards, what v1 has and v2 lacks arrives in v1's order"
    );
    assert_eq!(
        backward.removed_sections,
        vec!["Yankee".to_owned(), "Beta".to_owned()]
    );
    assert!(!backward.deleted);

    // The tombstone target removes every remaining section, in the source document's order,
    // and reports the deleted flag.
    let stone = stage(store, &attempt, &history, Some(2), b"").await;
    store
        .publish(&attempt, &stone)
        .await
        .expect("publish tombstone");
    let gone = store
        .diff(&version(&history, 2), &version(&history, 3))
        .await
        .expect("diff");
    assert!(gone.deleted, "a tombstone target reports the deleted flag");
    assert_eq!(
        gone.removed_sections,
        vec![
            "History".to_owned(),
            "Yankee".to_owned(),
            "Delta".to_owned(),
            "Beta".to_owned()
        ],
        "every section leaves, in document order"
    );
    assert!(gone.added_sections.is_empty());
    assert_eq!(store.blob(&version(&history, 3)).await, Ok(Vec::new()));

    // And the reverse of the tombstone: a live target against a tombstone source adds every
    // heading, in the target's order, and is not deleted.
    let revived = store
        .diff(&version(&history, 3), &version(&history, 2))
        .await
        .expect("diff from a tombstone");
    assert!(!revived.deleted, "the target is live");
    assert_eq!(
        revived.added_sections,
        vec![
            "History".to_owned(),
            "Yankee".to_owned(),
            "Delta".to_owned(),
            "Beta".to_owned()
        ],
        "the tombstone source contributes no sections, so every target heading is an addition"
    );
    assert!(revived.removed_sections.is_empty());
}

/// QC1-06: the heading-scanner parity matrix.
///
/// The Git provider and the memory provider each carry their own ATX/fence scanner — the
/// disposition chose independent implementations. Independence is only defensible if both answer
/// the same way on the same inputs, so this runs the identical matrix through both via `diff` and
/// compares the section deltas. Closure, unclosed fences, separators and heading levels are covered
/// equally, and every case is a document pair so the delta names the sections the scanner saw.
pub(super) async fn heading_scanner_parity_group(
    git: &dyn DocumentStore,
    memory: &dyn DocumentStore,
) {
    // Every case is (from, to, expected added, expected removed).
    /// One parity case: the two document bodies and the sections the delta must report.
    type ParityCase = (
        &'static [u8],
        &'static [u8],
        Vec<&'static str>,
        Vec<&'static str>,
    );

    let cases: Vec<ParityCase> = vec![
        // Plain headings, and a level-7 line that is not a heading at all.
        (
            b"# A\n",
            b"# A\n\n####### Not a heading\n\n## B\n",
            vec!["B"],
            vec![],
        ),
        // A closing fence with trailing whitespace closes: `## After` follows the closer, so a
        // scanner that rejected the whitespace would swallow it and report no addition at all.
        (
            b"# A\n\n```\n# hidden\n```   \n\n## After\n",
            b"~~~\n# hidden\n~~~\n\n## Tilde\n",
            vec!["Tilde"],
            vec!["A", "After"],
        ),
        // A longer run closes a shorter opener, and a *shorter* run inside does not close it: the
        // heading between them must be swallowed, and the one after the real closer must not.
        //
        // The matching closer is **five** backticks against a four-backtick opener, so `run >=
        // opener` and `run == opener` disagree observably: an `==` comparison would not close the
        // block, `## Survives` would be swallowed, and the delta would lose it.
        (
            b"````\n```\n## swallowed\n`````\n\n## Survives\n",
            b"```\n~~~~\n## swallowed\n```\n\n## AlsoSurvives\n",
            vec!["AlsoSurvives"],
            vec!["Survives"],
        ),
        // An unclosed fence swallows everything after it — no later heading is a section.
        (
            b"# A\n\n## B\n",
            b"# A\n\n```\n## swallowed\n",
            vec![],
            vec!["B"],
        ),
        // Separators: space, tab and the line break itself all count; a non-space does not. A bare
        // `#` is a heading with an empty text, which both scanners report.
        (
            b"# A\n",
            b"# A\n#\tTabbed\n#\n#Packed\n## B\n",
            vec!["Tabbed", "", "B"],
            vec![],
        ),
        // Every level 1..=6 is a section; 7 is not.
        (
            b"# A\n",
            b"# A\n## One\n### Two\n#### Three\n##### Four\n###### Five\n##### Six\n####### Seven\n",
            vec!["One", "Two", "Three", "Four", "Five", "Six"],
            vec![],
        ),
    ];

    for (index, (from, to, added, removed)) in cases.into_iter().enumerate() {
        let mut deltas = Vec::new();
        for (label, store) in [("git", git), ("memory", memory)] {
            let attempt = store.begin_attempt().await.expect("attempt");
            let document = super::DocumentRef {
                collection: "mind:parity".to_owned(),
                entry_id: format!("scanner-{index}-{label}"),
            };
            let first = super::stage(store, &attempt, &document, None, from).await;
            store.publish(&attempt, &first).await.expect("publish from");
            let second = super::stage(store, &attempt, &document, Some(1), to).await;
            store.publish(&attempt, &second).await.expect("publish to");
            let delta = store
                .diff(&super::version(&document, 1), &super::version(&document, 2))
                .await
                .expect("diff");
            deltas.push((label, delta.added_sections, delta.removed_sections));
        }
        assert_eq!(
            deltas[0].1, deltas[1].1,
            "case {index}: the two scanners disagree on added sections"
        );
        assert_eq!(
            deltas[0].2, deltas[1].2,
            "case {index}: the two scanners disagree on removed sections"
        );
        assert_eq!(
            deltas[0].1,
            added.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            "case {index}: added sections"
        );
        assert_eq!(
            deltas[0].2,
            removed.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            "case {index}: removed sections"
        );
    }
}
