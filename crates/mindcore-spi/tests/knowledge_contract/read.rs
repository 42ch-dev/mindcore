//! group: read — current view, versioned blob, changes, log, diff, binding surface.

use mindcore_spi::{
    CurrentView, DocumentHead, DocumentStore, DocumentVersion, KnowledgeError, ReadBinding,
    SectionHandle,
};

use super::{
    document, scope, seeded_record, version, SEEDED_OPERATION, V1, V2, V2_BETA, V2_BETA_OFFSET, V3,
};

/// Current view, versioned blob, changes, log, diff, and the binding surface.
///
/// The fixture ([`document`] at three versions plus one lineage record) is
/// seeded before the group runs, so the group performs no write: a read-only
/// provider runs it unchanged.
pub(super) async fn read_group(store: &dyn DocumentStore, reader: &dyn ReadBinding) {
    let document = document();
    let scope = scope();
    let v1 = version(&document, 1);
    let v2 = version(&document, 2);
    let v3 = version(&document, 3);

    // AC4: every store read answers from the version chain.
    assert_eq!(
        store.head(&document).await.expect("head"),
        Some(DocumentHead {
            document: document.clone(),
            version: 3,
            deleted: false,
        })
    );
    assert_eq!(store.blob(&v1).await.expect("blob v1"), V1.to_vec());
    assert_eq!(store.blob(&v2).await.expect("blob v2"), V2.to_vec());
    assert_eq!(store.blob(&v3).await.expect("blob v3"), V3.to_vec());

    // Exact ordered history: a reversed chain, a duplicated entry or a wrong
    // tombstone flag fails here. A `2..=2` log that returned the first entry
    // would also fail the commit comparison below.
    let changes = store.changes(&document).await.expect("changes");
    assert_eq!(
        changes
            .iter()
            .map(|entry| entry.version)
            .collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert!(changes.iter().all(|entry| !entry.deleted));
    assert_ne!(changes[0].commit, changes[1].commit);
    assert_ne!(changes[1].commit, changes[2].commit);

    assert_eq!(store.log(&v1, &v3).await.expect("log"), changes.clone());
    assert_eq!(
        store.log(&v2, &v3).await.expect("log tail"),
        changes[1..].to_vec()
    );
    assert_eq!(
        store.log(&v3, &v3).await.expect("log to head"),
        vec![changes[2].clone()]
    );
    // A single-version range answers that version only — not the chain's head.
    assert_eq!(
        store.log(&v1, &v1).await.expect("log one"),
        vec![changes[0].clone()]
    );
    // A newest-first range is refused, not answered as an empty history.
    assert_eq!(
        store.log(&v3, &v1).await,
        Err(KnowledgeError::InvalidDocument(
            "log range is newest-first".to_owned()
        ))
    );

    // Diff endpoints are echoed, not inferred, and the section delta is exact:
    // `Beta` left, `Gamma` arrived, and the fenced `# Decoy` is no section.
    let diff = store.diff(&v2, &v3).await.expect("diff");
    assert_eq!(diff.from, v2);
    assert_eq!(diff.to, v3);
    assert!(!diff.deleted);
    assert_eq!(diff.added_sections, vec!["Gamma".to_owned()]);
    assert_eq!(diff.removed_sections, vec!["Beta".to_owned()]);
    let forward = store.diff(&v1, &v2).await.expect("diff forward");
    assert_eq!(forward.added_sections, vec!["Beta".to_owned()]);
    assert!(forward.removed_sections.is_empty());

    // AC8: a current view is pinned to the head, and a view pinned to the
    // version the head moved past answers `ViewStale`.
    let view = reader.ensure_view(&scope, &v3).await.expect("view");
    assert_eq!(
        reader.ensure_view(&scope, &v2).await,
        Err(KnowledgeError::ViewStale)
    );
    let ahead = DocumentVersion {
        document: v3.document.clone(),
        version: 4,
    };
    assert!(matches!(
        reader.ensure_view(&scope, &ahead).await,
        Err(KnowledgeError::NotFound(_))
    ));
    assert_eq!(view.head, 3);
    assert_eq!(view.document, document);
    assert_eq!(reader.revalidate(&view).await, Ok(()));
    let superseded = CurrentView { head: 1, ..view };
    assert_eq!(
        reader.revalidate(&superseded).await,
        Err(KnowledgeError::ViewStale)
    );

    // AC8: hydration names a version *and a section*, so the non-first span of
    // a two-section version returns only those bytes. A provider that returned
    // the whole pinned blob, or ignored the section id, fails here.
    let alpha = SectionHandle {
        document: document.clone(),
        version: 2,
        section: "Alpha".to_owned(),
        span: 0..V2_BETA_OFFSET,
        span_digest: blake3::hash(&V2[..V2_BETA_OFFSET]).to_hex()[..32].to_owned(),
    };
    let hydrated = reader
        .hydrate(&scope, &alpha)
        .await
        .expect("hydrate never answers ViewStale");
    assert_eq!(hydrated.bytes, V2[..V2_BETA_OFFSET].to_vec());
    assert_eq!(hydrated.handle, alpha);

    let beta = SectionHandle {
        document: document.clone(),
        version: 2,
        section: "Beta".to_owned(),
        span: V2_BETA_OFFSET..V2.len(),
        span_digest: blake3::hash(V2_BETA).to_hex()[..32].to_owned(),
    };
    let hydrated = reader
        .hydrate(&scope, &beta)
        .await
        .expect("the non-first span hydrates");
    assert_eq!(hydrated.bytes, V2_BETA.to_vec());
    assert_eq!(hydrated.handle, beta);
    let mut tampered = beta.clone();
    tampered.span.start -= 1;
    assert!(matches!(
        reader.hydrate(&scope, &tampered).await,
        Err(KnowledgeError::NotFound(_))
    ));
    let mut tampered = beta.clone();
    tampered.span_digest = "0".repeat(32);
    assert!(matches!(
        reader.hydrate(&scope, &tampered).await,
        Err(KnowledgeError::NotFound(_))
    ));
    assert_eq!(
        reader
            .hydrate(
                &scope,
                &SectionHandle {
                    document: document.clone(),
                    version: 2,
                    section: "Missing".to_owned(),
                    span: 0..0,
                    span_digest: String::new(),
                },
            )
            .await,
        Err(KnowledgeError::NotFound("Missing".to_owned()))
    );

    // AC7/AC9: the seeded record is read back exactly. A provider whose
    // `lineage` answered `Ok(None)` for every id passed the old read group.
    assert_eq!(
        store.lineage(SEEDED_OPERATION).await.expect("lineage"),
        Some(seeded_record())
    );
    assert_eq!(store.lineage("op-absent").await.expect("lineage"), None);

    // S1 has no projection, anchor store or drift engine, so these three answer an
    // empty set today — but emptiness is this provider's state, not the contract.
    // Assert only that they answer: a later projection returns real rows here, and
    // pinning `is_empty()` would turn that into a suite failure.
    reader
        .search(&scope, &[], "alpha", 10)
        .await
        .expect("search");
    reader.anchored(&scope, &beta).await.expect("anchored");
    reader.findings(&scope, &v3).await.expect("findings");
}
