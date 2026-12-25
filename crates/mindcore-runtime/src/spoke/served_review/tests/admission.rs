use sqlx::Connection as _;

use super::fixture::*;
use crate::spoke::served_review::*;

/// The key names a document as well as an owner: a written operation for one document never
/// answers a call admitted for another, even when the owner's anchor now names the other at the
/// same version and section.
#[tokio::test]
async fn a_key_for_another_document_cannot_answer_this_documents_receipt() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    // A second document with the same shape, so both heads and sections agree.
    expect_ok(
        fixture
            .gate_publish(vec![(
                "spec.second",
                None,
                bytes("spec.second", "alpha body"),
            )])
            .await,
        "the second document's create",
    );
    expect_ok(
        fixture
            .gate_publish(vec![(
                "spec.second",
                Some(1),
                bytes("spec.second", "alpha body, revised"),
            )])
            .await,
        "the second document's update",
    );
    let (key, target) = key_and_target(&fixture).await;
    expect_ok(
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
        "the first document's re-anchor",
    );
    // The owner has since moved to the second document, at the same version and section.
    fixture
        .move_anchor_by_another_writer(json!({
            "collection": fixture.collection,
            "entry_id": "spec.second",
            "version": 2,
            "section": "alpha",
        }))
        .await;
    let before = fixture.owner_row("ke_fact").await;

    let refused = expect_refused(
        fixture
            .review()
            .reanchor(
                &fixture.port(),
                &principal(),
                &scope(),
                &DocumentRef {
                    collection: fixture.collection.clone(),
                    entry_id: "spec.second".to_owned(),
                },
                &key,
                &target,
            )
            .await,
        "a key computed for another document",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
    assert_eq!(reason_of(&refused), FINDING_NOT_FOUND);
    assert_eq!(
        fixture.owner_row("ke_fact").await,
        before,
        "nothing was written"
    );
    assert_eq!(fixture.count("finding_review_decisions").await, 1);
    assert_eq!(fixture.count("finding_reanchor_operations").await, 1);
}

/// A grant withdrawn between admission and the probe refuses there: the probe answers a receipt
/// and finishes a proven write without a put, so it makes the same three decisions again. The
/// call under test is a replay — the one path that answers without the guard's own check.
#[tokio::test]
async fn a_grant_withdrawn_after_admission_refuses_before_the_probe_writes() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, target) = key_and_target(&fixture).await;
    expect_ok(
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
        "the recorded re-anchor",
    );
    let owner = fixture.owner_row("ke_fact").await;

    let (arrived, mut reached) = unbounded_channel();
    let (release, parked) = unbounded_channel();
    let root = fixture.park_root().await;
    faults::arm(faults::AFTER_ADMISSION, &root, arrived, parked);
    let reanchor = {
        let review = fixture.review();
        let port = fixture.port();
        let document = fixture.document();
        let key = key.clone();
        let target = target.clone();
        tokio::spawn(async move {
            review
                .reanchor(&port, &principal(), &scope(), &document, &key, &target)
                .await
        })
    };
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

    let refused = expect_refused(
        reanchor.await.expect("the re-anchor's task"),
        "the replay after the grant was withdrawn",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotAuthorized, "{refused:?}");
    assert_eq!(
        fixture.owner_row("ke_fact").await,
        owner,
        "the replay wrote nothing and the receipt was withheld"
    );
    assert_eq!(fixture.count("finding_review_decisions").await, 1);
    assert_eq!(fixture.count("finding_reanchor_operations").await, 1);
}

/// The publish's metadata row is not a knowledge row: it never lists, never consumes the bound,
/// and a deleted document keeps none — an older non-delete replay cannot bring it back.
#[tokio::test]
async fn a_published_documents_metadata_row_is_not_a_listed_row_and_a_delete_keeps_it_gone() {
    let fixture = Fixture::open_tenant().await;
    expect_ok(
        crate::spoke::entry::activation::activate(&fixture.connection).await,
        "the empty tenant's activation",
    );
    let (first, first_digest) = request_identity();
    expect_ok(
        fixture
            .gate_write(
                &first,
                &first_digest,
                vec![("spec.source", None, bytes("spec.source", "alpha body"))],
            )
            .await,
        "the create",
    );
    let (second, second_digest) = request_identity();
    let revised = bytes("spec.source", "alpha body, revised");
    expect_ok(
        fixture
            .gate_write(
                &second,
                &second_digest,
                vec![("spec.source", Some(1), revised.clone())],
            )
            .await,
        "the update",
    );
    assert_eq!(fixture.rows_of("spec.source").await, 1);

    // The ordinary row list is unchanged by the publish.
    let mut lease = fixture
        .connection
        .acquire()
        .await
        .expect("the tenant's connection");
    let mut transaction = lease
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin the list");
    let listed = expect_ok(
        mindcore_sqlite::list_entries_in(&mut transaction, &fixture.collection).await,
        "the ordinary list",
    );
    transaction.commit().await.expect("end the list");
    drop(lease);
    assert!(
        listed.iter().all(|entry| entry.entry_id != "spec.source"),
        "the metadata row is not a knowledge row"
    );

    // The document is deleted: its record goes with it.
    expect_ok(
        fixture
            .gate_publish(vec![("spec.source", Some(2), Vec::new())])
            .await,
        "the delete",
    );
    assert_eq!(
        fixture.rows_of("spec.source").await,
        0,
        "the delete removed it"
    );
    let mut lease = fixture
        .connection
        .acquire()
        .await
        .expect("the tenant's connection");
    let mut transaction = lease
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin the list");
    let admitted = expect_ok(
        mindcore_sqlite::history_document_admitted_in(
            &mut transaction,
            std::slice::from_ref(&fixture.collection),
            &fixture.document(),
            OWNER,
        )
        .await,
        "the admission read",
    );
    transaction.commit().await.expect("end the read");
    drop(lease);
    assert!(!admitted, "a deleted document is not admitted");

    // An older non-delete replay cannot recreate it: step 8 reads the host's own head.
    expect_ok(
        fixture
            .gate_write(
                &second,
                &second_digest,
                vec![("spec.source", Some(1), revised)],
            )
            .await,
        "the replay of the update",
    );
    assert_eq!(
        fixture.rows_of("spec.source").await,
        0,
        "the replay did not recreate the row"
    );
}

/// A metadata row that outlives its document does not admit it: admission verifies the head and
/// the claim, not the row.
#[tokio::test]
async fn a_metadata_row_that_outlives_its_document_does_not_admit_it() {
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
                bytes("spec.source", "alpha body"),
            )])
            .await,
        "the create",
    );
    expect_ok(
        fixture
            .gate_publish(vec![("spec.source", Some(1), Vec::new())])
            .await,
        "the delete",
    );
    assert_eq!(
        fixture.rows_of("spec.source").await,
        0,
        "the delete removed it"
    );
    // The row the race used to leave behind, written by the metadata entry itself: the claim is
    // still `published`, so the row write succeeds and only admission's head check refuses it.
    expect_ok(
        fixture.try_seed_document("spec.source").await,
        "a metadata row restored over a tombstone",
    );
    assert_eq!(fixture.rows_of("spec.source").await, 1);
    fixture.seed_owner(anchor(1)).await;
    fixture.grant().await;
    let refused = expect_refused(
        fixture
            .review()
            .findings(&principal(), &scope(), &fixture.document())
            .await,
        "the listing of a deleted document",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
    assert!(refused.details.is_none(), "the absence carries no details");
}

/// A storage fault on either row-put entry is the port's fixed refusal, with no raw detail.
#[tokio::test]
async fn a_storage_fault_on_a_row_put_is_the_fixed_refusal() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let (key, target) = key_and_target(&fixture).await;
    let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&fixture.authorities)));
    let port = MindKnowledgePort::new(
        Arc::clone(&fixture.authorities),
        Arc::clone(&fixture.repos),
        Arc::new(Faulting {
            inner: routed.clone(),
        }),
        routed.clone(),
    );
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
        port.put_scoped_knowledge_entry(&scope(), entry, None).await,
        "a faulting ordinary row put",
    );
    assert_eq!(ordinary.code, SpokeRejectCode::InternalError);
    assert_eq!(ordinary.message, "knowledge storage is unavailable");
    assert!(ordinary.details.is_none(), "{ordinary:?}");

    let reanchored = expect_refused(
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
        "a faulting re-anchor",
    );
    assert_eq!(reanchored.message, "knowledge storage is unavailable");
    assert!(reanchored.details.is_none(), "{reanchored:?}");
}

/// The write port must be bound to the root the review face reads.
#[tokio::test]
async fn a_write_port_on_another_root_is_refused() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    let other = Fixture::open().await;
    let (key, target) = key_and_target(&fixture).await;
    let document = fixture.document();

    let refused = expect_refused(
        fixture
            .review()
            .reanchor(
                &other.port(),
                &principal(),
                &scope(),
                &document,
                &key,
                &target,
            )
            .await,
        "a re-anchor through another root's port",
    );
    assert_eq!(reason_of(&refused), REANCHOR_ROOT_MISMATCH, "{refused:?}");
    assert_eq!(fixture.owner_row("ke_fact").await.1, 1);
}

/// The routed put adapter answers a failed statement with the fixed refusal: a direct caller of
/// `RoutedKnowledgeStore` never receives the local store's table names, and the outer port's
/// sanitization is not what stands between them.
#[tokio::test]
async fn a_routed_put_fault_is_the_fixed_storage_refusal() {
    let fixture = Fixture::open().await;
    let routed = RoutedKnowledgeStore::new(Arc::clone(&fixture.authorities));
    sqlx::query("ALTER TABLE knowledge_entries RENAME TO knowledge_entries_hidden")
        .execute(
            &mut *fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the fault");
    let refused = expect_refused(
        routed
            .put_scoped_knowledge_entry(
                &bound_scope(OWNER),
                fixture.metadata_entry("ke_fact", "claim"),
                None,
            )
            .await,
        "a routed put over a failed statement",
    );
    assert_eq!(refused.code, SpokeRejectCode::InternalError);
    assert_eq!(refused.message, "knowledge storage is unavailable");
    assert!(refused.details.is_none(), "{refused:?}");
}

/// A guard cannot turn a row write into a document write: the final row boundary refuses it.
#[tokio::test]
async fn a_guard_cannot_write_a_document_through_the_row_boundary() {
    let _guard = fault_guard().await;
    let fixture = Fixture::open().await;
    fixture.grant().await;
    let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&fixture.authorities)));
    let entry = KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody::default(),
        canonical_name: KnowledgeEntryCanonicalName::try_from("ke_row name".to_owned())
            .expect("a canonical name"),
        created_at: None,
        disclosure: None,
        entry_id: "ke_row".to_owned(),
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
    let refused = expect_refused(
        mindcore_sqlite::ScopedKnowledgePortInTx::put_scoped_knowledge_entry_guarded(
            routed.as_ref(),
            &scope(),
            entry,
            None,
            &mut Documenting,
        )
        .await,
        "a guard that documents a row write",
    );
    assert_eq!(
        reason_of(&refused),
        "DOCUMENT_IN_TRANSACTION",
        "{refused:?}"
    );
    let rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_entries WHERE entry_id = 'ke_row'")
            .fetch_one(
                &mut *fixture
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("the row count");
    assert_eq!(rows, 0, "no row was written");
}

/// A publish is what gives a document its metadata row: the gate ensures it after the receipt,
/// the row moves neither claim nor head, a later publish meets the row it already has, and the
/// review face admits the document through it.
#[tokio::test]
async fn a_gate_publish_creates_the_metadata_row_review_admission_reads() {
    let fixture = Fixture::open().await;
    assert_eq!(
        fixture.rows_of("spec.source").await,
        1,
        "the publish created the row"
    );
    let (payload, revision) = fixture.owner_row("spec.source").await;
    assert_eq!(revision, 1, "the row is at its first revision");
    assert_eq!(payload["entry_type"], json!("spec"));
    assert_eq!(
        fixture.claim_state("spec.source").await.as_deref(),
        Some("published"),
        "the row write left the claim to the gate"
    );
    assert_eq!(fixture.head("spec.source").await, Some(2));

    // A later publish meets the row it already has: nothing is duplicated and nothing is
    // rewritten.
    expect_ok(
        fixture
            .gate_publish(vec![(
                "spec.source",
                Some(2),
                bytes("spec.source", "alpha body, third"),
            )])
            .await,
        "the third version",
    );
    assert_eq!(fixture.rows_of("spec.source").await, 1, "no second row");
    assert_eq!(
        fixture.owner_row("spec.source").await.1,
        1,
        "the existing row is not rewritten"
    );
    assert_eq!(fixture.head("spec.source").await, Some(3));

    // The row is the disclosure record admission reads: the drift finding is reachable.
    fixture.seed_owner(anchor(1)).await;
    fixture.grant().await;
    let findings = expect_ok(
        fixture
            .review()
            .findings(&principal(), &scope(), &fixture.document())
            .await,
        "the review face over the published document",
    );
    assert_eq!(findings.items.len(), 1, "the drifted anchor is the finding");
}

/// A publish that committed its receipt can still lose the metadata row — a crash between I2 and
/// step 8, or a failed row write. The replay is what repairs it, without touching claim or head.
#[tokio::test]
async fn a_replay_restores_a_metadata_row_the_publish_committed() {
    let fixture = Fixture::open_tenant().await;
    expect_ok(
        crate::spoke::entry::activation::activate(&fixture.connection).await,
        "the empty tenant's activation",
    );
    let (request_id, request_digest) = request_identity();
    let body = bytes("spec.source", "alpha body");
    let targets = || vec![("spec.source", None, body.clone())];
    expect_ok(
        fixture
            .gate_write(&request_id, &request_digest, targets())
            .await,
        "the gate's create",
    );
    assert_eq!(
        fixture.rows_of("spec.source").await,
        1,
        "the publish seated the row"
    );

    // The row the publish committed is gone: what a crash between I2 and step 8 leaves behind.
    sqlx::query("DELETE FROM knowledge_entries WHERE collection = ? AND entry_id = 'spec.source'")
        .bind(&fixture.collection)
        .execute(
            &mut *fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the removed row");
    assert_eq!(fixture.rows_of("spec.source").await, 0);
    assert_eq!(
        fixture.claim_state("spec.source").await.as_deref(),
        Some("published")
    );
    assert_eq!(fixture.head("spec.source").await, Some(1));

    let replayed = expect_ok(
        fixture
            .gate_write(&request_id, &request_digest, targets())
            .await,
        "the replay of the committed request",
    );
    let Receipt::Committed(outcomes) = replayed else {
        panic!("the replay answers the committed receipt: {replayed:?}");
    };
    assert_eq!(outcomes.len(), 1, "one target, one published outcome");
    assert!(outcomes[0].published, "{:?}", outcomes[0]);
    assert_eq!(
        fixture.rows_of("spec.source").await,
        1,
        "the replay restored the row"
    );
    assert_eq!(
        fixture.claim_state("spec.source").await.as_deref(),
        Some("published"),
        "the repair left the claim to the gate"
    );
    assert_eq!(
        fixture.head("spec.source").await,
        Some(1),
        "the repair moved no head"
    );

    // Admission reads the restored row.
    let mut lease = fixture
        .connection
        .acquire()
        .await
        .expect("the tenant's connection");
    let mut transaction = lease
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin the admission read");
    let admitted = expect_ok(
        mindcore_sqlite::history_document_admitted_in(
            &mut transaction,
            std::slice::from_ref(&fixture.collection),
            &fixture.document(),
            OWNER,
        )
        .await,
        "the admission read",
    );
    transaction.rollback().await.expect("end the read");
    drop(lease);
    assert!(admitted, "review admission sees the document again");
}

/// An existing row does not widen the writer: under a published document's id the shared writer admits
/// only the reserved `spec` type, even though the metadata row is already there.
#[tokio::test]
async fn an_existing_published_row_does_not_let_another_type_through_the_shared_writer() {
    use mindcore_sqlite::DOCUMENT_NAMESPACE_RESERVED;

    let fixture = Fixture::open().await;
    assert_eq!(
        fixture.rows_of("spec.source").await,
        1,
        "the publish seated the row"
    );
    let entry = fixture.metadata_entry("spec.source", "claim");
    let mut lease = fixture
        .connection
        .acquire()
        .await
        .expect("the tenant's connection");
    let mut transaction = lease
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin the write");
    let refused = expect_refused(
        mindcore_sqlite::write_entry(&mut transaction, &fixture.collection, entry, None).await,
        "a dynamic row under a published document's id",
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
    assert_eq!(reason_of(&refused), DOCUMENT_NAMESPACE_RESERVED);
    transaction.rollback().await.expect("roll the write back");
    drop(lease);
    assert_eq!(
        fixture.rows_of("spec.source").await,
        1,
        "the refused row did not land"
    );
    assert_eq!(
        fixture.claim_state("spec.source").await.as_deref(),
        Some("published")
    );
}

/// The metadata entry's whole surface: a `published` claim admits the document's own `spec` row
/// and the row leaves the claim and the head untouched; a non-document row under that same id is
/// refused before the write; `absent` and `reserved` stay `DOCUMENT_NAMESPACE_RESERVED`; and
/// `legacy_occupied` keeps the gate's own refusal.
#[tokio::test]
async fn a_published_claim_admits_the_documents_metadata_row_and_no_other_claim_does() {
    use mindcore_sqlite::entry::{reserve_claim_row, ClaimTarget, LEGACY_OCCUPIED};
    use mindcore_sqlite::DOCUMENT_NAMESPACE_RESERVED;

    // `published`: the gate's own publish wrote the row through this entry, so the entry's next
    // call meets its own write — the idempotency every later publish relies on.
    let published = Fixture::open_tenant().await;
    expect_ok(
        crate::spoke::entry::activation::activate(&published.connection).await,
        "the empty tenant's activation",
    );
    expect_ok(
        published
            .gate_publish(vec![(
                "spec.source",
                None,
                bytes("spec.source", "alpha body"),
            )])
            .await,
        "the gate's create",
    );
    assert_eq!(
        published.rows_of("spec.source").await,
        1,
        "the publish wrote the metadata row"
    );
    // The same row a second time is the idempotent answer every pass after the first meets: a
    // matching stored row is accepted and kept, never rewritten.
    expect_ok(
        published.try_seed_document("spec.source").await,
        "the same metadata row a second time",
    );
    assert_eq!(
        published.owner_row("spec.source").await.1,
        1,
        "the existing row is not rewritten"
    );
    assert_eq!(
        published.claim_state("spec.source").await.as_deref(),
        Some("published"),
        "the metadata row never changes the claim"
    );
    assert_eq!(
        published.head("spec.source").await,
        Some(1),
        "the metadata row never moves the head"
    );

    // A non-document row under the same published id is not a metadata row: the entry refuses it
    // before anything is written, and neither the row, the claim nor the head moves.
    let refused = expect_refused(
        crate::spoke::entry::host_fixture::write_document_metadata(
            &published.connection,
            &published.collection,
            published.metadata_entry("spec.source", "claim"),
        ),
        "a dynamic row under a published document's id",
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
    assert_eq!(reason_of(&refused), "DOCUMENT_LABEL_INVALID");
    assert_eq!(
        published.rows_of("spec.source").await,
        1,
        "only the metadata row exists"
    );
    assert_eq!(
        published.claim_state("spec.source").await.as_deref(),
        Some("published")
    );
    assert_eq!(published.head("spec.source").await, Some(1));

    // `absent`: an activated tenant with no claim and no row refuses exactly as before.
    let absent = Fixture::open_tenant().await;
    expect_ok(
        crate::spoke::entry::activation::activate(&absent.connection).await,
        "the second tenant's activation",
    );
    let refused = expect_refused(
        absent.try_seed_document("spec.absent").await,
        "a metadata row with no claim behind it",
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
    assert_eq!(reason_of(&refused), DOCUMENT_NAMESPACE_RESERVED);
    assert_eq!(absent.rows_of("spec.absent").await, 0, "no row was written");
    assert_eq!(absent.claim_state("spec.absent").await, None);

    // `reserved`: an attempt holds the id, and the row is still refused.
    let reserved = Fixture::open_tenant().await;
    expect_ok(
        crate::spoke::entry::activation::activate(&reserved.connection).await,
        "the third tenant's activation",
    );
    let mut lease = reserved
        .connection
        .acquire()
        .await
        .expect("the tenant's connection");
    let mut tx = lease
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin the claim");
    expect_ok(
        reserve_claim_row(
            &mut tx,
            "p_reviewer",
            "req-reserved",
            &ClaimTarget {
                collection: reserved.collection.as_str(),
                entry_id: "spec.reserved",
            },
        )
        .await,
        "the reserved claim",
    );
    tx.commit().await.expect("commit the claim");
    drop(lease);
    let refused = expect_refused(
        reserved.try_seed_document("spec.reserved").await,
        "a metadata row under a reserved claim",
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
    assert_eq!(reason_of(&refused), DOCUMENT_NAMESPACE_RESERVED);
    assert_eq!(
        reserved.rows_of("spec.reserved").await,
        0,
        "no row was written"
    );
    assert_eq!(
        reserved.claim_state("spec.reserved").await.as_deref(),
        Some("reserved"),
        "the claim the entry refused against is untouched"
    );

    // `legacy_occupied`: the seeded row keeps its id, and the gate refuses its head move.
    let legacy = Fixture::open_tenant().await;
    legacy.seed_document().await;
    expect_ok(
        crate::spoke::entry::activation::activate(&legacy.connection).await,
        "the legacy tenant's activation",
    );
    let refused = expect_refused(
        legacy
            .gate_publish(vec![(
                "spec.source",
                None,
                bytes("spec.source", "alpha body"),
            )])
            .await,
        "the gate's write to a row-owned document",
    );
    assert_eq!(
        refused.code,
        SpokeRejectCode::KnowledgeEntryAlreadyExists,
        "{refused:?}"
    );
    assert_eq!(reason_of(&refused), LEGACY_OCCUPIED);
}
