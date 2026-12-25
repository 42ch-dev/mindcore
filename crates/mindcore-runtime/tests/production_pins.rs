//! The public ordered-pins and public-import-identity starts over the real document gate: a
//! selection that mixes an already present source with a freshly imported one starts by pins alone,
//! a generated host's import identity resolves the same receipt the full result carries, a reopened
//! handle replays the same journal identity instead of minting a second run, and every reordered,
//! forged, foreign or missing pin is refused before a row.

use std::sync::Arc;

use mindcore_runtime::ingest::{
    DocumentImportResult, IngestStep, ProductionImportStart, ProductionPinsStart, ProductionStart,
    SourceDocumentInput, SourcePin,
};
use mindcore_runtime::minds::ProfileInput;
use mindcore_runtime::Principal;
use mindcore_sqlite::MindStore;
use serde_json::json;
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use tempfile::TempDir;

const TENANT: &str = "acme";
const REQUESTER: &str = "caller_owner";
const VISITOR: &str = "caller_visitor";

const FIRST_DOC: &str = "# 第一批 · 10 月 20 日\n观测：华山松结实良好。\n";
const SECOND_DOC: &str = "# 第二批 · 10 月 22 日\n观测：冷杉更新正常。\n";
const THIRD_DOC: &str = "# 第三批 · 10 月 24 日\n观测：铁杉生长稳定。\n";

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

fn refused<T>(result: SpokeResult<T>) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

fn assert_invalid<T>(result: SpokeResult<T>, contains: &str) {
    let reject = refused(result);
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{reject:?}");
    assert!(
        reject.message.contains(contains),
        "{} does not mention {contains}",
        reject.message
    );
}

/// One authenticated Mind over a temporary tenant, for the public production entry points.
struct PinsFixture {
    _dir: TempDir,
    store: MindStore,
    repos: Arc<mindcore_runtime::TenantRepos>,
    principal: Principal,
    mind: String,
}

impl PinsFixture {
    async fn open() -> Self {
        let dir = TempDir::new().expect("a temporary authority root");
        let authorities = Arc::new(ok(mindcore_sqlite::TenantAuthorities::open(
            dir.path().join("root"),
        )
        .await));
        let authority = ok(authorities.for_tenant(TENANT).await);
        let repos = Arc::new(mindcore_runtime::TenantRepos::new(Arc::clone(&authorities)));
        ok(repos.for_tenant(TENANT).await);
        ok(mindcore_runtime::activation::activate(&authority.connection).await);
        let store = MindStore::open(&authority.directory.join("authority.sqlite3"))
            .await
            .expect("the authority store");
        let caller = mindcore_base::boundary::CallerId::new(REQUESTER);
        let created = ok(mindcore_runtime::minds::create(
            &store,
            &mindcore_runtime::minds::CreateMind {
                mind_id: None,
                display_name: Some("Pinned Sources".to_owned()),
                owner: caller.clone(),
            },
        )
        .await);
        ok(mindcore_runtime::minds::save_profile(
            &store,
            &caller,
            &created.id,
            &ProfileInput {
                name: "Wren".to_owned(),
                tags: vec!["林务".to_owned()],
                description: None,
                aliases: vec![],
            },
        )
        .await);
        let principal: Principal = serde_json::from_value(json!({
            "principal_id": REQUESTER,
            "extensions": {"mindcore": {"tenant": TENANT}},
        }))
        .expect("the host principal");
        PinsFixture {
            _dir: dir,
            store,
            repos,
            principal,
            mind: created.id.as_str().to_owned(),
        }
    }

    async fn handle(&self) -> mindcore_runtime::Mind {
        ok(mindcore_runtime::Mind::open_authenticated(
            &self.store,
            self.principal.clone(),
            &self.mind,
            &self.repos,
        )
        .await)
    }
}

/// The batch declaration answers every item's display path before the declaration row exists: the
/// gate's own path check runs only after that row would be durable, so a direct batch caller with
/// an invalid anchor refuses at the declaration instead of binding an identity it cannot publish
/// under.
#[tokio::test]
async fn a_batch_declaration_refuses_an_invalid_display_path_before_declaring() {
    use mindcore_runtime::spoke::entry::batch::{
        declare_document_batch, BatchIdentity, DocumentItem, Family,
    };

    let fixture = PinsFixture::open().await;
    let scope: spoke_schemas::Scope =
        serde_json::from_value(json!({ "scope_id": &fixture.mind })).expect("the batch scope");
    let item = |path: &str| DocumentItem {
        item_id: "spec.invalid-path".to_owned(),
        entry: serde_json::from_value(json!({
            "schema_version": 1,
            "entry_id": "spec.invalid-path",
            "entry_type": "spec",
            "canonical_name": "docs/spec.invalid-path.md",
            "status": "confirmed",
            "body": {},
            "extensions": {},
            "source_anchor": {
                "schema_version": 1,
                "source_id": "docs/spec.invalid-path",
                "extensions": { "mindcore": { "path": path } }
            }
        }))
        .expect("the document entry"),
        collection: None,
        base: None,
        bytes: Some(b"a declared document\n".to_vec()),
    };
    let identity = BatchIdentity {
        batch_id: "batch.invalid-path".to_owned(),
        family: Family::Documents,
        correction_round: 0,
    };
    assert_invalid(
        declare_document_batch(&scope, &identity, &[item("../escape.md")], None),
        "the source anchor path is invalid",
    );
    // The same declaration under a path the contract promises answers its identity.
    assert!(matches!(
        declare_document_batch(&scope, &identity, &[item("notes/plain.md")], None),
        SpokeResult::Ok(_)
    ));
}

/// Import one document through the real gate and answer the pin its admission names.
async fn admit(
    handle: &mindcore_runtime::Mind,
    batch_id: &str,
    bytes: &str,
    path: &str,
) -> SourcePin {
    let imported = ok(handle
        .import_source_documents(
            batch_id,
            &[SourceDocumentInput {
                bytes: bytes.to_owned(),
                path: Some(path.to_owned()),
            }],
        )
        .await)
    .result;
    let document = imported.documents.into_iter().next().expect("admitted");
    SourcePin {
        entry_id: document.entry_id,
        version: document.version,
        digest: document.digest,
    }
}

fn pin(digest: &str, entry_id: &str, version: u64) -> SourcePin {
    SourcePin {
        entry_id: entry_id.to_owned(),
        version,
        digest: digest.to_owned(),
    }
}

/// The pins one import result committed, in declared order.
fn pins_of(imported: &DocumentImportResult) -> Vec<SourcePin> {
    imported
        .documents
        .iter()
        .map(|document| pin(&document.digest, &document.entry_id, document.version))
        .collect()
}

/// One start request over the public identity a generated host holds.
fn import_start(
    imported: &DocumentImportResult,
    run_id: &str,
    sources: Vec<SourcePin>,
) -> ProductionImportStart {
    ProductionImportStart {
        run_id: run_id.to_owned(),
        request_id: imported.request_id.clone(),
        request_digest: imported.request_digest.clone(),
        sources,
        source_note: Some("a generated import".to_owned()),
    }
}

#[tokio::test]
async fn ordered_pins_start_over_present_and_fresh_sources_and_a_reopen_replays() {
    let fixture = PinsFixture::open().await;
    let handle = fixture.handle().await;
    // The first source is imported in an earlier batch, so it is present before the selection is
    // made; the second is freshly admitted. Neither is imported again to start the run.
    let first = admit(&handle, "batch.first", FIRST_DOC, "notes/first.md").await;
    let second = admit(&handle, "batch.second", SECOND_DOC, "notes/second.md").await;
    let request = ProductionPinsStart {
        run_id: "run.pins".to_owned(),
        sources: vec![first.clone(), second.clone()],
        source_note: Some("a mixed selection".to_owned()),
    };
    let status = ok(handle.start_production_pins(&request).await);
    assert_eq!(status.run_id, "run.pins");
    assert_eq!(status.total_documents, 2);
    assert_eq!(status.settled_documents, 0);
    let documents: Vec<(&str, Option<&str>)> = status
        .documents
        .iter()
        .map(|document| (document.document_id.as_str(), document.path.as_deref()))
        .collect();
    assert_eq!(
        documents,
        vec![
            (first.entry_id.as_str(), Some("notes/first.md")),
            (second.entry_id.as_str(), Some("notes/second.md")),
        ]
    );

    // The selection order is the run's order: the first role call reads the first pinned source.
    match ok(handle.ingest_step("run.pins").await) {
        IngestStep::Needs(call) => {
            assert_eq!(call.document_id.as_deref(), Some(first.entry_id.as_str()));
        }
        IngestStep::Finished(_) => panic!("a fresh run needs a role call"),
    }

    // A reopened handle answers the journaled run for the same ordered selection, so a restart
    // neither rewrites the manifest nor mints a second run.
    let restarted = fixture.handle().await;
    let replay = ok(restarted.start_production_pins(&request).await);
    assert_eq!(replay.run_id, "run.pins");
    assert_eq!(replay.documents, status.documents);
    let runs = ok(restarted.list_ingest_runs().await);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].run_id, "run.pins");
    assert_eq!(runs[0].total_documents, 2);
}

#[tokio::test]
async fn pins_refuse_a_reordered_manifest_an_unmatched_pin_a_missing_source_and_an_oversized_note()
{
    let fixture = PinsFixture::open().await;
    let handle = fixture.handle().await;
    let first = admit(&handle, "batch.first", FIRST_DOC, "notes/first.md").await;
    let second = admit(&handle, "batch.second", SECOND_DOC, "notes/second.md").await;
    ok(handle
        .start_production_pins(&ProductionPinsStart {
            run_id: "run.pins".to_owned(),
            sources: vec![first.clone(), second.clone()],
            source_note: Some("a mixed selection".to_owned()),
        })
        .await);

    // Another order is another canonical manifest under the same run id.
    let reordered = ProductionPinsStart {
        run_id: "run.pins".to_owned(),
        sources: vec![second.clone(), first.clone()],
        source_note: Some("a mixed selection".to_owned()),
    };
    assert_eq!(
        refused(handle.start_production_pins(&reordered).await).code,
        SpokeRejectCode::IdempotencyConflict
    );

    // A pin whose digest is not the stored bytes of the version it names fails the exact-content
    // comparison; a version the document does not hold is absent history.
    assert_invalid(
        handle
            .start_production_pins(&ProductionPinsStart {
                run_id: "run.pins".to_owned(),
                sources: vec![
                    first.clone(),
                    pin(&first.digest, &second.entry_id, second.version),
                ],
                source_note: Some("a mixed selection".to_owned()),
            })
            .await,
        "selected source pin",
    );
    let reject = refused(
        handle
            .start_production_pins(&ProductionPinsStart {
                run_id: "run.pins".to_owned(),
                sources: vec![
                    first.clone(),
                    pin(&second.digest, &second.entry_id, second.version + 1),
                ],
                source_note: Some("a mixed selection".to_owned()),
            })
            .await,
    );
    assert_eq!(reject.code, SpokeRejectCode::NotFound, "{reject:?}");

    // A pin naming no stored document of this Mind is refused, not admitted as empty work.
    let missing = pin(&"0".repeat(64), "spec.00000000000000000000000000000000", 1);
    let reject = refused(
        handle
            .start_production_pins(&ProductionPinsStart {
                run_id: "run.pins".to_owned(),
                sources: vec![missing],
                source_note: None,
            })
            .await,
    );
    assert_eq!(reject.code, SpokeRejectCode::NotFound, "{reject:?}");
    assert!(
        reject
            .message
            .contains("spec.00000000000000000000000000000000"),
        "{}",
        reject.message
    );

    // The note and the selection bounds are checked before any row, on every start.
    assert_invalid(
        handle
            .start_production_pins(&ProductionPinsStart {
                run_id: "run.pins".to_owned(),
                sources: vec![first.clone(), second.clone()],
                source_note: Some("长".repeat(501)),
            })
            .await,
        "500",
    );
    assert_invalid(
        handle
            .start_production_pins(&ProductionPinsStart {
                run_id: "run.pins".to_owned(),
                sources: vec![],
                source_note: None,
            })
            .await,
        "at least one source document",
    );
}

#[tokio::test]
async fn public_import_identity_starts_from_the_real_receipt_and_replays_across_every_start() {
    let fixture = PinsFixture::open().await;
    let handle = fixture.handle().await;
    let imported = ok(handle
        .import_source_documents(
            "batch.pair",
            &[
                SourceDocumentInput {
                    bytes: FIRST_DOC.to_owned(),
                    path: Some("notes/first.md".to_owned()),
                },
                SourceDocumentInput {
                    bytes: SECOND_DOC.to_owned(),
                    path: Some("notes/second.md".to_owned()),
                },
            ],
        )
        .await)
    .result;
    let pins = pins_of(&imported);
    let request = import_start(&imported, "run.import", pins.clone());

    // The generated host holds only the gate identity and the pins: the start resolves the real
    // receipt through the caller's own admission and journals the ordered run.
    let status = ok(handle.start_production_import(&request).await);
    assert_eq!(status.run_id, "run.import");
    assert_eq!(status.total_documents, 2);
    assert_eq!(status.settled_documents, 0);
    let documents: Vec<(&str, Option<&str>)> = status
        .documents
        .iter()
        .map(|document| (document.document_id.as_str(), document.path.as_deref()))
        .collect();
    assert_eq!(
        documents,
        vec![
            (pins[0].entry_id.as_str(), Some("notes/first.md")),
            (pins[1].entry_id.as_str(), Some("notes/second.md")),
        ]
    );
    match ok(handle.ingest_step("run.import").await) {
        IngestStep::Needs(call) => {
            assert_eq!(call.document_id.as_deref(), Some(pins[0].entry_id.as_str()));
        }
        IngestStep::Finished(_) => panic!("a fresh run needs a role call"),
    }

    // A reopened handle replays the public identity instead of minting a second run.
    let restarted = fixture.handle().await;
    let replay = ok(restarted.start_production_import(&request).await);
    assert_eq!(replay.documents, status.documents);
    assert_eq!(ok(restarted.list_ingest_runs().await).len(), 1);

    // The same ordered input journals one canonical manifest: the legacy full-result start and the
    // ordered-pins start both answer this run instead of a second one.
    let full = ok(restarted
        .start_production(&ProductionStart {
            run_id: "run.import".to_owned(),
            import: imported.clone(),
            source_note: Some("a generated import".to_owned()),
        })
        .await);
    assert_eq!(full.documents, status.documents);
    let by_pins = ok(restarted
        .start_production_pins(&ProductionPinsStart {
            run_id: "run.import".to_owned(),
            sources: pins.clone(),
            source_note: Some("a generated import".to_owned()),
        })
        .await);
    assert_eq!(by_pins.documents, status.documents);

    // A replay under the run's own id re-verifies the projected receipt before it answers the
    // journal: a forged digest, an unseen request id and another ordered selection each refuse,
    // and the run the id already holds is untouched.
    let mut forged_digest = import_start(&imported, "run.import", pins.clone());
    forged_digest.request_digest = "0".repeat(64);
    assert_eq!(
        refused(restarted.start_production_import(&forged_digest).await).code,
        SpokeRejectCode::IdempotencyConflict
    );
    let mut unseen_request = import_start(&imported, "run.import", pins.clone());
    unseen_request.request_id = "request.never".to_owned();
    assert_invalid(
        restarted.start_production_import(&unseen_request).await,
        "receipt",
    );
    let reordered = import_start(
        &imported,
        "run.import",
        vec![pins[1].clone(), pins[0].clone()],
    );
    assert_invalid(
        restarted.start_production_import(&reordered).await,
        "receipt",
    );
    let untouched = ok(restarted.start_production_import(&request).await);
    assert_eq!(untouched.documents, status.documents);

    let runs = ok(restarted.list_ingest_runs().await);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].run_id, "run.import");
}

#[tokio::test]
async fn import_identity_refuses_a_changed_identity_a_foreign_import_and_a_changed_selection() {
    let fixture = PinsFixture::open().await;
    let handle = fixture.handle().await;
    let imported = ok(handle
        .import_source_documents(
            "batch.pair",
            &[
                SourceDocumentInput {
                    bytes: FIRST_DOC.to_owned(),
                    path: Some("notes/first.md".to_owned()),
                },
                SourceDocumentInput {
                    bytes: SECOND_DOC.to_owned(),
                    path: Some("notes/second.md".to_owned()),
                },
            ],
        )
        .await)
    .result;
    let single = ok(handle
        .import_source_documents(
            "batch.third",
            &[SourceDocumentInput {
                bytes: THIRD_DOC.to_owned(),
                path: Some("notes/third.md".to_owned()),
            }],
        )
        .await)
    .result;
    let pins = pins_of(&imported);
    let request = import_start(&imported, "run.import", pins.clone());
    let status = ok(handle.start_production_import(&request).await);
    assert_eq!(status.total_documents, 2);

    // Another digest under the same request id is a different request, never a replay.
    let mut changed = import_start(&imported, "run.changed", pins.clone());
    changed.request_digest = "0".repeat(64);
    assert_eq!(
        refused(handle.start_production_import(&changed).await).code,
        SpokeRejectCode::IdempotencyConflict
    );

    // A request id this caller's Mind never answered is not an import.
    let mut unseen = import_start(&imported, "run.unseen", pins.clone());
    unseen.request_id = "request.never".to_owned();
    assert_invalid(handle.start_production_import(&unseen).await, "receipt");

    // The receipt names exactly its ordered documents: reordered, substituted and shortened
    // selections are other imports, refused before a pin is read.
    let reordered = import_start(
        &imported,
        "run.reordered",
        vec![pins[1].clone(), pins[0].clone()],
    );
    assert_invalid(handle.start_production_import(&reordered).await, "receipt");
    let substituted = import_start(
        &imported,
        "run.substituted",
        vec![pins[0].clone(), pins_of(&single)[0].clone()],
    );
    assert_invalid(
        handle.start_production_import(&substituted).await,
        "receipt",
    );
    let shortened = import_start(&imported, "run.shortened", vec![pins[0].clone()]);
    assert_invalid(handle.start_production_import(&shortened).await, "receipt");

    // A covering receipt still cannot lend its version to other bytes.
    let forged = import_start(
        &imported,
        "run.forged",
        vec![
            pins[0].clone(),
            pin(&"1".repeat(64), &pins[1].entry_id, pins[1].version),
        ],
    );
    assert_invalid(
        handle.start_production_import(&forged).await,
        "selected source pin",
    );

    // Another caller holding this Mind's write grant cannot resolve the owner's request id.
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES (?, ?, NULL, ?, '[\"knowledge_write\", \"knowledge_read\"]', '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind("grt_import_visitor")
    .bind(&fixture.mind)
    .bind(VISITOR)
    .bind("2026-12-14T00:00:00Z")
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("the visitor's write grant");
    let visitor: Principal = serde_json::from_value(json!({
        "principal_id": VISITOR,
        "extensions": {"mindcore": {"tenant": TENANT}},
    }))
    .expect("the visitor principal");
    let visitor_handle = ok(mindcore_runtime::Mind::open_authenticated(
        &fixture.store,
        visitor,
        &fixture.mind,
        &fixture.repos,
    )
    .await);
    let visitor_request = import_start(&imported, "run.visitor", pins.clone());
    assert_invalid(
        visitor_handle
            .start_production_import(&visitor_request)
            .await,
        "receipt",
    );
    assert!(ok(visitor_handle.list_ingest_runs().await).is_empty());

    // Another Mind of the same caller cannot resolve it either: receipts are Mind-scoped.
    let caller = mindcore_base::boundary::CallerId::new(REQUESTER);
    let sibling = ok(mindcore_runtime::minds::create(
        &fixture.store,
        &mindcore_runtime::minds::CreateMind {
            mind_id: None,
            display_name: Some("Sibling Sources".to_owned()),
            owner: caller.clone(),
        },
    )
    .await);
    ok(mindcore_runtime::minds::save_profile(
        &fixture.store,
        &caller,
        &sibling.id,
        &ProfileInput {
            name: "Larch".to_owned(),
            tags: vec![],
            description: None,
            aliases: vec![],
        },
    )
    .await);
    let sibling_handle = ok(mindcore_runtime::Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        sibling.id.as_str(),
        &fixture.repos,
    )
    .await);
    let sibling_request = import_start(&imported, "run.sibling", pins.clone());
    assert_invalid(
        sibling_handle
            .start_production_import(&sibling_request)
            .await,
        "receipt",
    );
    assert!(ok(sibling_handle.list_ingest_runs().await).is_empty());

    // Every refusal above happened before a journal row: the one real run is still the only one.
    let restarted = fixture.handle().await;
    let runs = ok(restarted.list_ingest_runs().await);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].run_id, "run.import");
    for run_id in [
        "run.changed",
        "run.unseen",
        "run.reordered",
        "run.substituted",
        "run.shortened",
        "run.forged",
        "run.visitor",
        "run.sibling",
    ] {
        assert_eq!(
            refused(restarted.ingest_status_view(run_id).await).code,
            SpokeRejectCode::NotFound,
            "{run_id} left a run behind"
        );
    }

    // A revoked caller learns nothing and starts nothing.
    let revoked = sqlx::query(
        "UPDATE memory_grants SET revoked_at = '2026-12-08T00:00:00Z' WHERE space_id = ?",
    )
    .bind(&fixture.mind)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("revoke the owner grant");
    assert!(revoked.rows_affected() > 0, "a grant row was revoked");
    let after_revocation = import_start(&imported, "run.revoked", pins);
    assert_eq!(
        refused(handle.start_production_import(&after_revocation).await).code,
        SpokeRejectCode::NotAuthorized
    );
}
