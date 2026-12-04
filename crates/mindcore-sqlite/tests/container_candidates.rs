//! QC3-02: the container page's candidate query is bounded to the target container and page. A
//! collection with unrelated and nested documents yields only the requested container's direct
//! children, in keyset order, and only the requested window.

use std::num::NonZeroU64;

use tempfile::TempDir;

use mindcore_sqlite::candidate_versions_in_container;
use mindcore_sqlite::{write_entry, MindStore};
use spoke_operations::SpokeResult;
use spoke_schemas::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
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
    let pool = store.pool();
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
        let mut tx = pool.begin().await.expect("begin");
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
        .execute(&pool)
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
        .execute(&pool)
        .await
        .expect("the document index row");
    }

    let mut tx = pool.begin().await.expect("the read transaction");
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
}
