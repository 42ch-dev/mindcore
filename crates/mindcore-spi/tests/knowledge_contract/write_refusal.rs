//! group: write refusal — a provider that cannot publish, and the stale fence
//! on one that can.

use super::{
    doc, document, refusal, version, StagedCandidate, CAPABILITY_PUBLISH, SEEDED_HEAD, V1, V2,
};
use mindcore_spi::{
    AttemptCredential, CommitRef, DocumentHead, DocumentStore, KnowledgeError, LineageRecord,
    StageRequest, StagingCredential, StoreCapabilities,
};

/// AC9: the write face of a provider that cannot publish.
///
/// Every one of the six write methods answers the same variant and the same
/// capability name; a provider that refuses only where the group's probe
/// happens to look is not a read-only provider. Called directly by the
/// read-only call site so the refusal is asserted, not inferred from a probe.
pub(super) async fn assert_write_face_refused(store: &dyn DocumentStore) {
    let document = document();

    assert_eq!(
        store.capabilities(),
        StoreCapabilities {
            atomic_multi_publish: false
        }
    ); // AC9
    assert_eq!(store.begin_attempt().await, Err(refusal())); // AC9

    // The credential is a caller-held token: a refusing provider never consults
    // it, so a plain value stands in for one it will never issue.
    let attempt = AttemptCredential("refused-attempt".to_owned());
    let candidate = StagedCandidate {
        document: document.clone(),
        commit: CommitRef("refused-commit".to_owned()),
        version: 3,
        staging: StagingCredential("refused-staging".to_owned()),
    };
    assert_eq!(
        store
            .stage(StageRequest {
                document: &document,
                path: "docs/alpha.md",
                bytes: V2,
                expected_base: Some(2),
                attempt: &attempt,
            })
            .await,
        Err(refusal())
    ); // AC9
    assert_eq!(store.publish(&attempt, &candidate).await, Err(refusal())); // AC9
    assert_eq!(
        store
            .publish_batch("op-refused", &attempt, &[candidate], None, false)
            .await,
        Err(refusal())
    ); // AC9
    assert_eq!(store.discard(&attempt).await, Err(refusal())); // AC9
    assert_eq!(
        store
            .write_lineage(&LineageRecord {
                operation_id: "op-refused".to_owned(),
                bindings: Vec::new(),
            })
            .await,
        Err(refusal())
    ); // AC9
}

/// Probe the store once; the two branches are mutually exclusive.
///
/// A provider that cannot publish refuses all six write methods with the same
/// variant and the same capability name; a provider that can publish answers
/// the stale fence and the absent id instead.
pub(super) async fn write_refusal_group(store: &dyn DocumentStore) {
    let document = document();
    let probe = store.begin_attempt().await;

    let attempt = match probe {
        Err(KnowledgeError::CapabilityUnavailable(capability)) => {
            assert_eq!(capability, CAPABILITY_PUBLISH);
            assert_write_face_refused(store).await;
            // AC9: the six reads still answer — only the write face is refused.
            assert_eq!(
                store.head(&document).await.expect("head"),
                Some(DocumentHead {
                    document: document.clone(),
                    version: SEEDED_HEAD,
                    deleted: false,
                })
            );
            assert_eq!(store.blob(&version(&document, 1)).await, Ok(V1.to_vec()));
            return;
        }
        Ok(attempt) => attempt,
        Err(other) => panic!("begin_attempt answered {other:?}"),
    };

    // AC4: the writable branch — the stale fence and the absent id.
    let stale = store
        .stage(StageRequest {
            document: &document,
            path: "docs/alpha.md",
            bytes: V1,
            expected_base: Some(99),
            attempt: &attempt,
        })
        .await;
    assert!(
        matches!(
            stale,
            Err(KnowledgeError::StaleBase {
                expected: 99,
                current: SEEDED_HEAD,
                ..
            })
        ),
        "expected a stale fence, got {stale:?}"
    ); // AC4
    assert!(matches!(
        store.blob(&version(&document, 7)).await,
        Err(KnowledgeError::NotFound(_))
    )); // AC4
    let unknown = doc("never-created");
    assert!(matches!(
        store.blob(&version(&unknown, 1)).await,
        Err(KnowledgeError::NotFound(_))
    )); // AC4

    // The probe is released as soon as it is done with.
    store.discard(&attempt).await.expect("release the probe");
}
