//! group: read — current view, versioned blob, changes, log, diff, binding surface.

use mindcore_spi::{
    CurrentView, DocumentHead, DocumentStore, KnowledgeError, ReadBinding, SectionHandle,
};

use super::{document, scope, version, V1, V2};

/// Current view, versioned blob, changes, log, diff, and the binding surface.
///
/// The fixture ([`document`] at two versions) is seeded before the group runs,
/// so the group performs no write: a read-only provider runs it unchanged.
pub(super) async fn read_group(store: &dyn DocumentStore, reader: &dyn ReadBinding) {
    let document = document();
    let scope = scope();
    let v1 = version(&document, 1);
    let v2 = version(&document, 2);

    // AC4: every store read answers from the version chain.
    assert_eq!(
        store.head(&document).await.expect("head"),
        Some(DocumentHead {
            document: document.clone(),
            version: 2,
            deleted: false,
        })
    );
    assert_eq!(store.blob(&v1).await.expect("blob v1"), V1.to_vec());
    assert_eq!(store.blob(&v2).await.expect("blob v2"), V2.to_vec());

    let changes = store.changes(&document).await.expect("changes");
    assert_eq!(
        changes.iter().map(|entry| entry.version).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_ne!(changes[0].commit, changes[1].commit);
    assert!(changes.iter().all(|entry| !entry.deleted));

    assert_eq!(store.log(&v1, &v2).await.expect("log").len(), 2);
    assert_eq!(store.log(&v2, &v2).await.expect("log to head").len(), 1);
    assert!(matches!(
        store.log(&v1, &v1).await.expect("log one").as_slice(),
        [only] if only.version == 1
    ));

    let diff = store.diff(&v1, &v2).await.expect("diff");
    assert_eq!(diff.added_sections, vec!["Beta".to_owned()]);
    assert!(diff.removed_sections.is_empty());
    assert!(!diff.deleted);

    // AC8: a current view is pinned to the head, and a view pinned to the
    // version the head moved past answers `ViewStale`.
    let view = reader.ensure_view(&scope, &document).await.expect("view");
    assert_eq!(view.head, 2);
    assert_eq!(view.document, document);
    assert_eq!(reader.revalidate(&view).await, Ok(()));
    let superseded = CurrentView { head: 1, ..view };
    assert_eq!(
        reader.revalidate(&superseded).await,
        Err(KnowledgeError::ViewStale)
    );

    // AC8: hydration names a version, so it returns that version's bytes after
    // the document moved and never answers `ViewStale`.
    let handle = SectionHandle {
        document: document.clone(),
        version: 1,
        section: "Alpha".to_owned(),
    };
    let hydrated = reader
        .hydrate(&scope, &handle)
        .await
        .expect("hydrate never answers ViewStale");
    assert_eq!(hydrated.bytes, V1.to_vec());
    assert_eq!(hydrated.handle, handle);

    // S1 has no projection, anchor store or drift engine yet.
    assert!(reader
        .search(&scope, "alpha", 10)
        .await
        .expect("search")
        .is_empty());
    assert!(reader
        .anchored(&scope, &handle)
        .await
        .expect("anchored")
        .is_empty());
    assert!(reader
        .findings(&scope, &document)
        .await
        .expect("findings")
        .is_empty());
}
