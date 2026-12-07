//! Public source-document import: two UTF-8 Markdown documents through the existing document
//! gate, read back at their pinned versions, and an invalid batch that publishes nothing.

use std::sync::Arc;

use mindcore_base::boundary::CallerId;
use mindcore_runtime::ingest::{DocumentImport, SourceDocument};
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::Mind;
use mindcore_spoke::entry::batch::BatchState;
use mindcore_spoke::entry::TenantRepos;
use mindcore_sqlite::{MindStore, TenantAuthorities};
use serde_json::json;
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::Principal;
use tempfile::TempDir;

const OWNER: &str = "caller_wren";
const TENANT: &str = "acme";
/// Two source documents with different shapes: a heading and non-ASCII bytes, and plain prose. A
/// gate document carries its own metadata block, so the exact text includes one.
const FIRST: &str = "---\ncanonical_path: docs/spec.alpha\nsummary: the alpha source\n---\n\n\
# Alpha\n\nfirst source text — üñï\n";
const SECOND: &str = "---\ncanonical_path: docs/spec.beta\nsummary: the beta source\n---\n\n\
# Beta\n\n## beta {#beta kind=policy}\n\nsecond source text\n";

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

fn rejected<T>(result: SpokeResult<T>) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

fn reason(reject: &SpokeReject) -> Option<&str> {
    reject
        .details
        .as_ref()
        .and_then(|details| details.get("reason"))
        .and_then(serde_json::Value::as_str)
}

struct Fixture {
    _dir: TempDir,
    store: MindStore,
    repos: Arc<TenantRepos>,
    principal: Principal,
    mind: String,
    handle: Mind,
}

/// One activated tenant, one Mind owned by the caller, and its authenticated handle.
async fn fixture() -> Fixture {
    let dir = TempDir::new().expect("temporary root");
    let authorities = Arc::new(ok(TenantAuthorities::open(dir.path().join("root")).await));
    let authority = ok(authorities.for_tenant(TENANT).await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant(TENANT).await);
    ok(mindcore_spoke::entry::activation::activate(&authority.pool).await);
    let store = MindStore::open(&authority.directory.join("authority.sqlite3"))
        .await
        .expect("the authority store");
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
    Fixture {
        _dir: dir,
        store,
        repos,
        principal,
        mind: created.id.as_str().to_owned(),
        handle,
    }
}

fn two_documents() -> DocumentImport {
    DocumentImport {
        batch_id: "source-1".to_owned(),
        correction_round: 0,
        documents: vec![
            SourceDocument {
                entry_id: "spec.alpha".to_owned(),
                bytes: FIRST.to_owned(),
            },
            SourceDocument {
                entry_id: "spec.beta".to_owned(),
                bytes: SECOND.to_owned(),
            },
        ],
    }
}

#[tokio::test]
async fn imports_two_documents_and_reads_their_exact_bytes_after_reopen() {
    let fixture = fixture().await;
    let import = two_documents();

    let result = ok(fixture.handle.import_documents(&import).await);
    assert_eq!(result.receipt.state, BatchState::Committed);
    assert_eq!(result.documents.len(), 2, "one committed document per item");
    for (admitted, source) in result.documents.iter().zip(&import.documents) {
        assert_eq!(admitted.entry_id, source.entry_id);
        assert_eq!(admitted.version, 1, "a create publishes version one");
        assert!(!admitted.commit.is_empty(), "the gate names its commit");
        assert_eq!(
            admitted.digest,
            blake3::hash(source.bytes.as_bytes()).to_hex().to_string(),
            "the digest is over the exact admitted bytes"
        );
    }

    let first = ok(fixture.handle.read_document("spec.alpha", 1).await);
    assert_eq!(first.entry_id, "spec.alpha");
    assert_eq!(first.version, 1);
    assert_eq!(first.bytes, FIRST, "the source read is byte-faithful");

    // The same identity and bytes resolve from the same gate receipt, not a second write.
    let replay = ok(fixture.handle.import_documents(&import).await);
    assert_eq!(replay.documents, result.documents);
    assert_eq!(replay.request_id, result.request_id);
    assert_eq!(replay.request_digest, result.request_digest);

    // A reopened handle reads the same pinned versions.
    drop(fixture.handle);
    let reopened = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        &fixture.mind,
        &fixture.repos,
    )
    .await);
    let second = ok(reopened.read_document("spec.beta", 1).await);
    assert_eq!(second.bytes, SECOND);
}

#[tokio::test]
async fn an_invalid_batch_publishes_no_document() {
    let fixture = fixture().await;
    let invalid = DocumentImport {
        batch_id: "source-invalid".to_owned(),
        correction_round: 0,
        documents: vec![
            SourceDocument {
                entry_id: "spec.kept".to_owned(),
                bytes: FIRST.to_owned(),
            },
            SourceDocument {
                entry_id: "spec.empty".to_owned(),
                bytes: String::new(),
            },
        ],
    };

    let refusal = rejected(fixture.handle.import_documents(&invalid).await);
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
    assert_eq!(reason(&refusal), Some("EMPTY_DOCUMENT"));
    assert_eq!(
        rejected(fixture.handle.read_document("spec.kept", 1).await).code,
        SpokeRejectCode::NotFound,
        "the valid item of a refused batch was not published either"
    );
}

#[tokio::test]
async fn a_half_labelled_document_is_refused_before_anything_publishes() {
    let fixture = fixture().await;
    let invalid = DocumentImport {
        batch_id: "source-label".to_owned(),
        correction_round: 0,
        documents: vec![SourceDocument {
            entry_id: "doc.alpha".to_owned(),
            bytes: FIRST.to_owned(),
        }],
    };

    let refusal = rejected(fixture.handle.import_documents(&invalid).await);
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
    assert_eq!(reason(&refusal), Some("DOCUMENT_LABEL_INVALID"));
    assert_eq!(
        rejected(fixture.handle.read_document("doc.alpha", 1).await).code,
        SpokeRejectCode::NotFound
    );
}

#[tokio::test]
async fn a_handle_opened_without_the_authenticated_composition_cannot_import() {
    let dir = TempDir::new().expect("temporary root");
    let store = MindStore::open(&dir.path().join("minds.db"))
        .await
        .expect("open store");
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Bare".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &created.id).await);
    let refusal = rejected(handle.import_documents(&two_documents()).await);
    assert_eq!(refusal.code, SpokeRejectCode::NotAuthorized);
}
