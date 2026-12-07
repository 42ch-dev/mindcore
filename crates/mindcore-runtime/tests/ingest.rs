//! Public source-document import: ordinary UTF-8 text and metadata-free Markdown through the
//! existing document gate, read back byte-exactly, every byte shape surviving the canonical
//! envelope, and a revoked caller answered with the one fixed refusal.

use std::sync::Arc;

use mindcore_base::boundary::CallerId;
use mindcore_runtime::ingest::{DocumentImport, SourceDocument};
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::Mind;
use mindcore_spi::knowledge::DocumentRef;
use mindcore_spoke::entry::batch::{self, BatchIdentity, BatchState, DocumentItem, Family};
use mindcore_spoke::entry::split::SplitKnowledgePort;
use mindcore_spoke::entry::TenantRepos;
use mindcore_spoke::MindHistoryReads;
use mindcore_sqlite::{bind_caller, MindStore, RoutedKnowledgeStore, TenantAuthorities};
use serde_json::json;
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::{Principal, Scope};
use tempfile::TempDir;

const OWNER: &str = "caller_wren";
const TENANT: &str = "acme";
/// Ordinary prose: no metadata block, no heading, nothing the document grammar asks for.
const PLAIN: &str = "Hello world\nThis is plain text, not a canonical document.\n";
/// Markdown the grammar would refuse: no metadata block, and fence text the envelope must survive.
const MARKDOWN: &str =
    "# Notes\n\n- one\n- two\n\nSome *emphasis* and a [link](https://example.com).\n";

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
                bytes: PLAIN.to_owned(),
            },
            SourceDocument {
                entry_id: "spec.beta".to_owned(),
                bytes: MARKDOWN.to_owned(),
            },
        ],
    }
}

#[tokio::test]
async fn imports_plain_text_and_metadata_free_markdown_byte_exactly_after_reopen() {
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
            "the digest is over the original source bytes"
        );
    }

    let first = ok(fixture.handle.read_document("spec.alpha", 1).await);
    assert_eq!(first.entry_id, "spec.alpha");
    assert_eq!(first.version, 1);
    assert_eq!(first.bytes, PLAIN, "plain text comes back byte for byte");
    let second = ok(fixture.handle.read_document("spec.beta", 1).await);
    assert_eq!(
        second.bytes, MARKDOWN,
        "metadata-free Markdown comes back too"
    );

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
    assert_eq!(
        ok(reopened.read_document("spec.alpha", 1).await).bytes,
        PLAIN
    );
    assert_eq!(
        ok(reopened.read_document("spec.beta", 1).await).bytes,
        MARKDOWN
    );
}

#[tokio::test]
async fn every_byte_shape_survives_the_canonical_envelope() {
    let fixture = fixture().await;
    let shapes = [
        ("spec.empty".to_owned(), String::new()),
        ("spec.crlf".to_owned(), "one\r\ntwo\r\n".to_owned()),
        ("spec.cr".to_owned(), "one\rtwo\r".to_owned()),
        (
            "spec.unicode".to_owned(),
            "Grüße — 日本語 — 🎉\r\nsecond line\n".to_owned(),
        ),
        (
            "spec.fences".to_owned(),
            "```rust\nlet x = 1;  \n```\n\n~~~\ntilde fence\n~~~\n".to_owned(),
        ),
        ("spec.long".to_owned(), format!("{}\n", "x".repeat(200_000))),
    ];
    let import = DocumentImport {
        batch_id: "source-shapes".to_owned(),
        correction_round: 0,
        documents: shapes
            .iter()
            .map(|(entry_id, bytes)| SourceDocument {
                entry_id: entry_id.clone(),
                bytes: bytes.clone(),
            })
            .collect(),
    };

    let result = ok(fixture.handle.import_documents(&import).await);
    assert_eq!(result.receipt.state, BatchState::Committed);
    assert_eq!(result.documents.len(), shapes.len());
    for ((entry_id, bytes), admitted) in shapes.iter().zip(&result.documents) {
        assert_eq!(&admitted.entry_id, entry_id);
        assert_eq!(
            admitted.digest,
            blake3::hash(bytes.as_bytes()).to_hex().to_string()
        );
        assert_eq!(
            ok(fixture
                .handle
                .read_document(entry_id, admitted.version)
                .await)
            .bytes,
            *bytes,
            "the envelope restores {entry_id} exactly"
        );
    }
}

#[tokio::test]
async fn a_revoked_caller_gets_the_same_fixed_refusal_for_valid_and_malformed_input() {
    let fixture = fixture().await;
    let import = two_documents();
    ok(fixture.handle.import_documents(&import).await);

    // The Mind's owner grant is the only live grant; revoking it is the host's revocation.
    let revoked = sqlx::query(
        "UPDATE memory_grants SET revoked_at = '2026-12-08T00:00:00Z' WHERE space_id = ?",
    )
    .bind(&fixture.mind)
    .execute(&fixture.store.pool())
    .await
    .expect("revoke the owner grant");
    assert!(revoked.rows_affected() > 0, "a grant row was revoked");

    let expected = SpokeReject {
        code: SpokeRejectCode::NotAuthorized,
        message: "knowledge scope not authorized".to_owned(),
        details: None,
    };
    // A valid request, a malformed label and both reads answer the identical refusal: the live
    // grant is read before any request byte is interpreted.
    assert_eq!(
        rejected(fixture.handle.import_documents(&import).await),
        expected
    );
    let malformed = DocumentImport {
        batch_id: "source-malformed".to_owned(),
        correction_round: 0,
        documents: vec![SourceDocument {
            entry_id: "doc.alpha".to_owned(),
            bytes: PLAIN.to_owned(),
        }],
    };
    assert_eq!(
        rejected(fixture.handle.import_documents(&malformed).await),
        expected
    );
    assert_eq!(
        rejected(fixture.handle.read_document("spec.alpha", 1).await),
        expected
    );
    assert_eq!(
        rejected(fixture.handle.read_document("doc.alpha", 1).await),
        expected
    );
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
                bytes: PLAIN.to_owned(),
            },
            SourceDocument {
                entry_id: "spec.kept".to_owned(),
                bytes: MARKDOWN.to_owned(),
            },
        ],
    };

    let refusal = rejected(fixture.handle.import_documents(&invalid).await);
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
    assert_eq!(reason(&refusal), Some("BATCH_IDENTITY_INVALID"));
    assert_eq!(
        rejected(fixture.handle.read_document("spec.kept", 1).await).code,
        SpokeRejectCode::NotFound,
        "no item of a refused batch was published"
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
            bytes: PLAIN.to_owned(),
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

#[tokio::test]
async fn a_noncanonical_length_envelope_is_refused_on_read() {
    let fixture = fixture().await;
    let entry_id = "spec.envelope";
    ok(fixture
        .handle
        .import_documents(&DocumentImport {
            batch_id: "source-envelope".to_owned(),
            correction_round: 0,
            documents: vec![SourceDocument {
                entry_id: entry_id.to_owned(),
                bytes: "a".to_owned(),
            }],
        })
        .await);
    assert_eq!(
        ok(fixture.handle.read_document(entry_id, 1).await).bytes,
        "a",
        "the one-byte source reads back from the writer's envelope"
    );

    // The writer's own envelope for that source, read raw, with only its length token respelled:
    // `01` and `+1` parse to the same number but are not the canonical decimal the writer emits.
    let mut scope: Scope =
        serde_json::from_value(json!({ "scope_id": fixture.mind })).expect("the write scope");
    bind_caller(&mut scope, OWNER, TENANT, "in-process");
    let reads = MindHistoryReads::new(
        Arc::clone(fixture.repos.authorities()),
        Arc::clone(&fixture.repos),
    );
    let document = DocumentRef {
        collection: fixture.handle.row().knowledge.collection.clone(),
        entry_id: entry_id.to_owned(),
    };
    let canonical = String::from_utf8(ok(reads.history_scoped(&scope, &document, 1).await).bytes)
        .expect("the envelope is UTF-8");
    let authorities = Arc::clone(fixture.repos.authorities());
    let split = SplitKnowledgePort::new(
        Arc::clone(&authorities),
        Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities))),
        Arc::clone(&fixture.repos),
    );

    let mut head = 1;
    for token in ["01", "+1"] {
        let tampered = canonical.replace("length=1", &format!("length={token}"));
        assert_ne!(
            tampered, canonical,
            "the envelope names the one-byte length"
        );
        let identity = BatchIdentity {
            batch_id: format!("source-envelope-{token}"),
            family: Family::Documents,
            correction_round: 0,
        };
        let item = DocumentItem {
            item_id: entry_id.to_owned(),
            entry: ok(fixture.handle.knowledge_get(entry_id, None).await),
            collection: None,
            base: Some(head),
            bytes: Some(tampered.into_bytes()),
        };
        let receipt = ok(batch::documents(&split, &scope, &identity, &[item], None).await);
        assert_eq!(
            receipt.state,
            BatchState::Committed,
            "the gate pins the version whose length is {token}"
        );
        head += 1;
        assert_eq!(
            rejected(fixture.handle.read_document(entry_id, head).await),
            SpokeReject {
                code: SpokeRejectCode::InvalidInput,
                message: "the pinned document version is not a canonical source envelope"
                    .to_owned(),
                details: None,
            },
            "the version whose length is {token} is refused"
        );
    }
}
