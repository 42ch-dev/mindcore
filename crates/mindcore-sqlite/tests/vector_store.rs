//! Identity-partitioned vector storage for document sections and knowledge entries: exact
//! identity/dimension/revision hits, wrong-identity misses, bulk retirement by identity hash, and
//! schema checks mirroring `memory_embedding_vectors`.

use mindcore_spi::EmbeddingIdentity;
use mindcore_sqlite::projection::{
    read_document, replace_document, replace_document_preserving_vectors, CursorFence,
    DocumentIndexRow, DocumentRow, ProjectionRows, SectionIndexRow, SectionRow, VectorRow,
};
use mindcore_sqlite::vectors::{
    delete_document_identity_vectors, delete_document_vector, delete_knowledge_identity_vectors,
    delete_knowledge_vector, identity_hash, read_document_vectors, read_knowledge_vector,
    read_knowledge_vectors, upsert_document_vector, upsert_knowledge_vector,
};
use mindcore_sqlite::{ConnectionLease, MindStore};
use spoke_operations::{SpokeRejectCode, SpokeResult};
use tempfile::TempDir;

fn identity(model: &str, dim: usize) -> EmbeddingIdentity {
    EmbeddingIdentity {
        provider_id: "p".to_string(),
        model_id: model.to_string(),
        model_version: "1".to_string(),
        dim,
    }
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

fn expect_reject<T: std::fmt::Debug>(result: SpokeResult<T>) -> SpokeRejectCode {
    match result {
        SpokeResult::Ok(value) => panic!("expected a rejection, got {value:?}"),
        SpokeResult::Reject(reject) => reject.code,
    }
}

async fn hold(store: &MindStore) -> ConnectionLease {
    store
        .connection()
        .acquire()
        .await
        .expect("the store's connection")
}

async fn open(temp: &TempDir, name: &str) -> MindStore {
    MindStore::open(&temp.path().join(name))
        .await
        .expect("a migrated store")
}

fn hash(identity: &EmbeddingIdentity) -> String {
    expect_ok(
        identity_hash(
            &identity.provider_id,
            &identity.model_id,
            &identity.model_version,
            identity.dim,
        ),
        "identity hash",
    )
}

#[tokio::test]
async fn document_vectors_are_partitioned_by_identity() {
    let temp = TempDir::new().expect("temporary root");
    let store = open(&temp, "doc_vectors").await;
    let active = identity("m", 2);
    let other = identity("other", 2);

    expect_ok(
        upsert_document_vector(
            &mut *hold(&store).await,
            "c",
            "doc",
            "s2",
            DIGEST,
            &active,
            &[0.5, 0.5],
        )
        .await,
        "write s2",
    );
    expect_ok(
        upsert_document_vector(
            &mut *hold(&store).await,
            "c",
            "doc",
            "s1",
            DIGEST,
            &active,
            &[1.0, 2.0],
        )
        .await,
        "write s1",
    );
    let mut lease = hold(&store).await;
    assert_eq!(
        expect_ok(
            read_document_vectors(&mut *lease, "c", "doc", &active).await,
            "read active"
        ),
        vec![
            ("s1".to_string(), DIGEST.to_string(), vec![1.0, 2.0]),
            ("s2".to_string(), DIGEST.to_string(), vec![0.5, 0.5]),
        ],
        "sections in section-id order"
    );
    assert!(
        expect_ok(
            read_document_vectors(&mut *lease, "c", "doc", &other).await,
            "read other identity"
        )
        .is_empty(),
        "another identity sees no rows"
    );
    drop(lease);

    // A second identity on the same section coexists with the first.
    expect_ok(
        upsert_document_vector(
            &mut *hold(&store).await,
            "c",
            "doc",
            "s1",
            DIGEST,
            &other,
            &[9.0, 8.0],
        )
        .await,
        "write other identity",
    );
    let mut lease = hold(&store).await;
    assert_eq!(
        expect_ok(
            read_document_vectors(&mut *lease, "c", "doc", &active).await,
            "read active after other write"
        ),
        vec![
            ("s1".to_string(), DIGEST.to_string(), vec![1.0, 2.0]),
            ("s2".to_string(), DIGEST.to_string(), vec![0.5, 0.5]),
        ]
    );
    assert_eq!(
        expect_ok(
            read_document_vectors(&mut *lease, "c", "doc", &other).await,
            "read other"
        ),
        vec![("s1".to_string(), DIGEST.to_string(), vec![9.0, 8.0])]
    );
    drop(lease);

    // Same identity replaces the section vector in place.
    expect_ok(
        upsert_document_vector(
            &mut *hold(&store).await,
            "c",
            "doc",
            "s1",
            DIGEST,
            &active,
            &[3.0, 4.0],
        )
        .await,
        "replace active s1",
    );
    let mut lease = hold(&store).await;
    assert_eq!(
        expect_ok(
            read_document_vectors(&mut *lease, "c", "doc", &active).await,
            "read replaced active"
        ),
        vec![
            ("s1".to_string(), DIGEST.to_string(), vec![3.0, 4.0]),
            ("s2".to_string(), DIGEST.to_string(), vec![0.5, 0.5]),
        ]
    );

    // Deleting one identity's row leaves the other identity's row untouched.
    assert_eq!(
        expect_ok(
            delete_document_vector(&mut *lease, "c", "doc", "s1", DIGEST, &active).await,
            "delete active s1"
        ),
        1
    );
    assert_eq!(
        expect_ok(
            read_document_vectors(&mut *lease, "c", "doc", &active).await,
            "read active after delete"
        ),
        vec![("s2".to_string(), DIGEST.to_string(), vec![0.5, 0.5])]
    );
    assert_eq!(
        expect_ok(
            read_document_vectors(&mut *lease, "c", "doc", &other).await,
            "read other after delete"
        ),
        vec![("s1".to_string(), DIGEST.to_string(), vec![9.0, 8.0])]
    );
    drop(lease);

    // Bulk retirement by identity hash clears only that partition.
    assert_eq!(
        expect_ok(
            delete_document_identity_vectors(&mut *hold(&store).await, &hash(&other)).await,
            "retire other identity"
        ),
        1
    );
    let mut lease = hold(&store).await;
    assert!(expect_ok(
        read_document_vectors(&mut *lease, "c", "doc", &other).await,
        "other after retire"
    )
    .is_empty());
    assert_eq!(
        expect_ok(
            read_document_vectors(&mut *lease, "c", "doc", &active).await,
            "active survives retire"
        ),
        vec![("s2".to_string(), DIGEST.to_string(), vec![0.5, 0.5])]
    );
    drop(lease);
    store.close().await;
}

#[tokio::test]
async fn knowledge_vectors_keep_exact_identity_and_revision_hits() {
    let temp = TempDir::new().expect("temporary root");
    let store = open(&temp, "knowledge_vectors").await;
    let active = identity("m", 2);
    let other = identity("other", 2);

    expect_ok(
        upsert_knowledge_vector(&mut *hold(&store).await, "c", "k1", 2, &active, &[1.0, 0.0]).await,
        "write k1 revision 2",
    );
    expect_ok(
        upsert_knowledge_vector(&mut *hold(&store).await, "c", "k2", 1, &active, &[0.0, 1.0]).await,
        "write k2",
    );
    expect_ok(
        upsert_knowledge_vector(&mut *hold(&store).await, "c", "k1", 2, &other, &[0.5, 0.5]).await,
        "write k1 other identity",
    );

    let mut lease = hold(&store).await;
    assert_eq!(
        expect_ok(
            read_knowledge_vector(&mut *lease, "c", "k1", 2, &active).await,
            "hit"
        ),
        Some(vec![1.0, 0.0])
    );
    assert_eq!(
        expect_ok(
            read_knowledge_vector(&mut *lease, "c", "k1", 1, &active).await,
            "stale revision"
        ),
        None,
        "a stale revision is a miss"
    );
    assert_eq!(
        expect_ok(
            read_knowledge_vector(&mut *lease, "c", "k1", 2, &identity("m3", 2)).await,
            "wrong identity"
        ),
        None,
        "another identity is a miss"
    );
    assert_eq!(
        expect_ok(
            read_knowledge_vectors(
                &mut *lease,
                "c",
                &hash(&active),
                &[("k1", 2), ("k1", 1), ("missing", 2), ("k2", 1)],
                2,
            )
            .await,
            "page read"
        ),
        vec![Some(vec![1.0, 0.0]), None, None, Some(vec![0.0, 1.0])],
        "page order preserved, exact hits only"
    );
    drop(lease);

    // A new revision replaces the stored revision for that entry/identity.
    expect_ok(
        upsert_knowledge_vector(&mut *hold(&store).await, "c", "k1", 3, &active, &[2.0, 3.0]).await,
        "replace revision",
    );
    let mut lease = hold(&store).await;
    assert_eq!(
        expect_ok(
            read_knowledge_vector(&mut *lease, "c", "k1", 2, &active).await,
            "old revision after replace"
        ),
        None
    );
    assert_eq!(
        expect_ok(
            read_knowledge_vector(&mut *lease, "c", "k1", 3, &active).await,
            "new revision"
        ),
        Some(vec![2.0, 3.0])
    );
    assert_eq!(
        expect_ok(
            read_knowledge_vector(&mut *lease, "c", "k1", 2, &other).await,
            "other identity still on its revision"
        ),
        Some(vec![0.5, 0.5])
    );

    assert_eq!(
        expect_ok(
            delete_knowledge_vector(&mut *lease, "c", "k1", &active).await,
            "delete active k1"
        ),
        1
    );
    assert_eq!(
        expect_ok(
            read_knowledge_vector(&mut *lease, "c", "k1", 3, &active).await,
            "deleted active"
        ),
        None
    );
    assert_eq!(
        expect_ok(
            read_knowledge_vector(&mut *lease, "c", "k1", 2, &other).await,
            "other survives targeted delete"
        ),
        Some(vec![0.5, 0.5])
    );
    drop(lease);

    assert_eq!(
        expect_ok(
            delete_knowledge_identity_vectors(&mut *hold(&store).await, &hash(&other)).await,
            "retire other identity"
        ),
        1
    );
    let mut lease = hold(&store).await;
    assert_eq!(
        expect_ok(
            read_knowledge_vector(&mut *lease, "c", "k1", 2, &other).await,
            "other after retire"
        ),
        None
    );
    assert_eq!(
        expect_ok(
            read_knowledge_vector(&mut *lease, "c", "k2", 1, &active).await,
            "active survives retire"
        ),
        Some(vec![0.0, 1.0])
    );
    drop(lease);
    store.close().await;
}

#[tokio::test]
async fn vector_writes_validate_identity_dimension_and_revision() {
    let temp = TempDir::new().expect("temporary root");
    let store = open(&temp, "invalid_writes").await;
    let two = identity("m", 2);

    assert_eq!(
        expect_reject(
            upsert_document_vector(
                &mut *hold(&store).await,
                "c",
                "doc",
                "s1",
                DIGEST,
                &two,
                &[1.0, 2.0, 3.0],
            )
            .await
        ),
        SpokeRejectCode::InvalidInput,
        "vector length must match the identity dimension"
    );
    assert_eq!(
        expect_reject(
            upsert_knowledge_vector(&mut *hold(&store).await, "c", "k1", 1, &two, &[1.0],).await
        ),
        SpokeRejectCode::InvalidInput
    );
    assert_eq!(
        expect_reject(
            upsert_knowledge_vector(&mut *hold(&store).await, "c", "k1", 0, &two, &[1.0, 2.0],)
                .await
        ),
        SpokeRejectCode::InvalidInput,
        "zero revision is rejected"
    );
    assert_eq!(
        expect_reject(
            upsert_document_vector(
                &mut *hold(&store).await,
                "c",
                "doc",
                "s1",
                DIGEST,
                &identity("m", 0),
                &[],
            )
            .await
        ),
        SpokeRejectCode::InvalidInput
    );
    store.close().await;
}

#[tokio::test]
async fn schema_rejects_malformed_vector_rows() {
    let temp = TempDir::new().expect("temporary root");
    let store = open(&temp, "schema_checks").await;
    let hash = hash(&identity("m", 2));

    let rejected = [
        (
            "knowledge_vectors",
            "INSERT INTO knowledge_vectors VALUES \
             ('c', 'k', 'id', 0.5, 'p', 'm', '1', 2, x'0000000000000000')",
            "non-integral revision",
        ),
        (
            "knowledge_vectors",
            "INSERT INTO knowledge_vectors VALUES \
             ('c', 'k', 'id', 1, 'p', 'm', '1', 1.5, x'0000000000000000')",
            "non-integral dim",
        ),
        (
            "knowledge_vectors",
            "INSERT INTO knowledge_vectors VALUES \
             ('c', 'k', 'id', 1, 'p', 'm', '1', 2, x'00000000000000')",
            "blob length disagrees with dim",
        ),
        (
            "knowledge_vectors",
            "INSERT INTO knowledge_vectors VALUES \
             ('c', 'k', 'id', 0, 'p', 'm', '1', 2, x'0000000000000000')",
            "zero revision",
        ),
        (
            "knowledge_vectors",
            "INSERT INTO knowledge_vectors VALUES \
             ('c', 'k', 'id', 1, 'p', 'm', '1', 0, x'')",
            "zero dim",
        ),
    ];
    for (table, sql, description) in rejected {
        assert!(
            sqlx::query(sql)
                .execute(&mut *hold(&store).await)
                .await
                .is_err(),
            "{table} must reject: {description}"
        );
    }

    let rejected_vectors = [
        "INSERT INTO vectors VALUES \
         ('c', 'd', 's', '11111111111111111111111111111111', 'id', 'p', 'm', '1', 2, \
          x'00000000000000')",
        "INSERT INTO vectors VALUES \
         ('c', 'd', 's', '11111111111111111111111111111111', 'id', 'p', 'm', '1', 1.5, \
          x'0000000000000000')",
        "INSERT INTO vectors VALUES \
         ('c', 'd', 's', '11111111111111111111111111111111', 'id', 'p', 'm', '1', 0, x'')",
        "INSERT INTO vectors VALUES \
         ('c', 'd', 's', 'short', 'id', 'p', 'm', '1', 2, x'0000000000000000')",
    ];
    for sql in rejected_vectors {
        assert!(
            sqlx::query(sql)
                .execute(&mut *hold(&store).await)
                .await
                .is_err(),
            "vectors must reject malformed row: {sql}"
        );
    }

    sqlx::query(
        "INSERT INTO knowledge_vectors \
         (collection, entry_id, identity_hash, revision, provider_id, model_id, model_version, \
          dim, embedding) \
         VALUES ('c', 'k', ?, 1, 'p', 'm', '1', 2, x'0000000000000000')",
    )
    .bind(&hash)
    .execute(&mut *hold(&store).await)
    .await
    .expect("a well-formed knowledge vector row is accepted");
    store.close().await;
}

const COMMIT_1: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const COMMIT_2: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const COMPILER: &str = "canonical-knowledge/2";
const DIGEST: &str = "11111111111111111111111111111111";

fn projection(version: u64, commit: &str) -> ProjectionRows {
    ProjectionRows {
        document: DocumentRow {
            collection: "c1".to_string(),
            entry_id: "spec.a".to_string(),
            path: "spec/a.md".to_string(),
            version,
            commit: commit.to_string(),
            compiler: COMPILER.to_string(),
            span_digest: DIGEST.to_string(),
        },
        sections: vec![SectionRow {
            section_id: "s1".to_string(),
            kind: "definition".to_string(),
            byte_start: 0,
            byte_end: 10,
            title: "Intro".to_string(),
            span_digest: DIGEST.to_string(),
            fingerprint: DIGEST.to_string(),
        }],
        document_index: Some(DocumentIndexRow {
            title: "Spec A".to_string(),
            summary: "the a document".to_string(),
            tokens: r#"{"a":[0]}"#.to_string(),
            kind: None,
            tags: Vec::new(),
            byte_size: 0,
        }),
        section_index: vec![SectionIndexRow {
            section_id: "s1".to_string(),
            text: "the intro".to_string(),
            tokens: r#"{"intro":[0]}"#.to_string(),
        }],
        vectors: vec![VectorRow {
            section_id: "s1".to_string(),
            section_fingerprint: DIGEST.to_string(),
            provider: "p".to_string(),
            model: "m".to_string(),
            model_version: "1".to_string(),
            dimensions: 2,
            embedding: [1.0f32, 2.0]
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect(),
        }],
    }
}

/// A replacement whose rows carry no embeddings preserves the stored matching-identity vector
/// for a surviving section and drops vectors for removed sections.
#[tokio::test]
async fn replace_document_preserving_vectors_keeps_surviving_section_vectors() {
    let temp = TempDir::new().expect("temporary root");
    let store = open(&temp, "preserve_vectors").await;
    let connection = store.connection();
    let first = projection(1, COMMIT_1);
    expect_ok(
        replace_document(&connection, None, &first).await,
        "first apply",
    );

    // Replace with rows carrying no embeddings: `s1` survives, so its vector survives.
    let mut same = projection(2, COMMIT_2);
    same.vectors.clear();
    let pred = CursorFence {
        version: 1,
        commit: COMMIT_1.to_string(),
        compiler: COMPILER.to_string(),
    };
    expect_ok(
        replace_document_preserving_vectors(&connection, Some(&pred), &same).await,
        "preserve surviving vector",
    );
    let stored =
        expect_ok(read_document(&connection, "c1", "spec.a").await, "read").expect("projected");
    assert_eq!(stored.document.version, 2);
    assert_eq!(
        stored.vectors.len(),
        1,
        "the surviving section's matching-identity vector is preserved"
    );
    assert_eq!(stored.vectors[0].provider, "p");

    // Replace the same section id with a new body fingerprint and no vectors: the stale vector
    // is dropped because the stored fingerprint no longer matches the projected section.
    let mut changed = projection(3, COMMIT_2);
    changed.sections[0].fingerprint = "22222222222222222222222222222222".to_string();
    changed.vectors.clear();
    let pred = CursorFence {
        version: 2,
        commit: COMMIT_2.to_string(),
        compiler: COMPILER.to_string(),
    };
    expect_ok(
        replace_document_preserving_vectors(&connection, Some(&pred), &changed).await,
        "drop stale fingerprint vector",
    );
    let stored =
        expect_ok(read_document(&connection, "c1", "spec.a").await, "read").expect("projected");
    assert!(
        stored.vectors.is_empty(),
        "a same-section changed-body replacement drops the old vector"
    );

    // Replace with a different section and no vectors: the old section's vector is dropped.
    let mut dropped = projection(4, COMMIT_1);
    dropped.sections[0].section_id = "s2".to_string();
    dropped.section_index[0].section_id = "s2".to_string();
    dropped.vectors.clear();
    let pred = CursorFence {
        version: 3,
        commit: COMMIT_2.to_string(),
        compiler: COMPILER.to_string(),
    };
    expect_ok(
        replace_document_preserving_vectors(&connection, Some(&pred), &dropped).await,
        "drop removed section vector",
    );
    let stored =
        expect_ok(read_document(&connection, "c1", "spec.a").await, "read").expect("projected");
    assert!(
        stored.vectors.is_empty(),
        "a vector for a removed section is not preserved"
    );
    store.close().await;
}
