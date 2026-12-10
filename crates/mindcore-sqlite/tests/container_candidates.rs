//! QC3-02: the container page's candidate query is bounded to the target container and page. A
//! collection with unrelated and nested documents yields only the requested container's direct
//! children, in keyset order, and only the requested window.

use std::num::NonZeroU64;
use std::str::FromStr;

use sqlx::Connection as _;
use tempfile::TempDir;

use mindcore_sqlite::candidate_versions_in_container;
use mindcore_sqlite::{write_entry, ConnectionHandle, MindStore};
use spoke_operations::SpokeResult;
use spoke_schemas::knowledge_entry::{
    KnowledgeEntryBody, KnowledgeEntryCanonicalName, KnowledgeEntryDisclosure, KnowledgeEntryOwner,
};
use spoke_schemas::KnowledgeEntry;

const COLLECTION: &str = "mind:wren";
const PRINCIPAL: &str = "p";

fn entry(entry_id: &str) -> KnowledgeEntry {
    KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody::default(),
        canonical_name: KnowledgeEntryCanonicalName::try_from(entry_id.to_owned())
            .expect("a canonical name"),
        created_at: None,
        disclosure: None,
        entry_id: entry_id.to_owned(),
        entry_type: "spec".to_owned(),
        extensions: Default::default(),
        modules: Default::default(),
        owner: None,
        revision: None,
        schema_version: NonZeroU64::new(1).expect("schema"),
        source_anchor: None,
        status: "confirmed".to_owned(),
        updated_at: None,
    }
}

async fn insert(connection: &ConnectionHandle, entry_id: &str, path: &str, hidden: bool) {
    let mut entry = entry(entry_id);
    if hidden {
        entry.disclosure =
            Some(KnowledgeEntryDisclosure::from_str("owner-private").expect("a disclosure"));
        entry.owner = Some(KnowledgeEntryOwner::try_from("someone-else").expect("an owner"));
    }
    let mut lease = connection.acquire().await.expect("the store's connection");
    let mut tx = lease.begin().await.expect("begin");
    ok(
        write_entry(&mut tx, COLLECTION, entry, None).await,
        "the disclosure row",
    );
    tx.commit().await.expect("commit the entry");
    sqlx::query(
        "INSERT INTO documents \
         (collection, entry_id, path, version, commit_sha, compiler, section_count, span_digest) \
         VALUES (?, ?, ?, 1, ?, 'canonical-knowledge/2', 0, ?)",
    )
    .bind(COLLECTION)
    .bind(entry_id)
    .bind(path)
    .bind("a".repeat(40))
    .bind("b".repeat(32))
    .execute(&mut *lease)
    .await
    .expect("the projected document");
    sqlx::query(
        "INSERT INTO document_index \
         (collection, entry_id, title, summary, tokens, kind, tags, byte_size) \
         VALUES (?, ?, ?, '', '{}', NULL, '[]', 0)",
    )
    .bind(COLLECTION)
    .bind(entry_id)
    .bind(entry_id)
    .execute(&mut *lease)
    .await
    .expect("the document index row");
}

fn ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_candidate_query_loads_only_the_target_container_and_window() {
    let dir = TempDir::new().expect("temporary root");
    let store = MindStore::open(&dir.path().join("authority.sqlite3"))
        .await
        .expect("a migrated store");
    let connection = store.connection();
    let documents = [
        ("spec.a00", "docs/a00"),
        ("spec.a01", "docs/a01"),
        ("spec.a02", "docs/a02"),
        ("spec.a03", "docs/a03"),
        ("spec.a04", "docs/a04"),
        ("spec.deep", "docs/sub/deep"),
        ("spec.other", "other/other"),
    ];
    for (entry_id, path) in documents {
        let mut lease = connection.acquire().await.expect("the store's connection");
        let mut tx = lease.begin().await.expect("begin");
        ok(
            write_entry(&mut tx, COLLECTION, entry(entry_id), None).await,
            "the disclosure row",
        );
        tx.commit().await.expect("commit the entry");
        sqlx::query(
            "INSERT INTO documents \
             (collection, entry_id, path, version, commit_sha, compiler, section_count, span_digest) \
             VALUES (?, ?, ?, 1, ?, 'canonical-knowledge/2', 0, ?)",
        )
        .bind(COLLECTION)
        .bind(entry_id)
        .bind(path)
        .bind("a".repeat(40))
        .bind("b".repeat(32))
        .execute(&mut *lease)
        .await
        .expect("the projected document");
        sqlx::query(
            "INSERT INTO document_index \
             (collection, entry_id, title, summary, tokens, kind, tags, byte_size) \
             VALUES (?, ?, ?, '', '{}', NULL, '[]', 0)",
        )
        .bind(COLLECTION)
        .bind(entry_id)
        .bind(entry_id)
        .execute(&mut *lease)
        .await
        .expect("the document index row");
    }

    let mut lease = connection.acquire().await.expect("the store's connection");
    let mut tx = lease.begin().await.expect("the read transaction");
    let page = ok(
        candidate_versions_in_container(&mut tx, COLLECTION, PRINCIPAL, "docs", None, Some(2))
            .await,
        "the first container window",
    );
    assert_eq!(
        page.iter()
            .map(|candidate| candidate.document.entry_id.as_str())
            .collect::<Vec<_>>(),
        vec!["spec.a00", "spec.a01"],
        "only the target container's direct children, in path order"
    );
    let next = ok(
        candidate_versions_in_container(
            &mut tx,
            COLLECTION,
            PRINCIPAL,
            "docs",
            Some(("docs/a01", "spec.a01")),
            Some(2),
        )
        .await,
        "the next container window",
    );
    assert_eq!(
        next.iter()
            .map(|candidate| candidate.document.entry_id.as_str())
            .collect::<Vec<_>>(),
        vec!["spec.a02", "spec.a03"],
    );
    let all = ok(
        candidate_versions_in_container(&mut tx, COLLECTION, PRINCIPAL, "docs", None, None).await,
        "the whole target container",
    );
    assert_eq!(all.len(), 5, "the nested and unrelated rows are excluded");
    assert!(
        !all.iter()
            .any(|candidate| candidate.document.entry_id == "spec.deep"),
        "a grandchild is not a direct child"
    );
    let other = ok(
        candidate_versions_in_container(&mut tx, COLLECTION, PRINCIPAL, "other", None, Some(10))
            .await,
        "another container",
    );
    assert_eq!(
        other
            .iter()
            .map(|candidate| candidate.document.entry_id.as_str())
            .collect::<Vec<_>>(),
        vec!["spec.other"],
    );
    tx.commit().await.expect("commit the read");
    drop(lease);
}

/// QC1-09: disclosure is decided after the raw page. Hidden children cannot fill the requested
/// window, and a raw page that ends inside hidden rows cannot stop the scan while visible direct
/// children remain.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hidden_children_neither_fill_nor_stop_the_admitted_window() {
    let dir = TempDir::new().expect("temporary root");
    let store = MindStore::open(&dir.path().join("authority.sqlite3"))
        .await
        .expect("a migrated store");
    let connection = store.connection();

    // 32 hidden direct children sort ahead of every visible one: the raw page is all hidden.
    for index in 0..32 {
        insert(
            &connection,
            &format!("spec.hidden{index:02}"),
            &format!("docs/a-hidden{index:02}"),
            true,
        )
        .await;
    }
    for index in 0..3 {
        insert(
            &connection,
            &format!("spec.visible{index}"),
            &format!("docs/z-visible{index}"),
            false,
        )
        .await;
    }

    let mut lease = connection.acquire().await.expect("the store's connection");
    let mut tx = lease.begin().await.expect("the read transaction");
    let first = ok(
        candidate_versions_in_container(&mut tx, COLLECTION, PRINCIPAL, "docs", None, Some(1))
            .await,
        "a window after a full raw page of hidden children",
    );
    assert_eq!(
        first
            .iter()
            .map(|candidate| candidate.document.entry_id.as_str())
            .collect::<Vec<_>>(),
        vec!["spec.visible0"],
        "the scan crosses the hidden raw page to the first admitted child"
    );
    let all = ok(
        candidate_versions_in_container(&mut tx, COLLECTION, PRINCIPAL, "docs", None, None).await,
        "the whole container",
    );
    assert_eq!(
        all.iter()
            .map(|candidate| candidate.document.entry_id.as_str())
            .collect::<Vec<_>>(),
        vec!["spec.visible0", "spec.visible1", "spec.visible2"],
        "no hidden child is admitted, with or without a limit"
    );
    tx.commit().await.expect("commit the read");
    drop(lease);

    // A partial-hidden window: 16 hidden then 17 visible. `Some(17)` needs a second raw page.
    for index in 0..16 {
        insert(
            &connection,
            &format!("spec.ph{index:02}"),
            &format!("docs/partial/a-hidden{index:02}"),
            true,
        )
        .await;
    }
    for index in 0..17 {
        insert(
            &connection,
            &format!("spec.pv{index:02}"),
            &format!("docs/partial/z-visible{index:02}"),
            false,
        )
        .await;
    }
    let mut lease = connection.acquire().await.expect("the store's connection");
    let mut tx = lease.begin().await.expect("the second read transaction");
    let page = ok(
        candidate_versions_in_container(
            &mut tx,
            COLLECTION,
            PRINCIPAL,
            "docs/partial",
            None,
            Some(17),
        )
        .await,
        "a window that spans a hidden prefix and a second raw page",
    );
    assert_eq!(
        page.len(),
        17,
        "every visible child is found across the raw pages"
    );
    assert!(page
        .iter()
        .all(|candidate| candidate.document.entry_id.starts_with("spec.pv")));
    tx.commit().await.expect("commit the second read");
    drop(lease);
}
