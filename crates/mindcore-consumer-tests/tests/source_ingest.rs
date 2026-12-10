//! The external consumer journey over the public `mindcore-runtime` API only.
//!
//! This crate is deliberately outside the library: it links `mindcore-runtime` and the public
//! result types, and nothing beneath them. No `mindcore-spoke`, no `mindcore-sqlite`, no raw SQL
//! and no provider credential — if this file needed one, the public surface would not be a
//! public surface.
//!
//! The journey: a host activates its tenant, imports UTF-8 sources, reads them back, starts a
//! production run, closes and reopens the store, then reads the run's status and resumes it and
//! finds every identity unchanged.

use std::num::NonZeroUsize;
use std::sync::Arc;

use mindcore_runtime::ingest::{
    methodology, DocumentImport, IngestSource, PolicyDescriptor, RoleBindingDescriptor,
    SourceDocument, StartIngest, CHUNK_VERSION,
};
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    activation, authority_database, BatchState, CallerId, Mind, MindId, MindStore, Principal,
    SpokeReject, SpokeRejectCode, SpokeResult, TenantAuthorities, TenantRepos,
};
use serde_json::json;
use tempfile::TempDir;

const OWNER: &str = "caller_wren";
const TENANT: &str = "acme";
const PLAIN: &str = "Hello world\nThis is plain text, not a canonical document.\n";
const NOTES: &str =
    "# Notes\n\n- one\n- two\n\nSome *emphasis* and a [link](https://example.com).\n";

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => {
            panic!("{}: {}", reject.code, reject.message)
        }
    }
}

fn refused<T>(result: SpokeResult<T>) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

/// One activated tenant, its authority database, one Mind and an authenticated handle.
struct Host {
    _dir: TempDir,
    store: MindStore,
    store_path: std::path::PathBuf,
    /// The authority root every handle was opened under: a cold reopen rebuilds them all from it.
    root: std::path::PathBuf,
    repos: Arc<TenantRepos>,
    principal: Principal,
    mind: String,
    handle: Mind,
}

/// The host setup the documented facade asks for, in its order: the cache, the tenant's document
/// store, the activation seed the document gate requires, then the store and the handle.
async fn host() -> Host {
    let dir = TempDir::new().expect("temporary root");
    let root = dir.path().join("root");
    let authorities = Arc::new(ok(TenantAuthorities::open(root.clone()).await));
    let tenant = ok(authorities.for_tenant(TENANT).await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant(TENANT).await);
    ok(activation::activate(&tenant.connection).await);
    let store_path = authority_database(&tenant);
    let store = MindStore::open(&store_path)
        .await
        .expect("the tenant authority store");
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Source".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let principal: Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": {"mindcore": {"tenant": TENANT}},
    }))
    .expect("the host principal");
    let handle =
        ok(Mind::open_authenticated(&store, principal.clone(), created.id.as_str(), &repos).await);
    Host {
        _dir: dir,
        store,
        store_path,
        root,
        repos,
        principal,
        mind: created.id.as_str().to_owned(),
        handle,
    }
}

fn sources() -> DocumentImport {
    DocumentImport {
        batch_id: "source-1".to_owned(),
        correction_round: 0,
        documents: vec![
            SourceDocument {
                entry_id: "spec.alpha".to_owned(),
                bytes: PLAIN.to_owned(),
            },
            SourceDocument {
                entry_id: "spec.beta".to_owned(),
                bytes: NOTES.to_owned(),
            },
        ],
    }
}

fn run(run_id: &str, import: mindcore_runtime::ingest::DocumentImportResult) -> StartIngest {
    StartIngest {
        run_id: run_id.to_owned(),
        import,
        intent: "Summarize the corpus.".to_owned(),
        methodology_version: methodology::METHODOLOGY_VERSION.to_owned(),
        subject_id: "subject_wren".to_owned(),
        extractor: RoleBindingDescriptor {
            binding_id: "extractor".to_owned(),
            implementation: "reasoner.a".to_owned(),
        },
        reviewer: RoleBindingDescriptor {
            binding_id: "reviewer".to_owned(),
            implementation: "reasoner.b".to_owned(),
        },
        settlement_policy: PolicyDescriptor {
            policy_id: "policy.default".to_owned(),
            mode: "auto_settle".to_owned(),
        },
        concurrency: NonZeroUsize::new(2).expect("two workers"),
    }
}

#[tokio::test]
async fn the_public_journey_survives_a_store_reopen() {
    let Host {
        _dir,
        store,
        store_path,
        root,
        repos,
        principal,
        mind,
        handle,
    } = host().await;
    let import = sources();

    let imported = ok(handle.import_documents(&import).await);
    assert_eq!(
        imported.receipt.state,
        BatchState::Committed,
        "the gate committed the batch"
    );
    assert_eq!(imported.documents.len(), import.documents.len());
    for (admitted, source) in imported.documents.iter().zip(&import.documents) {
        assert_eq!(admitted.entry_id, source.entry_id);
        assert_eq!(admitted.version, 1, "a create publishes version one");
        assert!(
            !admitted.digest.is_empty() && !admitted.commit.is_empty(),
            "every committed document names its identity"
        );
        let read = ok(handle
            .read_document(&source.entry_id, admitted.version)
            .await);
        assert_eq!(read.bytes, source.bytes, "the exact source bytes come back");
    }

    // This handle binds no collaborators, so the final start contract journals the run and then
    // refuses it before any model call. The source journey keeps its declared run and asserts the
    // refusal rather than pretending production ran here.
    let refusal = refused(handle.start_ingest(&run("run-1", imported.clone())).await);
    assert_eq!(
        refusal.code,
        SpokeRejectCode::InvalidInput,
        "a run with work left refuses without bound collaborators"
    );
    let started = ok(handle.ingest_status("run-1").await);
    assert_eq!(
        started.state, "declared",
        "the journal holds the run the refusal left"
    );
    assert!(
        started.report.is_none(),
        "no production ran, so no report exists"
    );
    assert_eq!(started.manifest.chunk_version, CHUNK_VERSION);
    assert_eq!(started.manifest.intent, "Summarize the corpus.");
    assert_eq!(started.manifest.subject_id, "subject_wren");
    assert_eq!(
        started.manifest.methodology_version,
        methodology::METHODOLOGY_VERSION
    );
    assert_eq!(started.manifest.extractor.implementation, "reasoner.a");
    assert_eq!(started.manifest.reviewer.implementation, "reasoner.b");
    assert_eq!(started.manifest.settlement_policy.mode, "auto_settle");
    assert_eq!(started.manifest.concurrency, 2);
    assert_eq!(started.manifest.request_id, imported.request_id);
    assert_eq!(started.manifest.request_digest, imported.request_digest);
    assert_eq!(
        started.manifest.sources,
        imported
            .documents
            .iter()
            .map(|document| IngestSource {
                document_id: document.entry_id.clone(),
                version: document.version,
                digest: document.digest.clone(),
            })
            .collect::<Vec<_>>()
    );
    assert!(!started.chunks.is_empty(), "the run journaled its chunks");
    for chunk in &started.chunks {
        assert_eq!(chunk.state, "declared");
        assert!(chunk.chunk_id.starts_with("chunk_"));
        assert!(chunk.end > chunk.start);
    }

    // The whole host composition is dropped and rebuilt from the same root — the tenant
    // authorities, the repository cache, the store and the handle — so the reads below cannot be
    // answered from the cached tenant connection the run was written through.
    drop(handle);
    drop(repos);
    store.close().await;
    let authorities = Arc::new(ok(TenantAuthorities::open(root.clone()).await));
    let tenant = ok(authorities.for_tenant(TENANT).await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant(TENANT).await);
    assert_eq!(
        authority_database(&tenant),
        store_path,
        "the rebuilt tenant is the one the run was journaled in"
    );
    let store = MindStore::open(&store_path)
        .await
        .expect("the authority store reopens");
    let reopened = ok(Mind::open_authenticated(&store, principal.clone(), &mind, &repos).await);

    assert_eq!(
        ok(reopened.ingest_status("run-1").await),
        started,
        "status is the journaled run, chunk identities included"
    );
    assert_eq!(
        refused(reopened.resume_ingest("run-1").await).code,
        SpokeRejectCode::InvalidInput,
        "unfinished work without bound collaborators refuses before a model call"
    );

    // Resume republished nothing: the same pinned versions still read the same bytes, the replay
    // answers the same receipt, and no later version exists.
    for (admitted, source) in imported.documents.iter().zip(&import.documents) {
        assert_eq!(
            ok(reopened
                .read_document(&source.entry_id, admitted.version)
                .await)
            .bytes,
            source.bytes
        );
        assert_eq!(
            refused(
                reopened
                    .read_document(&source.entry_id, admitted.version + 1)
                    .await
            )
            .code,
            SpokeRejectCode::NotFound,
            "resume wrote no later version"
        );
    }
    let replay = ok(reopened.import_documents(&import).await);
    assert_eq!(replay.request_id, imported.request_id);
    assert_eq!(replay.documents, imported.documents);
    assert_eq!(
        ok(reopened.ingest_status("run-1").await).chunks,
        started.chunks,
        "resume neither duplicated nor renumbered chunks"
    );
}

#[tokio::test]
async fn an_unknown_run_is_not_found_and_a_bare_handle_imports_nothing() {
    let host = host().await;
    let unknown = refused(host.handle.ingest_status("run-never-started").await);
    assert_eq!(
        unknown.code,
        SpokeRejectCode::NotFound,
        "the journal answers only runs this caller started"
    );
    assert_eq!(
        refused(host.handle.resume_ingest("run-never-started").await).code,
        SpokeRejectCode::NotFound
    );

    // The unaudited handle is the documented unauthenticated open; it confers no write path. One
    // process serves this authority database through one store, so the authenticated owner closes
    // before the bare handle's store opens the same file.
    drop(host.handle);
    host.store.close().await;
    let store = MindStore::open(&host.store_path)
        .await
        .expect("the authority store opens");
    let bare = ok(Mind::open(
        &store,
        &CallerId::new(OWNER),
        &MindId::new(host.mind.as_str()),
    )
    .await);
    assert_eq!(
        refused(bare.import_documents(&sources()).await).code,
        SpokeRejectCode::NotAuthorized,
        "imports need the authenticated composition"
    );
}
