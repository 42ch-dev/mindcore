//! The public ordered-pins start over the real document gate: a selection that mixes an already
//! present source with a freshly imported one starts by pins alone, a reopened handle replays the
//! same journal identity instead of minting a second run, and every reordered, forged or missing
//! pin is refused before a row.

use std::sync::Arc;

use mindcore_runtime::ingest::{IngestStep, ProductionPinsStart, SourceDocumentInput, SourcePin};
use mindcore_runtime::minds::ProfileInput;
use mindcore_runtime::Principal;
use mindcore_sqlite::MindStore;
use serde_json::json;
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use tempfile::TempDir;

const TENANT: &str = "acme";
const REQUESTER: &str = "caller_owner";

const FIRST_DOC: &str = "# 第一批 · 10 月 20 日\n观测：华山松结实良好。\n";
const SECOND_DOC: &str = "# 第二批 · 10 月 22 日\n观测：冷杉更新正常。\n";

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
