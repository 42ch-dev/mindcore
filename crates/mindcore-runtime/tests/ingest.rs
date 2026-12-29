//! Public source-document import: ordinary UTF-8 text and metadata-free Markdown through the
//! existing document gate, read back byte-exactly, every byte shape surviving the canonical
//! envelope, and a revoked caller answered with the one fixed refusal.
//!
//! The ingest journal: deterministic lossless `utf8-lines-v1` chunks, an immutable manifest, the
//! same-id/different-manifest conflict, restart-safe status and a resume that re-reads the receipt
//! instead of naming a new document.
//!
//! The production run: extractor and reviewer checkpoints beside the journal, settlement through
//! the existing capture and review boundaries, one stable proposal identity per claim, and a
//! persisted report that accounts for every chunk and proposal.

use std::collections::BTreeSet;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_runtime::ingest::methodology::Methodology;
use mindcore_runtime::ingest::{
    methodology, source_identity, AdmittedDocument, DocumentImport, DocumentImportResult,
    IngestManifest, IngestProviders, IngestSource, PolicyBinding, PolicyDescriptor,
    ProposalOutcome, ProviderBinding, RoleBindingDescriptor, SourceDocument, SourceDocumentBytes,
    SourceDocumentInput, StartIngest, CHUNK_VERSION,
};
use mindcore_runtime::journal_dir;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::spoke::entry::batch::{
    self, BatchIdentity, BatchState, DocumentItem, Family,
};
use mindcore_runtime::spoke::entry::receipt::{self as receipts, Receipt};
use mindcore_runtime::spoke::entry::split::SplitKnowledgePort;
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_runtime::spoke::MindHistoryReads;
use mindcore_runtime::{Mind, Recall};
use mindcore_spi::knowledge::{DocumentRef, DocumentStore as _};
use mindcore_spi::{
    PolicyDecision, PolicyHook, Reasoner, SettlementDraft, SpiError, StructuredReasonRequest,
};
use mindcore_sqlite::ingest::{
    self as journal, IngestChunk, RunKey, StartOutcome, PERSPECTIVE_METHODOLOGY_VERSION,
    STATE_COMMITTED, STATE_COMPLETED, STATE_DECLARED, STATE_PARTIAL,
};
use mindcore_sqlite::{
    bind_caller, ConnectionHandle, MindStore, RoutedKnowledgeStore, TenantAuthorities,
};
use serde_json::{json, Value};
use spoke_operations::{jcs_sha256_hex, SpokeReject, SpokeRejectCode, SpokeResult};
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
    store_path: PathBuf,
    /// The authority root every handle was opened under: a cold reopen rebuilds them all from it.
    root: PathBuf,
    /// The journal medium every handle publishes settlements into.
    journal: PathBuf,
    /// The authority root's cache: a test that reproduces a crash window mutates the tenant's own
    /// rows through the connection the gate holds.
    authorities: Arc<TenantAuthorities>,
    repos: Arc<TenantRepos>,
    principal: Principal,
    mind: String,
    handle: Mind,
}

/// One activated tenant, one Mind owned by the caller, and its authenticated handle.
async fn fixture() -> Fixture {
    fixture_with(default_providers()).await
}

/// The same fixture with the collaborators one test binds, so the run executes against them.
async fn fixture_with(providers: IngestProviders) -> Fixture {
    let dir = TempDir::new().expect("temporary root");
    let root = dir.path().join("root");
    let authorities = Arc::new(ok(TenantAuthorities::open(root.clone()).await));
    let authority = ok(authorities.for_tenant(TENANT).await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant(TENANT).await);
    ok(mindcore_runtime::spoke::entry::activation::activate(&authority.connection).await);
    let store_path = authority.directory.join("authority.sqlite3");
    let store = MindStore::from_tenant(
        &authority,
        mindcore_runtime::HostServices::single_threaded(),
    );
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
    let journal = dir.path().join("journal");
    std::fs::create_dir_all(&journal).expect("the journal medium");
    let handle =
        ok(Mind::open_authenticated(&store, principal.clone(), created.id.as_str(), &repos).await)
            .with_journal_publisher(journal_dir(journal.clone()))
            .with_ingest_providers(providers);
    Fixture {
        _dir: dir,
        store,
        store_path,
        root,
        journal,
        authorities,
        repos,
        principal,
        mind: created.id.as_str().to_owned(),
        handle,
    }
}

/// A second handle over the same tenant, bound to `providers`: the caller a reopen answers, without
/// rebuilding the database.
async fn reopen_with(fixture: &Fixture, providers: IngestProviders) -> Mind {
    let handle = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        &fixture.mind,
        &fixture.repos,
    )
    .await);
    handle
        .with_journal_publisher(journal_dir(fixture.journal.clone()))
        .with_ingest_providers(providers)
}

/// One scripted role implementation with its own call counter.
type Handler = dyn Fn(&StructuredReasonRequest<'_>) -> Result<Value, SpiError> + Send + Sync;

struct MockReasoner {
    handler: Arc<Handler>,
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl Reasoner for MockReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        (self.handler)(&request)
    }
}

fn scripted(
    handler: impl Fn(&StructuredReasonRequest<'_>) -> Result<Value, SpiError> + Send + Sync + 'static,
) -> (Arc<dyn Reasoner>, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let reasoner: Arc<dyn Reasoner> = Arc::new(MockReasoner {
        handler: Arc::new(handler),
        calls: Arc::clone(&calls),
    });
    (reasoner, calls)
}

/// The extractor every test starts from: it claims nothing, so a run over it records nothing.
fn default_providers() -> IngestProviders {
    let (extractor, _) = scripted(|_| Ok(json!({ "claims": [] })));
    let (reviewer, _) = scripted(|_| Ok(json!({ "decisions": [] })));
    bindings(extractor, reviewer, Arc::new(AutoPolicy))
}

fn bindings(
    extractor: Arc<dyn Reasoner>,
    reviewer: Arc<dyn Reasoner>,
    policy: Arc<dyn PolicyHook>,
) -> IngestProviders {
    IngestProviders {
        extractor: ProviderBinding {
            descriptor: RoleBindingDescriptor {
                binding_id: "extractor".to_owned(),
                implementation: "reasoner.a".to_owned(),
            },
            reasoner: extractor,
        },
        reviewer: ProviderBinding {
            descriptor: RoleBindingDescriptor {
                binding_id: "reviewer".to_owned(),
                implementation: "reasoner.b".to_owned(),
            },
            reasoner: reviewer,
        },
        policy: PolicyBinding {
            descriptor: PolicyDescriptor {
                policy_id: "policy.default".to_owned(),
                mode: "auto_settle".to_owned(),
            },
            hook: policy,
        },
    }
}

struct AutoPolicy;

#[async_trait::async_trait]
impl PolicyHook for AutoPolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        Ok(PolicyDecision::AutoSettle)
    }
}

struct HoldPolicy;

#[async_trait::async_trait]
impl PolicyHook for HoldPolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        Ok(PolicyDecision::RequireHumanReview {
            reason: "the owner reviews production by hand".to_owned(),
        })
    }
}

/// A policy that records each decision it is asked for, so a resume can prove it decided nothing.
struct CountingPolicy {
    calls: Arc<AtomicUsize>,
    decision: PolicyDecision,
}

#[async_trait::async_trait]
impl PolicyHook for CountingPolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.decision.clone())
    }
}

fn payload(request: &StructuredReasonRequest<'_>) -> Value {
    serde_json::from_str(request.user_payload).expect("the role payload is JSON")
}

/// One extractor claim covering the whole chunk it was prompted with, in document-absolute bytes.
fn whole_chunk_claim(request: &StructuredReasonRequest<'_>) -> Value {
    let payload = payload(request);
    let document = &payload["document"];
    json!({
        "kind": "note",
        "content": { "text": payload["chunk_text"].as_str().unwrap_or_default().trim() },
        "anchor": {
            "chunk_id": document["chunk_id"],
            "byte_start": document["byte_start"],
            "byte_end": document["byte_end"],
        },
    })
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

fn pathless(bytes: &str) -> SourceDocumentInput {
    SourceDocumentInput {
        bytes: bytes.to_owned(),
        path: None,
    }
}

#[test]
fn equal_bytes_answer_one_source_identity() {
    let identity = source_identity(PLAIN);
    assert_eq!(
        identity,
        source_identity(PLAIN),
        "equal bytes answer one entry id and digest"
    );
    assert_eq!(
        identity.digest,
        blake3::hash(PLAIN.as_bytes()).to_hex().to_string(),
        "the digest is over the exact source bytes"
    );
    assert_eq!(
        identity.entry_id,
        format!("spec.{}", &identity.digest[..32]),
        "the entry id is the reserved label and the content digest's leading 128 bits"
    );
    assert!(
        identity.entry_id.len() <= 64,
        "the store caps an entry id at 64 bytes"
    );
    assert_ne!(
        source_identity(MARKDOWN).entry_id,
        identity.entry_id,
        "changed bytes are a new document"
    );
}

#[tokio::test]
async fn a_path_rides_in_the_anchor_and_a_pathless_import_keeps_the_existing_identity() {
    let fixture = fixture().await;
    let identity = source_identity(PLAIN);

    // The existing contract, unchanged: the caller names the derived id and sends no path.
    let existing = ok(fixture
        .handle
        .import_documents(&DocumentImport {
            batch_id: "source-identity".to_owned(),
            correction_round: 0,
            documents: vec![SourceDocument {
                entry_id: identity.entry_id.clone(),
                bytes: PLAIN.to_owned(),
            }],
        })
        .await);

    // The new contract without a path: the same request identity, receipt and document.
    let pathless_import = ok(fixture
        .handle
        .import_source_documents("source-identity", &[pathless(PLAIN)])
        .await);
    assert!(
        pathless_import.replayed,
        "the existing contract already wrote this receipt, so the new surface replays it"
    );
    assert_eq!(pathless_import.result.request_id, existing.request_id);
    assert_eq!(
        pathless_import.result.request_digest, existing.request_digest,
        "an absent path moves no declared digest"
    );
    assert_eq!(pathless_import.result.documents, existing.documents);
    assert_eq!(
        ok(fixture.handle.read_source(&identity.entry_id, 1).await).path,
        None,
        "an absent path answers no path"
    );

    // The same key and bytes through the new contract replay the retained receipt.
    let replay = ok(fixture
        .handle
        .import_source_documents("source-identity", &[pathless(PLAIN)])
        .await);
    assert!(replay.replayed, "the same terminal receipt is a replay");
    assert_eq!(
        replay.result, pathless_import.result,
        "a replay answers the same canonical result"
    );

    // A carried path is a display location on the anchor, not part of the entry id.
    let carried = source_identity(MARKDOWN);
    let written = ok(fixture
        .handle
        .import_source_documents(
            "source-path",
            &[SourceDocumentInput {
                bytes: MARKDOWN.to_owned(),
                path: Some("notes/plain.md".to_owned()),
            }],
        )
        .await);
    assert!(!written.replayed, "a new batch publishes");
    assert_eq!(written.result.receipt.state, BatchState::Committed);
    assert_eq!(written.result.documents.len(), 1);
    assert_eq!(written.result.documents[0].entry_id, carried.entry_id);
    assert_eq!(written.result.documents[0].digest, carried.digest);
    let pinned = ok(fixture.handle.read_source(&carried.entry_id, 1).await);
    assert_eq!(
        pinned.bytes, MARKDOWN,
        "the path never enters the pinned bytes"
    );
    assert_eq!(
        pinned.path.as_deref(),
        Some("notes/plain.md"),
        "the admitted path is readable back, not only echoed in the response"
    );
    assert_eq!(
        ok(fixture.handle.read_source(&identity.entry_id, 1).await).path,
        None,
        "a document imported without a path answers none"
    );

    // The path is part of the declared request: another path under the same key conflicts.
    assert_eq!(
        rejected(
            fixture
                .handle
                .import_source_documents(
                    "source-path",
                    &[SourceDocumentInput {
                        bytes: MARKDOWN.to_owned(),
                        path: Some("notes/other.md".to_owned()),
                    }],
                )
                .await
        )
        .code,
        SpokeRejectCode::IdempotencyConflict
    );
}

#[tokio::test]
async fn a_declared_path_survives_reopen_before_any_run_and_aliases_keep_the_first() {
    let fixture = fixture().await;
    let identity = source_identity(PLAIN);
    let aliases = [
        SourceDocumentInput {
            bytes: PLAIN.to_owned(),
            path: Some("notes/first.md".to_owned()),
        },
        SourceDocumentInput {
            bytes: PLAIN.to_owned(),
            path: Some("notes/copy.md".to_owned()),
        },
    ];

    // Equal bytes declared twice in one batch are one document; the first path is the admitted one.
    let imported = ok(fixture
        .handle
        .import_source_documents("source-alias", &aliases)
        .await);
    assert_eq!(imported.result.receipt.state, BatchState::Committed);
    assert_eq!(
        imported.result.documents.len(),
        1,
        "same content is one document"
    );
    assert_eq!(imported.result.documents[0].entry_id, identity.entry_id);

    // The read answers the path from the Mind's own record, with the same exact bytes.
    let read = ok(fixture.handle.read_source(&identity.entry_id, 1).await);
    assert_eq!(read.version, 1);
    assert_eq!(read.bytes, PLAIN);
    assert_eq!(
        read.path.as_deref(),
        Some("notes/first.md"),
        "the first declared path is the admitted one"
    );

    // The same identity and bytes replay the retained receipt and rewrite nothing.
    let replay = ok(fixture
        .handle
        .import_source_documents("source-alias", &aliases)
        .await);
    assert!(replay.replayed, "the alias batch replays its receipt");
    assert_eq!(replay.result, imported.result);

    // Closed and reopened before any run: the same path and bytes come back.
    drop(fixture.handle);
    let reopened = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        &fixture.mind,
        &fixture.repos,
    )
    .await)
    .with_journal_publisher(journal_dir(fixture.journal.clone()))
    .with_ingest_providers(default_providers());
    let after = ok(reopened.read_source(&identity.entry_id, 1).await);
    assert_eq!(after.version, 1);
    assert_eq!(after.bytes, PLAIN);
    assert_eq!(after.path.as_deref(), Some("notes/first.md"));

    // Another batch cannot replace the document, so it cannot replace its path either.
    assert_eq!(
        rejected(
            reopened
                .import_source_documents(
                    "source-alias-late",
                    &[SourceDocumentInput {
                        bytes: PLAIN.to_owned(),
                        path: Some("notes/late.md".to_owned()),
                    }],
                )
                .await,
        )
        .code,
        SpokeRejectCode::KnowledgeEntryAlreadyExists
    );
    assert_eq!(
        ok(reopened.read_source(&identity.entry_id, 1).await)
            .path
            .as_deref(),
        Some("notes/first.md"),
        "a refused alias leaves the first path in place"
    );
}

// A commit whose step 8 never ran — the crash window between the receipt and the metadata row —
// still answers the declared path after reopening, with no replay of the import. The row is
// durable in the receipt transaction itself, so step 8 is a fallback rather than the record.
#[tokio::test]
async fn an_interrupted_step_eight_answers_the_declared_path_after_reopen() {
    let fixture = fixture().await;
    let identity = source_identity(PLAIN);
    let gate_request_id = ok(BatchIdentity {
        batch_id: "source-interrupted".to_owned(),
        family: Family::Documents,
        correction_round: 0,
    }
    .request_id(&fixture.mind, ""));
    mindcore_runtime::spoke::entry::gate::skip_step_eight_for(&gate_request_id);

    let imported = ok(fixture
        .handle
        .import_source_documents(
            "source-interrupted",
            &[SourceDocumentInput {
                bytes: PLAIN.to_owned(),
                path: Some("notes/interrupted.md".to_owned()),
            }],
        )
        .await);
    assert_eq!(imported.result.receipt.state, BatchState::Committed);

    // Closed and reopened before any run, and the import is never resent.
    drop(fixture.handle);
    let reopened = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        &fixture.mind,
        &fixture.repos,
    )
    .await)
    .with_journal_publisher(journal_dir(fixture.journal.clone()))
    .with_ingest_providers(default_providers());
    let read = ok(reopened.read_source(&identity.entry_id, 1).await);
    assert_eq!(read.bytes, PLAIN);
    assert_eq!(
        read.path.as_deref(),
        Some("notes/interrupted.md"),
        "the receipt transaction kept the declared path with no step 8 and no replay"
    );
}

// The practical folder import is a batch of distinct documents. With step 8 skipped for the
// request, every declared path must already be durable in the transaction that makes the receipt
// terminal; a cold reopen with no replay answers both paths and both exact byte payloads.
#[tokio::test]
async fn a_batch_of_distinct_documents_keeps_every_path_without_step_eight_or_replay() {
    const FIRST: &str = "First document\nIts path is one of two.\n";
    const SECOND: &str = "Second document\nIts path is the other.\n";
    let fixture = fixture().await;
    let first = source_identity(FIRST);
    let second = source_identity(SECOND);
    let gate_request_id = ok(BatchIdentity {
        batch_id: "source-batch-durable".to_owned(),
        family: Family::Documents,
        correction_round: 0,
    }
    .request_id(&fixture.mind, ""));
    mindcore_runtime::spoke::entry::gate::skip_step_eight_for(&gate_request_id);

    let imported = ok(fixture
        .handle
        .import_source_documents(
            "source-batch-durable",
            &[
                SourceDocumentInput {
                    bytes: FIRST.to_owned(),
                    path: Some("notes/first.md".to_owned()),
                },
                SourceDocumentInput {
                    bytes: SECOND.to_owned(),
                    path: Some("notes/second.md".to_owned()),
                },
            ],
        )
        .await);
    assert_eq!(imported.result.receipt.state, BatchState::Committed);
    assert_eq!(imported.result.documents.len(), 2, "two distinct documents");

    // Closed and reopened before any run, and the import is never resent.
    drop(fixture.handle);
    let reopened = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        &fixture.mind,
        &fixture.repos,
    )
    .await)
    .with_journal_publisher(journal_dir(fixture.journal.clone()))
    .with_ingest_providers(default_providers());
    let one = ok(reopened.read_source(&first.entry_id, 1).await);
    assert_eq!(one.bytes, FIRST);
    assert_eq!(one.path.as_deref(), Some("notes/first.md"));
    let two = ok(reopened.read_source(&second.entry_id, 1).await);
    assert_eq!(two.bytes, SECOND);
    assert_eq!(two.path.as_deref(), Some("notes/second.md"));
}

// The public display path is relative and bounded: a value the contract cannot promise is refused
// before any byte is stored, and the pathless form stays byte-identical.
#[tokio::test]
async fn a_source_display_path_must_be_relative_and_bounded() {
    let fixture = fixture().await;
    let invalid = [
        "",
        "/notes/plain.md",
        "C:/notes/plain.md",
        "C:\\notes\\plain.md",
        "\\\\server\\share\\plain.md",
        "../plain.md",
        "notes/../plain.md",
        "./plain.md",
        "notes/./plain.md",
        "notes//plain.md",
        "notes/",
        "notes\\plain.md",
        "notes/plain\0.md",
        "notes/plain\t.md",
    ];
    for (index, path) in invalid.iter().enumerate() {
        let bytes = format!("Display path case {index}\n");
        let identity = source_identity(&bytes);
        let refused = rejected(
            fixture
                .handle
                .import_source_documents(
                    &format!("source-bad-path-{index}"),
                    &[SourceDocumentInput {
                        bytes,
                        path: Some((*path).to_owned()),
                    }],
                )
                .await,
        );
        assert_eq!(
            refused.code,
            SpokeRejectCode::InvalidInput,
            "case {index} {path:?}: {refused:?}"
        );
        assert!(
            refused
                .message
                .contains("the source display path is invalid"),
            "case {index} {path:?} is refused by the import guard: {}",
            refused.message
        );
        assert!(
            matches!(
                fixture.handle.read_source(&identity.entry_id, 1).await,
                SpokeResult::Reject(_)
            ),
            "case {index} stored no document"
        );
    }

    // One byte over the 1,024-byte bound.
    let long = format!("{}/plain.md", "a".repeat(1_020));
    let bytes = "Display path over the bound\n";
    let identity = source_identity(bytes);
    let refused = rejected(
        fixture
            .handle
            .import_source_documents(
                "source-long-path",
                &[SourceDocumentInput {
                    bytes: bytes.to_owned(),
                    path: Some(long),
                }],
            )
            .await,
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
    assert!(
        refused
            .message
            .contains("the source display path is invalid"),
        "{}",
        refused.message
    );
    assert!(matches!(
        fixture.handle.read_source(&identity.entry_id, 1).await,
        SpokeResult::Reject(_)
    ));

    // A relative multibyte nested path is a display path, and absence stays pathless.
    let nested = "资料/2024 年/会议纪要.md";
    let bytes = "Nested display path\n";
    let identity = source_identity(bytes);
    let imported = ok(fixture
        .handle
        .import_source_documents(
            "source-nested-path",
            &[SourceDocumentInput {
                bytes: bytes.to_owned(),
                path: Some(nested.to_owned()),
            }],
        )
        .await);
    assert_eq!(imported.result.receipt.state, BatchState::Committed);
    assert_eq!(
        ok(fixture.handle.read_source(&identity.entry_id, 1).await)
            .path
            .as_deref(),
        Some(nested)
    );
    let pathless = "Pathless display\n";
    let identity = source_identity(pathless);
    ok(fixture
        .handle
        .import_source_documents(
            "source-pathless-form",
            &[SourceDocumentInput {
                bytes: pathless.to_owned(),
                path: None,
            }],
        )
        .await);
    assert_eq!(
        ok(fixture.handle.read_source(&identity.entry_id, 1).await).path,
        None
    );
}

// A released claim is the crash-after-publish state a lease expiry leaves: the decision and heads
// are durable in Git, the receipt is unwritten, the intent is released, and the claim and metadata
// rows are gone. The same import, resent, settles from that proof, restores the claim, and answers
// both exact byte payloads and paths after a cold reopen.
#[tokio::test]
async fn a_released_claim_repairs_the_same_import_and_keeps_both_paths() {
    const FIRST: &str = "Released claim first\nThe decision is durable before the receipt.\n";
    const SECOND: &str = "Released claim second\nThe lease expiry left no claim row.\n";
    let fixture = fixture().await;
    let first = source_identity(FIRST);
    let second = source_identity(SECOND);
    let batch_id = "source-released-claim";
    let gate_request_id = ok(BatchIdentity {
        batch_id: batch_id.to_owned(),
        family: Family::Documents,
        correction_round: 0,
    }
    .request_id(&fixture.mind, ""));
    let documents = [
        SourceDocumentInput {
            bytes: FIRST.to_owned(),
            path: Some("notes/first.md".to_owned()),
        },
        SourceDocumentInput {
            bytes: SECOND.to_owned(),
            path: Some("notes/second.md".to_owned()),
        },
    ];
    let imported = ok(fixture
        .handle
        .import_source_documents(batch_id, &documents)
        .await);
    assert_eq!(imported.result.receipt.state, BatchState::Committed);

    // The crash state: the receipt was never written, the intent was released, and the claim and
    // metadata rows are gone.
    {
        let authority = ok(fixture.authorities.for_tenant(TENANT).await);
        let mut lease = authority
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        sqlx::query(
            "UPDATE write_intents SET state = 'released', receipt = NULL, outcomes = NULL \
             WHERE request_id = ?",
        )
        .bind(&gate_request_id)
        .execute(&mut *lease)
        .await
        .expect("the released intent");
        for entry_id in [&first.entry_id, &second.entry_id] {
            sqlx::query("DELETE FROM knowledge_claims WHERE entry_id = ?")
                .bind(entry_id)
                .execute(&mut *lease)
                .await
                .expect("the released claim");
            sqlx::query("DELETE FROM knowledge_entries WHERE entry_id = ?")
                .bind(entry_id)
                .execute(&mut *lease)
                .await
                .expect("the removed metadata row");
        }
    }

    // The same import, resent, settles from the decision's proof and restores the claim.
    let repaired = ok(fixture
        .handle
        .import_source_documents(batch_id, &documents)
        .await);
    assert_eq!(repaired.result.receipt.state, BatchState::Committed);

    // Closed and reopened before any run: both paths and both exact payloads come back.
    drop(fixture.handle);
    let reopened = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        &fixture.mind,
        &fixture.repos,
    )
    .await)
    .with_journal_publisher(journal_dir(fixture.journal.clone()))
    .with_ingest_providers(default_providers());
    let one = ok(reopened.read_source(&first.entry_id, 1).await);
    assert_eq!(one.bytes, FIRST);
    assert_eq!(one.path.as_deref(), Some("notes/first.md"));
    let two = ok(reopened.read_source(&second.entry_id, 1).await);
    assert_eq!(two.bytes, SECOND);
    assert_eq!(two.path.as_deref(), Some("notes/second.md"));
}

// A metadata write that fails inside the receipt transaction refuses the import: the caller is
// never told a path was admitted while its row is not durable. The refused batch stays repairable
// — the same import, resent after a cold reopen, commits and answers the declared path.
#[tokio::test]
async fn a_failed_i2_metadata_write_is_not_acknowledged_and_the_replay_keeps_the_path() {
    const DURABLE: &str = "Durability window\nA path is only durable with its row.\n";
    let fixture = fixture().await;
    let identity = source_identity(DURABLE);
    mindcore_sqlite::fail_document_metadata_write_for(&identity.entry_id);

    let refused = rejected(
        fixture
            .handle
            .import_source_documents(
                "source-durability",
                &[SourceDocumentInput {
                    bytes: DURABLE.to_owned(),
                    path: Some("notes/durability.md".to_owned()),
                }],
            )
            .await,
    );
    assert_eq!(refused.code, SpokeRejectCode::InternalError, "{refused:?}");

    // Closed and reopened: the refused import acknowledged nothing and left no path to read.
    drop(fixture.handle);
    let reopened = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        &fixture.mind,
        &fixture.repos,
    )
    .await)
    .with_journal_publisher(journal_dir(fixture.journal.clone()))
    .with_ingest_providers(default_providers());
    assert!(
        matches!(
            reopened.read_source(&identity.entry_id, 1).await,
            SpokeResult::Reject(_)
        ),
        "an import refused in I2 is not a readable document"
    );

    // The same import, resent, repairs the settlement and commits the declared path.
    let imported = ok(reopened
        .import_source_documents(
            "source-durability",
            &[SourceDocumentInput {
                bytes: DURABLE.to_owned(),
                path: Some("notes/durability.md".to_owned()),
            }],
        )
        .await);
    assert_eq!(imported.result.receipt.state, BatchState::Committed);
    assert_eq!(
        ok(reopened.read_source(&identity.entry_id, 1).await)
            .path
            .as_deref(),
        Some("notes/durability.md")
    );
}

#[tokio::test]
async fn an_import_losing_read_access_at_commit_replays_the_same_receipt() {
    let fixture = fixture().await;
    let batch = "source-read-loss";
    let documents = [
        SourceDocumentInput {
            bytes: PLAIN.to_owned(),
            path: Some("private/first.md".to_owned()),
        },
        pathless(MARKDOWN),
    ];
    let connection = fixture.store.connection();
    // Revoke in the receipt transaction so the very first path read sees the loss of access.
    sqlx::query(
        "CREATE TRIGGER revoke_on_commit AFTER UPDATE OF receipt ON write_intents \
         WHEN NEW.receipt = 'committed' BEGIN \
         UPDATE memory_grants SET revoked_at = NEW.updated_at WHERE principal_id = NEW.principal_id; \
         END",
    )
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("arm revocation at settlement");

    let import = || {
        fixture
            .handle
            .import_source_documents_with_paths(batch, &documents)
    };
    let lost = rejected(import().await);
    assert_eq!(lost.code, SpokeRejectCode::OutcomeUncertain);
    assert_eq!(reason(&lost), Some("IMPORT_COMMITTED_PATHS_UNAVAILABLE"));
    assert_eq!(
        lost.details.as_ref().expect("retry advice")["retry_class"],
        "uncertain"
    );
    assert!(!format!("{lost:?}").contains("private/first.md"));

    // A new call while revoked must not reveal even a retained receipt.
    let denied = rejected(import().await);
    assert_eq!(denied.code, SpokeRejectCode::NotAuthorized);
    assert_eq!(denied.details, None);
    sqlx::query("UPDATE memory_grants SET revoked_at = NULL WHERE principal_id = ?")
        .bind(OWNER)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("restore the grant");

    let request_id = ok(BatchIdentity {
        batch_id: batch.to_owned(),
        family: Family::Documents,
        correction_round: 0,
    }
    .request_id(&fixture.mind, ""));
    let held = ok(fixture
        .handle
        .document_write_receipt(&request_id, None)
        .await);
    assert!(matches!(held.receipt, Receipt::Committed(_)));
    let (replay, paths) = ok(import().await);
    assert!(replay.replayed);
    assert_eq!(replay.result.request_id, request_id);
    assert_eq!(Some(replay.result.request_digest), held.request_digest);
    assert_eq!(paths, [Some("private/first.md".to_owned()), None]);
    for (published, source) in replay.result.documents.iter().zip(&documents) {
        assert_eq!(published.entry_id, source_identity(&source.bytes).entry_id);
        assert_eq!(published.version, 1);
    }
}

#[tokio::test]
async fn a_path_stays_hidden_for_another_mind_an_absent_version_or_moved_bytes() {
    let fixture = fixture().await;
    let identity = source_identity(PLAIN);
    ok(fixture
        .handle
        .import_source_documents(
            "source-hidden",
            &[SourceDocumentInput {
                bytes: PLAIN.to_owned(),
                path: Some("notes/plain.md".to_owned()),
            }],
        )
        .await);

    // The matching version answers its path.
    assert_eq!(
        ok(fixture.handle.read_source(&identity.entry_id, 1).await)
            .path
            .as_deref(),
        Some("notes/plain.md")
    );

    // A version the document does not have reveals nothing.
    assert!(matches!(
        fixture.handle.read_source(&identity.entry_id, 2).await,
        SpokeResult::Reject(_)
    ));

    // Bytes moved under the same id are no longer the document the path was admitted for.
    let drifted_bytes = format!("{PLAIN}drift\n");
    ok(fixture
        .handle
        .write_document(
            &SourceDocument {
                entry_id: identity.entry_id.clone(),
                bytes: drifted_bytes.clone(),
            },
            Some(1),
            "req-drift",
        )
        .await);
    let drifted = ok(fixture.handle.read_source(&identity.entry_id, 2).await);
    assert_eq!(drifted.bytes, drifted_bytes);
    assert_eq!(
        drifted.path, None,
        "a version whose bytes moved answers no path"
    );
    assert_eq!(
        ok(fixture.handle.read_source(&identity.entry_id, 1).await)
            .path
            .as_deref(),
        Some("notes/plain.md"),
        "the version the path was admitted for keeps it"
    );

    // A replay is pinned to the original commit, not the new head at the same id.
    let (replay, paths) = ok(fixture
        .handle
        .import_source_documents_with_paths(
            "source-hidden",
            &[SourceDocumentInput {
                bytes: PLAIN.to_owned(),
                path: Some("notes/plain.md".to_owned()),
            }],
        )
        .await);
    assert!(replay.replayed);
    assert_eq!(paths[0].as_deref(), Some("notes/plain.md"));

    // Another Mind holds no record of the document, so the path cannot be reached there.
    let other = ok(minds::create(
        &fixture.store,
        &CreateMind {
            mind_id: Some(MindId::new("mind-other")),
            display_name: Some("Other".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let other_handle = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        other.id.as_str(),
        &fixture.repos,
    )
    .await);
    assert!(
        matches!(
            other_handle.read_source(&identity.entry_id, 1).await,
            SpokeResult::Reject(_)
        ),
        "another Mind cannot read the document or its path"
    );
}

/// One chunk of one pinned document, in the journal's declared state.
fn journal_chunk(document_id: &str, version: u64, ordinal: u32) -> IngestChunk {
    let start = u64::from(ordinal) * 10;
    IngestChunk {
        chunk_id: format!("{document_id}.{version}.{ordinal}"),
        document_id: document_id.to_owned(),
        version,
        ordinal,
        start,
        end: start + 10,
        digest: "a".repeat(64),
        state: STATE_DECLARED.to_owned(),
        extractor_digest: None,
        reviewer_digest: None,
        reason: None,
    }
}

/// One perspective manifest over the pinned sources a run reads.
fn perspective_manifest(sources: &[(&str, u64, &str)]) -> Value {
    json!({
        "request_id": "source-identities",
        "request_digest": "a".repeat(64),
        "intent": "read the source",
        "subject_id": "subject-identities",
        "methodology_version": PERSPECTIVE_METHODOLOGY_VERSION,
        "extractor": {"binding_id": "extractor", "implementation": "reasoner.a"},
        "reviewer": {"binding_id": "reviewer", "implementation": "reasoner.b"},
        "settlement_policy": {"policy_id": "policy.default", "mode": "auto_settle"},
        "concurrency": 1,
        "chunk_version": "utf8-lines-v1",
        "sources": sources
            .iter()
            .map(|(document_id, version, digest)| json!({
                "document_id": document_id,
                "version": version,
                "digest": digest,
            }))
            .collect::<Vec<_>>(),
    })
}

async fn start_perspective_run(
    fixture: &Fixture,
    run_id: &str,
    sources: &[(&str, u64, &str)],
    chunks: Vec<IngestChunk>,
) -> Vec<IngestChunk> {
    let manifest = perspective_manifest(sources);
    match journal::start_exclusive(
        &fixture.store.connection(),
        &fixture.mind,
        OWNER,
        run_id,
        &manifest,
        &"b".repeat(64),
        chunks,
    )
    .await
    {
        SpokeResult::Ok(StartOutcome::Created(run)) => run.chunks,
        other => panic!("the perspective run did not start: {other:?}"),
    }
}

async fn settle_chunks(fixture: &Fixture, run_id: &str, chunks: &[IngestChunk], state: &str) {
    let key = RunKey {
        space_id: &fixture.mind,
        requester: OWNER,
        run_id,
    };
    for chunk in chunks {
        ok(journal::set_chunk_state(
            &fixture.store.connection(),
            key,
            &chunk.chunk_id,
            state,
            None,
        )
        .await);
    }
}

async fn finish_run(fixture: &Fixture, run_id: &str, state: &str) {
    let key = RunKey {
        space_id: &fixture.mind,
        requester: OWNER,
        run_id,
    };
    ok(journal::finish(&fixture.store.connection(), key, state, &json!({})).await);
}

// The batch projection over source contents: a source this Mind never admitted is absent, an
// admitted one is present, and only a finished perspective run whose manifest pinned exactly these
// bytes and whose every chunk settled reports it analyzed. The states below are created through
// the real journal, not by asserting a decision table.
#[tokio::test]
async fn source_identities_report_presence_and_only_finished_settled_analysis() {
    let fixture = fixture().await;
    let plain = source_identity(PLAIN);
    let markdown = source_identity(MARKDOWN);
    let sources = [pathless(PLAIN), pathless(MARKDOWN)];

    // An authorized empty batch is a read like any other: it answers empty, with no presence or
    // journal work to do.
    assert!(
        ok(fixture.handle.source_identities(&[]).await).is_empty(),
        "an authorized empty batch answers an empty list"
    );

    // Unseen: neither content is in this Mind, and neither has been analyzed.
    let unseen = ok(fixture.handle.source_identities(&sources).await);
    assert_eq!(unseen.len(), 2);
    for (view, identity) in unseen.iter().zip([&plain, &markdown]) {
        assert_eq!(view.entry_id, identity.entry_id);
        assert_eq!(view.digest, identity.digest);
        assert!(!view.present, "an unseen source is absent");
        assert!(!view.analyzed, "an unseen source was never analyzed");
    }

    // Admitted, before any run: present, not analyzed.
    let imported = ok(fixture
        .handle
        .import_source_documents("source-identities-import", &sources)
        .await);
    assert_eq!(imported.result.receipt.state, BatchState::Committed);
    let present = ok(fixture.handle.source_identities(&sources).await);
    assert!(present.iter().all(|view| view.present));
    assert!(
        present.iter().all(|view| !view.analyzed),
        "presence alone is not analysis"
    );

    // An unfinished run whose chunks are not settled: still not analyzed, even after the run is
    // terminated as partial with one chunk left behind.
    let incomplete = start_perspective_run(
        &fixture,
        "run-incomplete",
        &[(markdown.entry_id.as_str(), 1, markdown.digest.as_str())],
        vec![
            journal_chunk(&markdown.entry_id, 1, 0),
            journal_chunk(&markdown.entry_id, 1, 1),
        ],
    )
    .await;
    settle_chunks(
        &fixture,
        "run-incomplete",
        &incomplete[..1],
        STATE_COMMITTED,
    )
    .await;
    finish_run(&fixture, "run-incomplete", STATE_PARTIAL).await;
    let partial = ok(fixture.handle.source_identities(&sources).await);
    assert!(
        !partial[1].analyzed,
        "a document with an unsettled chunk is not analyzed"
    );

    // A finished run that settled every chunk of this exact pin: analyzed.
    let settled = start_perspective_run(
        &fixture,
        "run-settled",
        &[(markdown.entry_id.as_str(), 1, markdown.digest.as_str())],
        vec![journal_chunk(&markdown.entry_id, 1, 0)],
    )
    .await;
    settle_chunks(&fixture, "run-settled", &settled, STATE_COMMITTED).await;
    finish_run(&fixture, "run-settled", STATE_COMPLETED).await;
    let analyzed = ok(fixture.handle.source_identities(&sources).await);
    assert!(
        analyzed[1].analyzed,
        "a finished run settled the pinned document in full"
    );
    assert!(!analyzed[0].analyzed, "another document stays unanalyzed");

    // A finished run that pinned other bytes under the same document id cannot mark it analyzed.
    let wrong_digest = "f".repeat(64);
    let wrong_pin = start_perspective_run(
        &fixture,
        "run-wrong-pin",
        &[(plain.entry_id.as_str(), 1, wrong_digest.as_str())],
        vec![journal_chunk(&plain.entry_id, 1, 0)],
    )
    .await;
    settle_chunks(&fixture, "run-wrong-pin", &wrong_pin, STATE_COMMITTED).await;
    finish_run(&fixture, "run-wrong-pin", STATE_COMPLETED).await;
    let mismatched = ok(fixture.handle.source_identities(&[pathless(PLAIN)]).await);
    assert!(
        !mismatched[0].analyzed,
        "a different pinned digest is not this content's analysis"
    );

    // A run whose manifest names no source for the chunk's document is a missing pin, not a match.
    let missing_pin = start_perspective_run(
        &fixture,
        "run-missing-pin",
        &[],
        vec![journal_chunk(&plain.entry_id, 1, 0)],
    )
    .await;
    settle_chunks(&fixture, "run-missing-pin", &missing_pin, STATE_COMMITTED).await;
    finish_run(&fixture, "run-missing-pin", STATE_COMPLETED).await;
    assert!(
        !ok(fixture.handle.source_identities(&[pathless(PLAIN)]).await)[0].analyzed,
        "a run that pinned no such source analyzed nothing"
    );

    // A v1 run that settled the same document is not the perspective contract's analysis.
    let v1_manifest = json!({
        "request_id": "source-identities-v1",
        "methodology_version": "mindcore-source-memory-v1",
        "sources": [{
            "document_id": plain.entry_id,
            "version": 1,
            "digest": plain.digest,
        }],
    });
    ok(journal::start(
        &fixture.store.connection(),
        &fixture.mind,
        OWNER,
        "run-v1",
        &v1_manifest,
        &"c".repeat(64),
        vec![journal_chunk(&plain.entry_id, 1, 0)],
    )
    .await);
    let v1_chunks = vec![journal_chunk(&plain.entry_id, 1, 0)];
    settle_chunks(&fixture, "run-v1", &v1_chunks, STATE_COMMITTED).await;
    finish_run(&fixture, "run-v1", STATE_COMPLETED).await;
    assert!(
        !ok(fixture.handle.source_identities(&[pathless(PLAIN)]).await)[0].analyzed,
        "an arbitrary v1 run is not the perspective analysis"
    );

    // Another Mind never sees this Mind's sources, even with identical bytes.
    let other = ok(minds::create(
        &fixture.store,
        &CreateMind {
            mind_id: Some(MindId::new("mind-source-identities")),
            display_name: Some("Other".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let other_handle = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        other.id.as_str(),
        &fixture.repos,
    )
    .await);
    let elsewhere = ok(other_handle.source_identities(&[pathless(MARKDOWN)]).await);
    assert_eq!(elsewhere.len(), 1);
    assert!(!elsewhere[0].present, "another Mind holds no document");
    assert!(!elsewhere[0].analyzed, "another Mind holds no analysis");

    // The projection is durable and deterministic across a close and reopen.
    drop(fixture.handle);
    let reopened = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        &fixture.mind,
        &fixture.repos,
    )
    .await);
    let stable = ok(reopened.source_identities(&sources).await);
    assert_eq!(stable, analyzed);
}

const VISITOR: &str = "caller_visitor";

/// Rewrites the document metadata row's disclosure so a test can model a per-entry hidden
/// document: an `owner-private` row is visible only to its named owner.
async fn set_metadata_disclosure(
    connection: &ConnectionHandle,
    collection: &str,
    entry_id: &str,
    disclosure: Option<&str>,
    owner: Option<&str>,
) {
    let payload: String = sqlx::query_scalar(
        "SELECT payload FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("the metadata payload");
    let mut entry: Value = serde_json::from_str(&payload).expect("the metadata entry");
    entry["disclosure"] = disclosure.map(|value| json!(value)).unwrap_or(Value::Null);
    entry["owner"] = owner.map(|value| json!(value)).unwrap_or(Value::Null);
    sqlx::query(
        "UPDATE knowledge_entries SET payload = ?, updated_at = ? \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(entry.to_string())
    .bind("2026-12-14T00:00:00Z")
    .bind(collection)
    .bind(entry_id)
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("the rewritten metadata row");
}

// The analysis bit is answered only for content the caller may currently see: a document hidden
// from a principal holding the Mind's `knowledge_read` answers exactly like content that does not
// exist, and a hidden candidate never reaches the journal read. A visible document answers the
// document-level bit even to a non-requester, and the answer names no run or requester.
#[tokio::test]
async fn source_identities_never_expose_analysis_of_a_document_the_caller_cannot_see() {
    let fixture = fixture().await;
    let identity = source_identity(PLAIN);
    let collection = fixture.handle.row().knowledge.collection.clone();
    ok(fixture
        .handle
        .import_source_documents("source-hidden-analysis", &[pathless(PLAIN)])
        .await);
    let settled = start_perspective_run(
        &fixture,
        "run-hidden-analysis",
        &[(identity.entry_id.as_str(), 1, identity.digest.as_str())],
        vec![journal_chunk(&identity.entry_id, 1, 0)],
    )
    .await;
    settle_chunks(&fixture, "run-hidden-analysis", &settled, STATE_COMMITTED).await;
    finish_run(&fixture, "run-hidden-analysis", STATE_COMPLETED).await;

    // The owner sees the exact-content document and its settled analysis.
    let owner_view = ok(fixture.handle.source_identities(&[pathless(PLAIN)]).await);
    assert!(owner_view[0].present);
    assert!(owner_view[0].analyzed);

    // A second real principal holds only `knowledge_read` on the same Mind.
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES (?, ?, NULL, ?, '[\"knowledge_read\"]', '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind("grt_hidden_analysis_visitor")
    .bind(&fixture.mind)
    .bind(VISITOR)
    .bind("2026-12-14T00:00:00Z")
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("the visitor's read grant");
    let visitor_principal: Principal = serde_json::from_value(json!({
        "principal_id": VISITOR,
        "extensions": {"mindcore": {"tenant": TENANT}},
    }))
    .expect("the visitor principal");
    let visitor = ok(Mind::open_authenticated(
        &fixture.store,
        visitor_principal,
        &fixture.mind,
        &fixture.repos,
    )
    .await);

    // Hidden from the visitor: false/false, identical to content this Mind never stored.
    set_metadata_disclosure(
        &fixture.store.connection(),
        &collection,
        &identity.entry_id,
        Some("owner-private"),
        Some(OWNER),
    )
    .await;
    let hidden = ok(visitor
        .source_identities(&[pathless(PLAIN), pathless("never imported content\n")])
        .await);
    assert_eq!(hidden.len(), 2);
    assert!(
        !hidden[0].present && !hidden[0].analyzed,
        "a hidden document answers present=false and analyzed=false"
    );
    assert_eq!(
        (hidden[0].present, hidden[0].analyzed),
        (hidden[1].present, hidden[1].analyzed),
        "a hidden document is indistinguishable from an unseen one"
    );
    assert!(
        matches!(
            visitor.read_source_at(&identity.entry_id, None).await,
            SpokeResult::Reject(_)
        ),
        "the hidden document's bytes are not readable either"
    );
    // The owner still sees the same document and its analysis.
    let owner_again = ok(fixture.handle.source_identities(&[pathless(PLAIN)]).await);
    assert!(owner_again[0].present && owner_again[0].analyzed);

    // Visible to the visitor (a non-requester): the settled bit is document-level, and the answer
    // carries no run id, requester or chunk identity.
    set_metadata_disclosure(
        &fixture.store.connection(),
        &collection,
        &identity.entry_id,
        None,
        None,
    )
    .await;
    let visible = ok(visitor.source_identities(&[pathless(PLAIN)]).await);
    assert!(visible[0].present);
    assert!(
        visible[0].analyzed,
        "a visible shared document keeps the requester-independent settled bit"
    );
    let encoded = serde_json::to_value(&visible[0]).expect("the view encodes");
    let mut keys: Vec<&str> = encoded
        .as_object()
        .expect("a view object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["analyzed", "digest", "entry_id", "present"],
        "the projection never names a run or another requester"
    );

    // A retired disclosure record hides the document again, for the owner as well.
    sqlx::query(
        "UPDATE knowledge_entries SET revoked_at = ? WHERE collection = ? AND entry_id = ?",
    )
    .bind("2026-12-14T00:00:00Z")
    .bind(&collection)
    .bind(&identity.entry_id)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("the retired metadata row");
    for handle in [&fixture.handle, &visitor] {
        let retired = ok(handle.source_identities(&[pathless(PLAIN)]).await);
        assert!(
            !retired[0].present && !retired[0].analyzed,
            "a retired disclosure record reveals no analysis"
        );
    }
    // A retired document is not a readable pathless document, even for the original writer.
    let hidden = rejected(
        fixture
            .handle
            .import_source_documents_with_paths("source-hidden-analysis", &[pathless(PLAIN)])
            .await,
    );
    assert_eq!(hidden.code, SpokeRejectCode::OutcomeUncertain);
    assert_eq!(reason(&hidden), Some("IMPORT_COMMITTED_PATHS_UNAVAILABLE"));
    sqlx::query(
        "UPDATE knowledge_entries SET revoked_at = NULL WHERE collection = ? AND entry_id = ?",
    )
    .bind(&collection)
    .bind(&identity.entry_id)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("the restored metadata row");

    // The tombstone state the gate reconciles to: a deleted head carries no metadata row (the
    // reconcile removes it), so neither caller learns its analysis even though the journal still
    // holds the settled run. The public delete needs the scoped serving composition, which this
    // fixture does not build; the observable post-reconcile state is the row's removal.
    sqlx::query("DELETE FROM knowledge_entries WHERE collection = ? AND entry_id = ?")
        .bind(&collection)
        .bind(&identity.entry_id)
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("the tombstone's removed metadata row");
    for handle in [&fixture.handle, &visitor] {
        let deleted = ok(handle.source_identities(&[pathless(PLAIN)]).await);
        assert!(
            !deleted[0].present && !deleted[0].analyzed,
            "a tombstoned document reveals no analysis"
        );
    }
    let pins = [journal::SourcePin {
        document_id: identity.entry_id.as_str(),
        digest: identity.digest.as_str(),
    }];
    let still_settled = ok(journal::analyzed_sources(
        &fixture.store.connection(),
        &fixture.mind,
        PERSPECTIVE_METHODOLOGY_VERSION,
        &pins,
    )
    .await);
    assert!(
        still_settled.contains(&identity.entry_id),
        "the journal still holds the settled run; only the disclosure boundary hides it"
    );
}

// An authorized empty batch answers empty without touching the ingest journal, while a nonempty
// batch that has a present document does need it. Renaming the journal table proves the difference:
// the empty answer survives, the analyzed lookup does not.
#[tokio::test]
async fn an_authorized_empty_identity_batch_runs_no_journal_query() {
    let fixture = fixture().await;
    ok(fixture
        .handle
        .import_source_documents("source-empty-batch", &[pathless(PLAIN)])
        .await);

    sqlx::query("ALTER TABLE ingest_runs RENAME TO ingest_runs_offline")
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("the journal table is unavailable");

    assert!(
        ok(fixture.handle.source_identities(&[]).await).is_empty(),
        "the empty batch answers without the journal"
    );
    assert_eq!(
        rejected(fixture.handle.source_identities(&[pathless(PLAIN)]).await).code,
        SpokeRejectCode::InternalError,
        "a present document's analysis lookup does need the journal"
    );

    sqlx::query("ALTER TABLE ingest_runs_offline RENAME TO ingest_runs")
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("the journal table is restored");
    let restored = ok(fixture.handle.source_identities(&[pathless(PLAIN)]).await);
    assert!(restored[0].present);
    assert!(!restored[0].analyzed);
}

// A frozen Mind keeps its read semantics: the identity projection and the current read still
// answer, because freezing gates mutations rather than the reads that describe them.
#[tokio::test]
async fn source_identities_and_the_current_read_stay_reads_on_a_frozen_mind() {
    let fixture = fixture().await;
    let identity = source_identity(PLAIN);
    ok(fixture
        .handle
        .import_source_documents("source-frozen", &[pathless(PLAIN)])
        .await);
    sqlx::query("UPDATE memory_spaces SET status = 'frozen' WHERE space_id = ?")
        .bind(&fixture.mind)
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("freeze the Mind's space");

    let frozen = ok(fixture.handle.source_identities(&[pathless(PLAIN)]).await);
    assert!(
        frozen[0].present,
        "the frozen Mind still holds the document"
    );
    assert!(!frozen[0].analyzed, "no perspective run settled it");
    let current = ok(fixture
        .handle
        .read_source_at(&identity.entry_id, None)
        .await);
    assert_eq!(current.version, 1);
    assert_eq!(current.bytes, PLAIN);
}

// The current-version read resolves the real authorized head and then takes the same pinned path
// and byte-integrity checks; a named version still answers exactly that version.
#[tokio::test]
async fn a_source_read_without_a_version_resolves_the_actual_head() {
    let fixture = fixture().await;
    let identity = source_identity(PLAIN);
    ok(fixture
        .handle
        .import_source_documents(
            "source-current",
            &[SourceDocumentInput {
                bytes: PLAIN.to_owned(),
                path: Some("notes/current.md".to_owned()),
            }],
        )
        .await);

    let current = ok(fixture
        .handle
        .read_source_at(&identity.entry_id, None)
        .await);
    assert_eq!(
        current.version, 1,
        "the head of a fresh import is version one"
    );
    assert_eq!(current.bytes, PLAIN);
    assert_eq!(current.path.as_deref(), Some("notes/current.md"));

    // A later version moves the head; the unnamed read follows it and the named one does not.
    let drifted = format!("{PLAIN}later\n");
    ok(fixture
        .handle
        .write_document(
            &SourceDocument {
                entry_id: identity.entry_id.clone(),
                bytes: drifted.clone(),
            },
            Some(1),
            "req-current-drift",
        )
        .await);
    let head = ok(fixture
        .handle
        .read_source_at(&identity.entry_id, None)
        .await);
    assert_eq!(head.version, 2);
    assert_eq!(head.bytes, drifted);
    assert_eq!(
        ok(fixture.handle.read_source(&identity.entry_id, 1).await).bytes,
        PLAIN,
        "the named version still answers its own immutable bytes"
    );

    // The current answer is the real head after a cold reopen, not a remembered value.
    drop(fixture.handle);
    let reopened = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        &fixture.mind,
        &fixture.repos,
    )
    .await);
    let reopened_head = ok(reopened.read_source_at(&identity.entry_id, None).await);
    assert_eq!(reopened_head.version, 2);
    assert_eq!(reopened_head.bytes, drifted);

    // An absent document answers the same not-found as an absent named version.
    assert_eq!(
        rejected(reopened.read_source_at("spec.absent", None).await).code,
        SpokeRejectCode::NotFound
    );
}

// The v1 result structs keep the fields and the encoding they always had: a caller's own literal
// with the members this crate has always declared compiles, and a read or import answer carries no
// display member of its own.
#[test]
fn the_v1_public_struct_literals_keep_their_shape() {
    let document = AdmittedDocument {
        entry_id: "spec.notes".to_owned(),
        version: 1,
        commit: "0".repeat(40),
        digest: "a".repeat(64),
    };
    assert_eq!(
        serde_json::to_value(&document).expect("the admitted document encodes"),
        json!({
            "entry_id": "spec.notes",
            "version": 1,
            "commit": "0".repeat(40),
            "digest": "a".repeat(64),
        }),
        "the admitted document answers exactly its v1 members"
    );
    let bytes = SourceDocumentBytes {
        entry_id: "spec.notes".to_owned(),
        version: 1,
        bytes: "Hello\n".to_owned(),
    };
    assert_eq!(
        serde_json::to_value(&bytes).expect("the pinned bytes encode"),
        json!({"entry_id": "spec.notes", "version": 1, "bytes": "Hello\n"}),
        "the pinned-bytes answer is exactly its v1 members"
    );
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

    // The receipt lookup is keyed by the caller's own request id and answers the outcomes that id
    // committed.
    let documents = ok(fixture.repos.for_tenant(TENANT).await);
    match ok(receipts::receipt(
        &fixture.store.connection(),
        &documents,
        fixture.handle.row().knowledge.collection.as_str(),
        OWNER,
        &result.request_id,
    )
    .await)
    {
        Receipt::Committed(outcomes) => {
            let published: BTreeSet<&str> = outcomes
                .iter()
                .filter(|outcome| outcome.published)
                .map(|outcome| outcome.entry_id.as_str())
                .collect();
            assert_eq!(published, BTreeSet::from(["spec.alpha", "spec.beta"]));
        }
        other => panic!("the committed import answers its own receipt: {other:?}"),
    }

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

    let refused = rejected(
        fixture
            .handle
            .import_documents(&DocumentImport {
                batch_id: "source-empty".to_owned(),
                correction_round: 0,
                documents: vec![SourceDocument {
                    entry_id: "spec.empty".to_owned(),
                    bytes: String::new(),
                }],
            })
            .await,
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        refused
            .details
            .as_ref()
            .and_then(|details| details.get("code"))
            .and_then(Value::as_str),
        Some("WRITE_LINT_FAILED"),
        "a blank document is refused by the unified Write Lint boundary: {refused:?}"
    );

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
    let hidden = source_identity(MARKDOWN);
    ok(fixture
        .handle
        .import_source_documents(
            "source-revoked-path",
            &[SourceDocumentInput {
                bytes: MARKDOWN.to_owned(),
                path: Some("notes/revoked.md".to_owned()),
            }],
        )
        .await);
    assert_eq!(
        ok(fixture.handle.read_source(&hidden.entry_id, 1).await)
            .path
            .as_deref(),
        Some("notes/revoked.md")
    );

    // The Mind's owner grant is the only live grant; revoking it is the host's revocation.
    let revoked = sqlx::query(
        "UPDATE memory_grants SET revoked_at = '2026-12-08T00:00:00Z' WHERE space_id = ?",
    )
    .bind(&fixture.mind)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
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
    assert_eq!(
        rejected(fixture.handle.read_source(&hidden.entry_id, 1).await),
        expected,
        "a denied read reveals no path"
    );
    assert_eq!(
        rejected(fixture.handle.read_source_at(&hidden.entry_id, None).await),
        expected,
        "a denied current read reveals no version, path or bytes"
    );
    assert_eq!(
        rejected(
            fixture
                .handle
                .source_identities(&[pathless(MARKDOWN)])
                .await
        ),
        expected,
        "a denied identity batch reveals no presence or analysis"
    );
    assert_eq!(
        rejected(fixture.handle.source_identities(&[]).await),
        expected,
        "an empty batch is authorized before it answers empty"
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
    assert_eq!(
        rejected(handle.source_identities(&[]).await).code,
        SpokeRejectCode::NotAuthorized,
        "an empty identity batch without the authenticated composition is refused"
    );
    assert_eq!(
        rejected(handle.source_identities(&[pathless(PLAIN)]).await).code,
        SpokeRejectCode::NotAuthorized,
        "a nonempty identity batch without the authenticated composition is refused too"
    );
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

fn run_request(run_id: &str, import: DocumentImportResult, intent: &str) -> StartIngest {
    StartIngest {
        run_id: run_id.to_owned(),
        import,
        intent: intent.to_owned(),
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
        concurrency: NonZeroUsize::new(1).expect("one worker"),
    }
}

/// A run id is a caller-chosen handle: 1 to 128 bytes with no control characters. Every public
/// entry point refuses an out-of-domain id with the same fixed shape before it reads a receipt,
/// writes a row or echoes the id back.
#[tokio::test]
async fn every_ingest_entry_point_refuses_an_invalid_run_id_before_any_work() {
    let fixture = fixture().await;
    let imported = ok(fixture.handle.import_documents(&two_documents()).await);
    let fixed = SpokeReject {
        code: SpokeRejectCode::InvalidInput,
        message: "run_id must be 1 to 128 bytes with no control characters".to_owned(),
        details: None,
    };
    let overlong = "r".repeat(129);
    for run_id in [
        "",
        overlong.as_str(),
        "run\nnewline",
        "run\ttab",
        "run\u{7}bell",
    ] {
        assert_eq!(
            rejected(
                fixture
                    .handle
                    .start_ingest(&run_request(run_id, imported.clone(), "Never."))
                    .await
            ),
            fixed,
            "start refuses {run_id:?}"
        );
        assert_eq!(
            rejected(fixture.handle.ingest_status(run_id).await),
            fixed,
            "status refuses {run_id:?}"
        );
        assert_eq!(
            rejected(fixture.handle.resume_ingest(run_id).await),
            fixed,
            "resume refuses {run_id:?}"
        );
    }
    let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ingest_runs")
        .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("the journal row count");
    assert_eq!(runs, 0, "an invalid id writes no run row");

    // Both ends of the accepted domain are journaled and read back through the same entry points.
    let longest = "r".repeat(128);
    for run_id in ["r", longest.as_str()] {
        let started = ok(fixture
            .handle
            .start_ingest(&run_request(run_id, imported.clone(), "Accepted."))
            .await);
        assert_eq!(
            started.state, "completed",
            "an accepted id journals and executes the run: {started:?}"
        );
        assert_eq!(ok(fixture.handle.ingest_status(run_id).await), started);
        assert_eq!(ok(fixture.handle.resume_ingest(run_id).await), started);
    }
}

/// Q02: a panicking role call is caught at the call's own boundary and answered as the phase's
/// join failure, never as an unwind through the import.
#[tokio::test]
async fn a_panicking_extractor_is_the_join_failure_refusal() {
    let (extractor, _) =
        scripted(|_| -> Result<Value, SpiError> { panic!("the extractor panicked") });
    let (reviewer, _) = scripted(|_| Ok(json!({ "decisions": [] })));
    let fixture = fixture_with(bindings(extractor, reviewer, Arc::new(AutoPolicy))).await;
    let imported = ok(fixture.handle.import_documents(&two_documents()).await);
    let refused = rejected(
        fixture
            .handle
            .start_ingest(&run_request("run-panic", imported, "Never."))
            .await,
    );
    assert_eq!(refused.code, SpokeRejectCode::InternalError);
    assert_eq!(
        refused.message,
        "a role call failed to join: the role call panicked"
    );
}

/// A gated extractor: the first call reports it entered, then blocks until the test releases it,
/// and never longer than [`GATE_TIMEOUT`]. An expired deadline is recorded and answered as a
/// provider error, never silently treated as a released gate.
fn gated_extractor(
    entered: Arc<tokio::sync::Notify>,
    release: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    timed_out: Arc<AtomicBool>,
) -> (Arc<dyn Reasoner>, Arc<AtomicUsize>) {
    scripted(move |_: &StructuredReasonRequest<'_>| {
        entered.notify_one();
        let (lock, wake) = &*release;
        let deadline = std::time::Instant::now() + GATE_TIMEOUT;
        let mut released = lock.lock().expect("the release gate");
        loop {
            if *released {
                break;
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                timed_out.store(true, Ordering::SeqCst);
                return Err(SpiError::ReasonerFailed(
                    "the provider gate timed out".to_owned(),
                ));
            }
            let (guard, expired) = wake.wait_timeout(released, left).expect("the release gate");
            // An expired wait is a timeout whatever the release flag says: a late release must
            // never hide the gap the test is waiting on.
            if expired.timed_out() {
                timed_out.store(true, Ordering::SeqCst);
                return Err(SpiError::ReasonerFailed(
                    "the provider gate timed out".to_owned(),
                ));
            }
            released = guard;
        }
        Ok(json!({ "claims": [] }))
    })
}

/// Releases a gated provider however the test ends, so a failed assertion can never leave a
/// provider thread waiting and hang the suite.
struct GateRelease(Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);

impl Drop for GateRelease {
    fn drop(&mut self) {
        release_gate(&self.0);
    }
}

/// Every wait on a gated provider is bounded by this deadline.
const GATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

fn release_gate(release: &(std::sync::Mutex<bool>, std::sync::Condvar)) {
    let (lock, wake) = release;
    *lock.lock().expect("the release gate") = true;
    wake.notify_all();
}

/// Q03: a second call on the same handle is refused by that handle's own in-flight run, with the
/// exact code, message and details the process-global guard answered, and the refused call never
/// reaches a provider.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_executing_on_a_handle_refuses_that_handles_second_call_exactly() {
    use std::sync::{Condvar, Mutex as StdMutex};

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new((StdMutex::new(false), Condvar::new()));
    let timed_out = Arc::new(AtomicBool::new(false));
    let _release_guard = GateRelease(Arc::clone(&release));
    let (extractor, calls) = gated_extractor(
        Arc::clone(&entered),
        Arc::clone(&release),
        Arc::clone(&timed_out),
    );
    let (reviewer, _) = scripted(|_| Ok(json!({ "decisions": [] })));
    let fixture = fixture_with(bindings(
        Arc::clone(&extractor),
        Arc::clone(&reviewer),
        Arc::new(AutoPolicy),
    ))
    .await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.shared", "shared line\n"))
        .await);
    let handle = Arc::new(
        reopen_with(
            &fixture,
            bindings(extractor, reviewer, Arc::new(AutoPolicy)),
        )
        .await,
    );

    let running = {
        let handle = Arc::clone(&handle);
        let request = run_request("run-shared", imported.clone(), "Record it.");
        tokio::spawn(async move { handle.start_ingest(&request).await })
    };
    tokio::time::timeout(GATE_TIMEOUT, entered.notified())
        .await
        .expect("the first call entered the provider");
    let refused = rejected(
        tokio::time::timeout(
            GATE_TIMEOUT,
            handle.start_ingest(&run_request("run-shared", imported, "Record it.")),
        )
        .await
        .expect("the second call returned instead of blocking on the executing run"),
    );
    assert_eq!(
        refused,
        SpokeReject {
            code: SpokeRejectCode::InvalidInput,
            message: "ingest run run-shared is already executing in this process".to_owned(),
            details: json!({ "retry_class": "retryable" }).as_object().cloned(),
        },
        "the refusal keeps its exact code, message and details"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the refused call never reached the provider"
    );

    release_gate(&release);
    let completed = ok(tokio::time::timeout(GATE_TIMEOUT, running)
        .await
        .expect("the executing call finished")
        .expect("the executing call joined"));
    assert!(
        !timed_out.load(Ordering::SeqCst),
        "the gated provider timed out instead of being released"
    );
    assert_eq!(completed.state, "completed", "{completed:?}");
}

/// Q03: a second, independently opened handle of the same Mind keeps its own execution state, so
/// it runs its own provider instead of being refused by the first handle's in-flight run; closing
/// it leaves the journal readable by the surviving handle.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn independently_opened_minds_of_one_id_do_not_share_in_flight_runs() {
    use std::sync::{Condvar, Mutex as StdMutex};

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new((StdMutex::new(false), Condvar::new()));
    let timed_out = Arc::new(AtomicBool::new(false));
    let _release_guard = GateRelease(Arc::clone(&release));
    let (gated, gated_calls) = gated_extractor(
        Arc::clone(&entered),
        Arc::clone(&release),
        Arc::clone(&timed_out),
    );
    let (panicking, panicking_calls) =
        scripted(|_| -> Result<Value, SpiError> { panic!("the independent extractor panicked") });
    let (reviewer, _) = scripted(|_| Ok(json!({ "decisions": [] })));
    let fixture = fixture_with(bindings(
        Arc::clone(&gated),
        Arc::clone(&reviewer),
        Arc::new(AutoPolicy),
    ))
    .await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.isolated", "isolated line\n"))
        .await);
    let first = Arc::new(
        reopen_with(
            &fixture,
            bindings(gated, Arc::clone(&reviewer), Arc::new(AutoPolicy)),
        )
        .await,
    );
    let second = reopen_with(
        &fixture,
        bindings(panicking, reviewer, Arc::new(AutoPolicy)),
    )
    .await;

    let running = {
        let first = Arc::clone(&first);
        let request = run_request("run-isolated", imported.clone(), "Record it.");
        tokio::spawn(async move { first.start_ingest(&request).await })
    };
    tokio::time::timeout(GATE_TIMEOUT, entered.notified())
        .await
        .expect("the first call entered the provider");
    let refused = rejected(
        tokio::time::timeout(
            GATE_TIMEOUT,
            second.start_ingest(&run_request("run-isolated", imported, "Record it.")),
        )
        .await
        .expect("the independent handle returned instead of blocking on the executing run"),
    );
    assert_eq!(
        refused.code,
        SpokeRejectCode::InternalError,
        "the independent handle ran its own provider instead of refusing the first handle's run: \
         {refused:?}"
    );
    assert_eq!(
        refused.message,
        "a role call failed to join: the role call panicked"
    );
    assert_eq!(
        panicking_calls.load(Ordering::SeqCst),
        1,
        "the independent handle reached its own extractor"
    );
    drop(second);

    release_gate(&release);
    let completed = ok(tokio::time::timeout(GATE_TIMEOUT, running)
        .await
        .expect("the executing call finished")
        .expect("the executing call joined"));
    assert!(
        !timed_out.load(Ordering::SeqCst),
        "the gated provider timed out instead of being released"
    );
    assert_eq!(completed.state, "completed", "{completed:?}");
    assert_eq!(gated_calls.load(Ordering::SeqCst), 1);

    let surviving = reopen_with(&fixture, default_providers()).await;
    assert_eq!(
        ok(surviving.ingest_status("run-isolated").await),
        completed,
        "closing one independently opened handle leaves the run readable by another"
    );
}

/// Q02: role calls run on their own threads, so a gated call does not stop the other provider from
/// completing while the gated one is still in flight.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gated_extractor_does_not_hold_back_the_other_provider() {
    use std::sync::{Condvar, Mutex as StdMutex};

    #[derive(Default)]
    struct Gate {
        started: usize,
        completed: usize,
        timed_out: bool,
    }

    let gate = Arc::new((StdMutex::new(Gate::default()), Condvar::new()));
    let (extractor, calls) = scripted({
        let gate = Arc::clone(&gate);
        move |_: &StructuredReasonRequest<'_>| {
            let (lock, wake) = &*gate;
            let first = {
                let mut state = lock.lock().expect("the provider gate");
                state.started += 1;
                state.started == 1
            };
            if first {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                let mut state = lock.lock().expect("the provider gate");
                while state.completed == 0 && !state.timed_out {
                    let left = deadline.saturating_duration_since(std::time::Instant::now());
                    if left.is_zero() {
                        state.timed_out = true;
                        break;
                    }
                    let (next, timeout) =
                        wake.wait_timeout(state, left).expect("the provider gate");
                    state = next;
                    if timeout.timed_out() && state.completed == 0 {
                        state.timed_out = true;
                    }
                }
            } else {
                let mut state = lock.lock().expect("the provider gate");
                state.completed += 1;
                wake.notify_all();
            }
            Ok(json!({ "claims": [] }))
        }
    });
    let (reviewer, _) = scripted(|_| Ok(json!({ "decisions": [] })));
    let fixture = fixture_with(bindings(extractor, reviewer, Arc::new(AutoPolicy))).await;
    let imported = ok(fixture.handle.import_documents(&two_documents()).await);
    let mut request = run_request("run-parallel", imported, "Never.");
    request.concurrency = NonZeroUsize::new(2).expect("two workers");
    let started = ok(fixture.handle.start_ingest(&request).await);
    assert_eq!(started.state, "completed", "the run completed: {started:?}");
    let state = gate.0.lock().expect("the provider gate");
    assert!(
        !state.timed_out,
        "another provider never completed while the first was gated"
    );
    assert!(
        state.completed >= 1,
        "a second provider completed while the first was gated"
    );
    assert_eq!(
        state.started,
        calls.load(Ordering::SeqCst),
        "every extractor call entered the provider gate"
    );
}

#[tokio::test]
async fn chunks_cover_the_exact_source_bytes_with_versioned_identity() {
    let fixture = fixture().await;
    // A trailing newline, a missing one, a 4095-byte prefix whose 4096th byte lands inside a
    // two-byte code point, and an empty source.
    let long_line = format!("{}ä{}", "x".repeat(4095), "y".repeat(10));
    let shapes = [
        ("spec.short".to_owned(), "one\ntwo\n".to_owned()),
        ("spec.tail".to_owned(), "no trailing newline".to_owned()),
        ("spec.long".to_owned(), long_line),
    ];
    let import = DocumentImport {
        batch_id: "source-runs".to_owned(),
        correction_round: 0,
        documents: shapes
            .iter()
            .map(|(entry_id, bytes)| SourceDocument {
                entry_id: entry_id.clone(),
                bytes: bytes.clone(),
            })
            .collect(),
    };
    let imported = ok(fixture.handle.import_documents(&import).await);
    let status = ok(fixture
        .handle
        .start_ingest(&run_request(
            "run-chunks",
            imported.clone(),
            "Summarize the corpus.",
        ))
        .await);

    assert_eq!(status.state, "completed");
    assert!(
        status.report.is_some(),
        "an executed run carries its persisted report"
    );
    assert_eq!(status.manifest.chunk_version, CHUNK_VERSION);
    assert_eq!(
        status.manifest.sources,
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

    let mut ordinals = 0;
    let mut ids = BTreeSet::new();
    for source in &import.documents {
        let exact = ok(fixture.handle.read_document(&source.entry_id, 1).await).bytes;
        let mut rebuilt = String::new();
        let mut offset = 0usize;
        for chunk in status
            .chunks
            .iter()
            .filter(|chunk| chunk.document_id == source.entry_id)
        {
            assert_eq!(chunk.version, 1);
            assert_eq!(chunk.ordinal, ordinals, "one running ordinal per run");
            assert_eq!(
                chunk.state, "rejected",
                "a chunk with no claim records nothing"
            );
            ordinals += 1;
            assert!(ids.insert(chunk.chunk_id.clone()), "chunk ids are unique");
            assert!(chunk.chunk_id.starts_with("chunk_"));
            assert_eq!(
                usize::try_from(chunk.start).expect("a span start"),
                offset,
                "spans are contiguous"
            );
            assert!(chunk.end > chunk.start);
            let start = usize::try_from(chunk.start).expect("a span start");
            let end = usize::try_from(chunk.end).expect("a span end");
            let span = &exact.as_bytes()[start..end];
            assert!(span.len() <= 4096, "a chunk fits the byte target");
            assert_eq!(
                chunk.digest,
                blake3::hash(span).to_hex().to_string(),
                "every digest is over its own span"
            );
            let text = std::str::from_utf8(span).expect("a span never splits a code point");
            rebuilt.push_str(text);
            offset = end;
        }
        assert_eq!(offset, exact.len(), "the spans reach the end");
        assert_eq!(
            rebuilt,
            exact,
            "the chunks rebuild {entry_id}",
            entry_id = source.entry_id
        );
    }
    assert_eq!(ordinals as usize, status.chunks.len());

    // The same import under another run id produces the same spans, digests and identities.
    let replay = ok(fixture
        .handle
        .start_ingest(&run_request(
            "run-chunks-again",
            imported,
            "Summarize the corpus.",
        ))
        .await);
    assert_eq!(replay.chunks, status.chunks, "chunking is deterministic");
}

#[tokio::test]
async fn utf8_lines_v1_cuts_at_newlines_before_hard_splitting() {
    let fixture = fixture().await;
    // A 4097-byte line ending in a newline, and a 4095-byte prefix whose 4096th byte lands inside
    // a two-byte code point.
    let overlong = format!("{}\n", "x".repeat(4097));
    let multibyte = format!("{}ä{}", "x".repeat(4095), "y".repeat(10));
    type Span = (usize, usize);
    let shapes: Vec<(&str, String, Vec<Span>)> = vec![
        ("spec.lf", "one\ntwo\n".to_owned(), vec![(0, 4), (4, 8)]),
        ("spec.tail", "no trailing newline".to_owned(), vec![(0, 19)]),
        ("spec.crlf", "a\r\nb\r\n".to_owned(), vec![(0, 3), (3, 6)]),
        ("spec.multibyte", multibyte, vec![(0, 4095), (4095, 4107)]),
        ("spec.overlong", overlong, vec![(0, 4096), (4096, 4098)]),
    ];
    let import = DocumentImport {
        batch_id: "source-spans".to_owned(),
        correction_round: 0,
        documents: shapes
            .iter()
            .map(|(entry_id, bytes, _)| SourceDocument {
                entry_id: (*entry_id).to_owned(),
                bytes: bytes.clone(),
            })
            .collect(),
    };
    let imported = ok(fixture.handle.import_documents(&import).await);
    let status = ok(fixture
        .handle
        .start_ingest(&run_request("run-spans", imported, "Summarize the corpus."))
        .await);

    let mut ordinal = 0usize;
    for (entry_id, bytes, expected) in &shapes {
        let exact = ok(fixture.handle.read_document(entry_id, 1).await).bytes;
        assert_eq!(&exact, bytes, "{entry_id} reads back byte-exactly");
        let chunks: Vec<_> = status
            .chunks
            .iter()
            .filter(|chunk| chunk.document_id == *entry_id)
            .collect();
        let spans: Vec<(usize, usize)> = chunks
            .iter()
            .map(|chunk| {
                (
                    usize::try_from(chunk.start).expect("a span start"),
                    usize::try_from(chunk.end).expect("a span end"),
                )
            })
            .collect();
        assert_eq!(&spans, expected, "{entry_id} is cut at its newlines");
        for (chunk, (start, end)) in chunks.iter().zip(expected) {
            assert_eq!(chunk.ordinal as usize, ordinal, "one running ordinal");
            ordinal += 1;
            let span = &exact.as_bytes()[*start..*end];
            let digest = blake3::hash(span).to_hex().to_string();
            assert_eq!(chunk.digest, digest, "{entry_id} hashes its own span");
            assert_eq!(
                chunk.chunk_id,
                format!(
                    "chunk_{}",
                    ok(jcs_sha256_hex(&json!({
                        "document_id": entry_id,
                        "version": 1u64,
                        "ordinal": chunk.ordinal,
                        "start": start,
                        "end": end,
                        "digest": digest,
                        "chunk_version": CHUNK_VERSION,
                    })))
                ),
                "{entry_id}/{start}..{end} keeps the versioned identity"
            );
        }
    }
    assert_eq!(ordinal, status.chunks.len(), "every chunk is accounted for");
}

#[tokio::test]
async fn a_run_manifest_is_immutable_and_a_different_manifest_conflicts() {
    let fixture = fixture().await;
    let imported = ok(fixture.handle.import_documents(&two_documents()).await);
    let request = run_request("run-fixed", imported.clone(), "Keep the design notes.");
    let first = ok(fixture.handle.start_ingest(&request).await);

    assert_eq!(first.manifest.intent, "Keep the design notes.");
    assert_eq!(first.manifest.subject_id, "subject_wren");
    assert_eq!(
        first.manifest.methodology_version,
        methodology::METHODOLOGY_VERSION
    );
    assert_eq!(first.manifest.extractor.binding_id, "extractor");
    assert_eq!(first.manifest.extractor.implementation, "reasoner.a");
    assert_eq!(first.manifest.reviewer.implementation, "reasoner.b");
    assert_eq!(first.manifest.settlement_policy.policy_id, "policy.default");
    assert_eq!(first.manifest.settlement_policy.mode, "auto_settle");
    assert_eq!(first.manifest.concurrency, 1);
    assert_eq!(first.manifest.request_id, imported.request_id);
    assert_eq!(first.manifest.request_digest, imported.request_digest);

    // The same id and manifest answer the journaled run and write nothing.
    assert_eq!(ok(fixture.handle.start_ingest(&request).await), first);

    // A different manifest under the same id refuses without changing the run.
    let mut changed = run_request("run-fixed", imported, "Rewrite the design notes.");
    changed.concurrency = NonZeroUsize::new(4).expect("four workers");
    let refusal = rejected(fixture.handle.start_ingest(&changed).await);
    assert_eq!(refusal.code, SpokeRejectCode::IdempotencyConflict);
    assert_eq!(ok(fixture.handle.ingest_status("run-fixed").await), first);
}

#[tokio::test]
async fn the_report_states_the_journaled_methodology_not_the_current_build() {
    let fixture = fixture().await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.provenance", "one line\n"))
        .await);
    ok(fixture
        .handle
        .start_ingest(&run_request("run-provenance", imported, "Record it."))
        .await);

    // Rewind the journal to a run recorded under another prompt and chunk generation. The report
    // this pass rebuilds must state the recorded provenance, not the values this build carries.
    let mut manifest: Value = sqlx::query_scalar(
        "SELECT manifest_json FROM ingest_runs WHERE space_id = ? AND run_id = 'run-provenance'",
    )
    .bind(&fixture.mind)
    .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .map(|json: String| serde_json::from_str(&json).expect("the manifest"))
    .expect("the journaled manifest");
    manifest["prompt_version"] = json!(2);
    manifest["chunk_version"] = json!("utf8-lines-custom");
    let digest = ok(jcs_sha256_hex(&manifest));
    sqlx::query(
        "UPDATE ingest_runs SET manifest_json = ?, manifest_digest = ?, state = 'declared', \
         report_json = NULL WHERE space_id = ? AND run_id = 'run-provenance'",
    )
    .bind(manifest.to_string())
    .bind(&digest)
    .bind(&fixture.mind)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("rewrite the manifest");

    let rebuilt = ok(fixture.handle.resume_ingest("run-provenance").await);
    assert_eq!(rebuilt.state, "completed");
    assert_eq!(rebuilt.manifest.prompt_version, 2);
    let report = rebuilt.report.as_ref().expect("the rebuilt report");
    assert_eq!(
        report.methodology,
        Methodology {
            methodology_version: methodology::METHODOLOGY_VERSION.to_owned(),
            prompt_version: 2,
            chunk_version: "utf8-lines-custom".to_owned(),
        },
        "the report states the journaled descriptor"
    );
    assert_ne!(
        report.methodology.prompt_version,
        methodology::PROMPT_VERSION,
        "the report is not read from this build's constants"
    );
    assert_eq!(report.methodology.chunk_version, "utf8-lines-custom");
}

#[tokio::test]
async fn a_manifest_without_prompt_version_keeps_its_bytes_and_reads_as_generation_one() {
    let fixture = fixture().await;
    let imported = ok(fixture.handle.import_documents(&two_documents()).await);
    let started = ok(fixture
        .handle
        .start_ingest(&run_request("run-v1-manifest", imported, "Record it."))
        .await);
    let journaled: Value = sqlx::query_scalar(
        "SELECT manifest_json FROM ingest_runs WHERE space_id = ? AND run_id = 'run-v1-manifest'",
    )
    .bind(&fixture.mind)
    .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .map(|json: String| serde_json::from_str(&json).expect("the manifest"))
    .expect("the journaled manifest");

    // Generation 1 is the field's default and is never written, so a manifest journaled before the
    // field existed keeps the exact bytes and digest it was pinned under.
    assert_eq!(journaled.get("prompt_version"), None);
    assert_eq!(started.manifest.prompt_version, 1);
    let parsed: IngestManifest =
        serde_json::from_value(journaled.clone()).expect("the legacy manifest parses");
    assert_eq!(parsed.prompt_version, 1);
    assert_eq!(
        serde_json::to_value(&parsed).expect("the manifest is representable"),
        journaled,
        "a generation-1 manifest re-serialises byte-identically"
    );
}

#[tokio::test]
async fn status_and_resume_survive_reopen_without_duplicate_documents() {
    let fixture = fixture().await;
    let import = two_documents();
    let imported = ok(fixture.handle.import_documents(&import).await);
    let started = ok(fixture
        .handle
        .start_ingest(&run_request(
            "run-reopen",
            imported.clone(),
            "Continue later.",
        ))
        .await);
    let published = ok(fixture.handle.knowledge_list().await).len();

    // The whole composition is dropped and rebuilt from the same root: the tenant authorities,
    // the repository cache, the store and the handle. Otherwise the assertions below would read
    // through the same cached tenant connection the journal was written on, which proves nothing.
    drop(fixture.handle);
    drop(fixture.repos);
    fixture.store.close().await;
    let authorities = Arc::new(ok(TenantAuthorities::open(fixture.root.clone()).await));
    let tenant = ok(authorities.for_tenant(TENANT).await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant(TENANT).await);
    assert_eq!(
        tenant.directory.join("authority.sqlite3"),
        fixture.store_path,
        "the rebuilt tenant is the one the run was journaled in"
    );
    let store = MindStore::from_tenant(&tenant, mindcore_runtime::HostServices::single_threaded());
    let reopened =
        ok(
            Mind::open_authenticated(&store, fixture.principal.clone(), &fixture.mind, &repos)
                .await,
        );

    assert_eq!(
        ok(reopened.ingest_status("run-reopen").await),
        started,
        "status is the journaled run after reopen"
    );
    assert_eq!(
        ok(reopened.resume_ingest("run-reopen").await),
        started,
        "resume preserves the declared run"
    );
    assert_eq!(
        ok(reopened.resume_ingest("run-reopen").await),
        started,
        "repeated resume changes nothing"
    );

    // No document was republished and no second version appeared.
    assert_eq!(
        ok(reopened.knowledge_list().await).len(),
        published,
        "resume publishes no entry"
    );
    for document in &imported.documents {
        let read = ok(reopened
            .read_document(&document.entry_id, document.version)
            .await);
        assert_eq!(read.version, document.version);
        assert_eq!(
            rejected(
                reopened
                    .read_document(&document.entry_id, document.version + 1)
                    .await
            )
            .code,
            SpokeRejectCode::NotFound,
            "resume wrote no later version"
        );
    }
    let gate_replay = ok(reopened.import_documents(&import).await);
    assert_eq!(gate_replay.request_id, imported.request_id);
    assert_eq!(gate_replay.documents, imported.documents);
    assert_eq!(
        ok(reopened.ingest_status("run-reopen").await).chunks.len(),
        started.chunks.len(),
        "resume neither duplicates nor renumbers chunks"
    );
}

#[tokio::test]
async fn start_refuses_without_a_receipt_that_names_the_committed_documents() {
    let fixture = fixture().await;
    let imported = ok(fixture.handle.import_documents(&two_documents()).await);

    // A request id the gate never decided.
    let mut unknown = run_request("run-unknown", imported.clone(), "Never.");
    unknown.import.request_id = "req-never-decided".to_owned();
    assert_eq!(
        rejected(fixture.handle.start_ingest(&unknown).await).code,
        SpokeRejectCode::InvalidInput
    );
    // The same lookup the run just made answers from the caller's request id alone.
    let documents = ok(fixture.repos.for_tenant(TENANT).await);
    assert_eq!(
        ok(receipts::receipt(
            &fixture.store.connection(),
            &documents,
            fixture.handle.row().knowledge.collection.as_str(),
            OWNER,
            "req-never-decided",
        )
        .await),
        Receipt::Unknown,
        "an id the gate never decided has no receipt"
    );
    assert_eq!(
        rejected(fixture.handle.ingest_status("run-unknown").await).code,
        SpokeRejectCode::NotFound,
        "a refused start writes no run"
    );

    // A version the receipt does not name.
    let mut substituted = run_request("run-substituted", imported.clone(), "Never.");
    substituted.import.documents[0].version = 2;
    assert_eq!(
        rejected(fixture.handle.start_ingest(&substituted).await).code,
        SpokeRejectCode::InvalidInput
    );
    assert_eq!(
        rejected(fixture.handle.ingest_status("run-substituted").await).code,
        SpokeRejectCode::NotFound
    );

    // A digest that does not match the pinned bytes.
    let mut changed = run_request("run-changed", imported.clone(), "Never.");
    changed.import.documents[1].digest = blake3::hash(b"other bytes").to_hex().to_string();
    assert_eq!(
        rejected(fixture.handle.start_ingest(&changed).await).code,
        SpokeRejectCode::InvalidInput
    );
    assert_eq!(
        rejected(fixture.handle.ingest_status("run-changed").await).code,
        SpokeRejectCode::NotFound
    );

    // A run over no source names nothing to extract.
    let mut empty = run_request("run-empty", imported.clone(), "Never.");
    empty.import.documents.clear();
    assert_eq!(
        rejected(fixture.handle.start_ingest(&empty).await).code,
        SpokeRejectCode::InvalidInput
    );
    assert_eq!(
        rejected(fixture.handle.ingest_status("run-empty").await).code,
        SpokeRejectCode::NotFound
    );

    // A shortened projection of the same committed import names fewer sources than the receipt
    // admitted, so the run's manifest would cover only part of the import. §Start binds the
    // complete ordered outcome list: refuse, and write no run.
    let mut shortened = run_request("run-shortened", imported.clone(), "Never.");
    shortened.import.documents.truncate(1);
    assert!(
        rejected(fixture.handle.start_ingest(&shortened).await)
            .message
            .contains("does not name these documents"),
        "a partial projection is the receipt refusal"
    );
    assert_eq!(
        rejected(fixture.handle.ingest_status("run-shortened").await).code,
        SpokeRejectCode::NotFound,
        "a shortened projection journals no run"
    );

    // The same two documents in the other order are a different ordered projection: the receipt
    // did not commit them in that order.
    let mut reordered = run_request("run-reordered", imported.clone(), "Never.");
    reordered.import.documents.swap(0, 1);
    assert_eq!(
        rejected(fixture.handle.start_ingest(&reordered).await).code,
        SpokeRejectCode::InvalidInput
    );
    assert_eq!(
        rejected(fixture.handle.ingest_status("run-reordered").await).code,
        SpokeRejectCode::NotFound
    );

    // An extra document the receipt never committed is not the same import either.
    let mut extended = run_request("run-extended", imported.clone(), "Never.");
    extended
        .import
        .documents
        .push(mindcore_runtime::ingest::AdmittedDocument {
            entry_id: "spec.gamma".to_owned(),
            version: 1,
            commit: "0".repeat(40),
            digest: "a".repeat(64),
        });
    assert_eq!(
        rejected(fixture.handle.start_ingest(&extended).await).code,
        SpokeRejectCode::InvalidInput
    );
    assert_eq!(
        rejected(fixture.handle.ingest_status("run-extended").await).code,
        SpokeRejectCode::NotFound
    );

    // The committed receipt journals the run.
    let status = ok(fixture
        .handle
        .start_ingest(&run_request("run-good", imported, "Accepted."))
        .await);
    assert_eq!(status.state, "completed");
}

#[tokio::test]
async fn a_duplicate_pinned_source_refuses_before_the_run_is_journaled() {
    let fixture = fixture().await;
    let imported = ok(fixture.handle.import_documents(&two_documents()).await);
    let mut request = run_request("run-duplicate", imported, "Never.");
    request
        .import
        .documents
        .push(request.import.documents[0].clone());

    let refusal = rejected(fixture.handle.start_ingest(&request).await);
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
    assert!(
        refusal.message.contains("spec.alpha") && refusal.message.contains("more than once"),
        "the refusal names the repeated document: {refusal:?}"
    );
    assert_eq!(
        rejected(fixture.handle.ingest_status("run-duplicate").await).code,
        SpokeRejectCode::NotFound
    );
    let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ingest_runs")
        .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("the journal row count");
    assert_eq!(
        runs, 0,
        "a duplicate refuses before any run row is inserted"
    );
}

#[tokio::test]
async fn a_document_pinned_at_two_versions_refuses_before_the_run_is_journaled() {
    let fixture = fixture().await;
    let imported = ok(fixture.handle.import_documents(&two_documents()).await);
    let mut request = run_request("run-two-versions", imported, "Never.");
    // A second version of a document the run already pins: its chunks are read by document id, so
    // one version's bytes would be silently attributed to the other's spans.
    let mut second = request.import.documents[0].clone();
    second.version += 1;
    request.import.documents.push(second);

    let refusal = rejected(fixture.handle.start_ingest(&request).await);
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
    assert!(
        refusal.message.contains("spec.alpha")
            && refusal.message.contains("one version per document"),
        "the refusal names the document and the rule: {refusal:?}"
    );
    assert_eq!(
        rejected(fixture.handle.ingest_status("run-two-versions").await).code,
        SpokeRejectCode::NotFound
    );
    let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ingest_runs")
        .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("the journal row count");
    assert_eq!(
        runs, 0,
        "a second version of one document refuses before any run row is inserted"
    );
}

#[tokio::test]
async fn a_source_id_outside_the_envelope_domain_refuses_before_anything_publishes() {
    let fixture = fixture().await;
    let cases = [
        // No suffix after the reserved prefix: the envelope cannot carry an empty name.
        "spec.".to_owned(),
        "spec.alpha beta".to_owned(),
        "spec.alpha\u{7}beta".to_owned(),
        "spec.alpha---beta".to_owned(),
        "spec.alpha~~~beta".to_owned(),
        // One byte over the 200-byte domain.
        format!("spec.{}", "a".repeat(196)),
    ];
    for entry_id in cases {
        let invalid = DocumentImport {
            batch_id: "source-domain".to_owned(),
            correction_round: 0,
            documents: vec![SourceDocument {
                entry_id: entry_id.clone(),
                bytes: PLAIN.to_owned(),
            }],
        };
        let refusal = rejected(fixture.handle.import_documents(&invalid).await);
        assert_eq!(
            refusal.code,
            SpokeRejectCode::InvalidInput,
            "{entry_id:?} is outside the domain: {refusal:?}"
        );
        assert_eq!(
            refusal.details, None,
            "{entry_id:?} refuses on the envelope domain, not the gate's label rule"
        );
        assert_eq!(
            rejected(fixture.handle.read_document(&entry_id, 1).await).code,
            SpokeRejectCode::NotFound,
            "{entry_id:?} published nothing"
        );
    }

    // An id inside the domain survives the envelope byte for byte, punctuation included. The
    // envelope's own path segment rule caps the id at 64 bytes, which is inside the 200-byte
    // domain checked here.
    let entry_id = format!("spec.{}", "x".repeat(50));
    let bytes = "line one\r\nline two — 🎉\n~~~\n";
    let valid = DocumentImport {
        batch_id: "source-domain-valid".to_owned(),
        correction_round: 0,
        documents: vec![SourceDocument {
            entry_id: entry_id.clone(),
            bytes: bytes.to_owned(),
        }],
    };
    let admitted = ok(fixture.handle.import_documents(&valid).await);
    assert_eq!(admitted.receipt.state, BatchState::Committed);
    assert_eq!(admitted.documents.len(), 1);
    assert_eq!(admitted.documents[0].entry_id, entry_id);
    assert_eq!(
        ok(fixture
            .handle
            .read_document(&entry_id, admitted.documents[0].version)
            .await)
        .bytes,
        bytes
    );
}

#[tokio::test]
async fn a_nonterminal_receipt_refuses_before_the_run_is_journaled() {
    let fixture = fixture().await;
    let imported = ok(fixture.handle.import_documents(&two_documents()).await);
    let collection = fixture.handle.row().knowledge.collection.clone();
    let targets = json!([{"collection": collection, "entry_id": "spec.absent"}]).to_string();
    let now = "2026-12-08T00:00:00Z";

    // `incomplete`: the gate's repair stored a terminal receipt naming an unpublished target.
    let outcomes = json!([{
        "collection": collection,
        "entry_id": "spec.absent",
        "published": false,
        "version": null,
        "commit": null,
        "reason": "head_moved",
    }])
    .to_string();
    let incomplete_digest = "a".repeat(64);
    let documents = ok(fixture.repos.for_tenant(TENANT).await);
    sqlx::query(
        "INSERT INTO write_intents (collection, principal_id, request_id, session_id, \
         request_digest, tool, compiler, targets, dependencies, state, attempt, attempt_seq, \
         lease_expires_at, receipt, outcomes, created_at, updated_at) \
         VALUES (?, ?, 'req-incomplete', 'session', ?, 'tool', 'compiler', ?, '[]', 'settled', \
         NULL, 0, ?, 'incomplete', ?, ?, ?)",
    )
    .bind(&collection)
    .bind(OWNER)
    .bind(&incomplete_digest)
    .bind(&targets)
    .bind(now)
    .bind(&outcomes)
    .bind(now)
    .bind(now)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("a stored incomplete receipt");

    // The caller's request id answers the persisted state, never the journal's own account.
    assert!(
        matches!(
            ok(receipts::receipt(
                &fixture.store.connection(),
                &documents,
                collection.as_str(),
                OWNER,
                "req-incomplete",
            )
            .await),
            Receipt::Incomplete(outcomes)
                if outcomes.len() == 1 && outcomes[0].entry_id == "spec.absent" && !outcomes[0].published
        ),
        "a settled receipt names an unpublished target"
    );

    let mut request = run_request("run-incomplete", imported.clone(), "Never.");
    request.import.request_id = "req-incomplete".to_owned();
    request.import.request_digest = incomplete_digest;
    let refusal = rejected(fixture.handle.start_ingest(&request).await);
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput, "{refusal:?}");
    assert_eq!(
        rejected(fixture.handle.ingest_status("run-incomplete").await).code,
        SpokeRejectCode::NotFound
    );

    // `in_flight`: a live attempt can still publish, so the gate has no terminal receipt yet.
    let attempt = documents.begin_attempt().await.expect("a live attempt").0;
    let in_flight_digest = "b".repeat(64);
    sqlx::query(
        "INSERT INTO write_intents (collection, principal_id, request_id, session_id, \
         request_digest, tool, compiler, targets, dependencies, state, attempt, attempt_seq, \
         lease_expires_at, receipt, outcomes, created_at, updated_at) \
         VALUES (?, ?, 'req-in-flight', 'session', ?, 'tool', 'compiler', ?, '[]', 'staging', \
         ?, 1, ?, NULL, NULL, ?, ?)",
    )
    .bind(&collection)
    .bind(OWNER)
    .bind(&in_flight_digest)
    .bind(&targets)
    .bind(&attempt)
    .bind(now)
    .bind(now)
    .bind(now)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("a staging intent over a live attempt");

    // The same request id answers the derived live state: no terminal receipt is stored, and the
    // intent's own record is what the lookup reads.
    assert!(
        matches!(
            ok(receipts::receipt(
                &fixture.store.connection(),
                &documents,
                collection.as_str(),
                OWNER,
                "req-in-flight",
            )
            .await),
            Receipt::InFlight
        ),
        "a live attempt is in flight, never a stored terminal state"
    );

    let mut request = run_request("run-in-flight", imported, "Never.");
    request.import.request_id = "req-in-flight".to_owned();
    request.import.request_digest = in_flight_digest;
    let refusal = rejected(fixture.handle.start_ingest(&request).await);
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput, "{refusal:?}");
    assert_eq!(
        rejected(fixture.handle.ingest_status("run-in-flight").await).code,
        SpokeRejectCode::NotFound
    );

    let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ingest_runs")
        .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("the journal row count");
    assert_eq!(
        runs, 0,
        "a nonterminal receipt refuses before any run row is inserted"
    );
}

#[tokio::test]
async fn resume_reads_the_receipt_instead_of_the_journal_state() {
    let fixture = fixture().await;
    let imported = ok(fixture.handle.import_documents(&two_documents()).await);
    let started = ok(fixture
        .handle
        .start_ingest(&run_request("run-receipt", imported.clone(), "Resume."))
        .await);

    // The journal still says `declared`, but the gate's own receipt is gone: resume may not infer
    // success from the row.
    sqlx::query("DELETE FROM write_intents WHERE request_id = ?")
        .bind(&imported.request_id)
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("drop the gate receipt");
    assert_eq!(
        ok(fixture.handle.ingest_status("run-receipt").await),
        started,
        "status reads the journal"
    );
    assert_eq!(
        rejected(fixture.handle.resume_ingest("run-receipt").await).code,
        SpokeRejectCode::InvalidInput,
        "resume answers the missing receipt, not the journal state"
    );
}

#[tokio::test]
async fn another_requesters_run_is_not_found() {
    let fixture = fixture().await;
    sqlx::query(
        "INSERT INTO ingest_runs (space_id, requester, run_id, manifest_json, manifest_digest, \
         state, report_json, created_at, updated_at) \
         VALUES (?, 'somebody_else', 'run-theirs', '{}', ?, 'declared', NULL, ?, ?)",
    )
    .bind(&fixture.mind)
    .bind("a".repeat(64))
    .bind("2026-12-08T00:00:00Z")
    .bind("2026-12-08T00:00:00Z")
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("journal another requester's run");
    assert_eq!(
        rejected(fixture.handle.ingest_status("run-theirs").await).code,
        SpokeRejectCode::NotFound,
        "the lookup is keyed by the requester"
    );
}

/// The one recovery path the guidance names: a committed import whose metadata row never landed,
/// repaired by replaying the exact original identity and bytes.
///
/// The state is reached the way the gate reaches it — the receipt and the Git head exist, the
/// disclosure row does not — so `read_document` and `start_ingest` answer `NotFound`. Replaying the
/// same import returns the unchanged committed receipt and re-runs the gate's metadata step, after
/// which the same pinned version is readable, `start_ingest` journals, and no new version exists.
#[tokio::test]
async fn a_committed_but_unreadable_import_is_repaired_by_replaying_the_same_identity() {
    let fixture = fixture().await;
    let import = two_documents();
    let imported = ok(fixture.handle.import_documents(&import).await);
    assert_eq!(imported.receipt.state, BatchState::Committed);
    let collection = fixture.handle.row().knowledge.collection.clone();

    // The step-8 row the gate writes after its fence: the review face admits a document by this
    // record, so its absence is exactly "committed in the chain, unreadable through the facade".
    for document in &imported.documents {
        let removed =
            sqlx::query("DELETE FROM knowledge_entries WHERE collection = ? AND entry_id = ?")
                .bind(&collection)
                .bind(&document.entry_id)
                .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
                .await
                .expect("drop the disclosure row");
        assert_eq!(
            removed.rows_affected(),
            1,
            "the row existed before it was lost"
        );
    }
    for document in &imported.documents {
        assert_eq!(
            rejected(
                fixture
                    .handle
                    .read_document(&document.entry_id, document.version)
                    .await
            )
            .code,
            SpokeRejectCode::NotFound,
            "the receipt calls it committed, the read cannot see it"
        );
    }
    let refused = rejected(
        fixture
            .handle
            .start_ingest(&run_request(
                "run-repair",
                imported.clone(),
                "Before the repair.",
            ))
            .await,
    );
    assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
    assert_eq!(
        rejected(fixture.handle.ingest_status("run-repair").await).code,
        SpokeRejectCode::NotFound,
        "a refused start journals nothing"
    );

    // The repair: the exact original batch identity and bytes, nothing else.
    let replay = ok(fixture.handle.import_documents(&import).await);
    assert_eq!(replay.receipt.state, BatchState::Committed);
    assert_eq!(replay.request_id, imported.request_id);
    assert_eq!(replay.request_digest, imported.request_digest);
    assert_eq!(
        replay.documents, imported.documents,
        "the replay answers the same pinned versions, not new ones"
    );

    for (admitted, source) in replay.documents.iter().zip(&import.documents) {
        assert_eq!(admitted.version, 1, "the repair creates no new version");
        assert_eq!(
            ok(fixture
                .handle
                .read_document(&admitted.entry_id, admitted.version)
                .await)
            .bytes,
            source.bytes,
            "the republished metadata admits the same version again"
        );
        assert_eq!(
            rejected(
                fixture
                    .handle
                    .read_document(&admitted.entry_id, admitted.version + 1)
                    .await
            )
            .code,
            SpokeRejectCode::NotFound,
            "the replay published no later version"
        );
    }

    // Only a readable set starts a run: the same import now journals the same sources.
    let started = ok(fixture
        .handle
        .start_ingest(&run_request(
            "run-repair",
            replay.clone(),
            "After the repair.",
        ))
        .await);
    assert_eq!(started.state, "completed");
    assert_eq!(started.manifest.request_id, replay.request_id);
    assert_eq!(started.manifest.request_digest, replay.request_digest);
    assert_eq!(started.manifest.sources.len(), replay.documents.len());
}

fn one_document(entry_id: &str, bytes: &str) -> DocumentImport {
    DocumentImport {
        batch_id: format!("source-{entry_id}"),
        correction_round: 0,
        documents: vec![SourceDocument {
            entry_id: entry_id.to_owned(),
            bytes: bytes.to_owned(),
        }],
    }
}

fn run_request_at(
    run_id: &str,
    import: DocumentImportResult,
    intent: &str,
    concurrency: usize,
) -> StartIngest {
    let mut request = run_request(run_id, import, intent);
    request.concurrency = NonZeroUsize::new(concurrency).expect("a positive bound");
    request
}

async fn settled_texts(connection: &ConnectionHandle) -> BTreeSet<String> {
    let rows: Vec<String> = sqlx::query_scalar("SELECT content_json FROM memory_records")
        .fetch_all(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("the settled records");
    rows.into_iter()
        .map(|content| {
            serde_json::from_str::<Value>(&content)
                .ok()
                .and_then(|content| {
                    content
                        .get("text")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_default()
        })
        .collect()
}

const TRIO: &str = "alpha note\nbeta note\ngamma note\n";

#[tokio::test]
async fn promote_reject_and_revise_settle_through_review_and_are_reported() {
    let (extractor, extractor_calls) =
        scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (reviewer, reviewer_calls) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                let text = claim["content"]["text"].as_str().unwrap_or_default();
                if text.contains("beta") {
                    json!({
                        "index": claim["index"],
                        "action": "reject",
                        "reason": "the chunk does not support beta",
                    })
                } else if text.contains("gamma") {
                    json!({
                        "index": claim["index"],
                        "action": "revise",
                        "reason": "restated from the chunk",
                        "content": { "text": "gamma restated" },
                    })
                } else {
                    json!({
                        "index": claim["index"],
                        "action": "accept",
                        "reason": "supported by the chunk",
                    })
                }
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let fixture = fixture_with(bindings(extractor, reviewer, Arc::new(AutoPolicy))).await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.trio", TRIO))
        .await);
    let status = ok(fixture
        .handle
        .start_ingest(&run_request("run-trio", imported, "Record the notes."))
        .await);

    assert_eq!(status.state, "completed", "{:#?}", status.report);
    let report = status.report.as_ref().expect("the persisted report");
    assert_eq!(
        report.methodology.methodology_version,
        methodology::METHODOLOGY_VERSION
    );
    assert_eq!(
        report.methodology.prompt_version,
        methodology::PROMPT_VERSION
    );
    assert_eq!(report.concurrency, 1);
    assert_eq!(report.extractor.binding_id, "extractor");
    assert_eq!(report.reviewer.binding_id, "reviewer");
    assert_ne!(
        report.extractor.implementation,
        report.reviewer.implementation
    );
    assert_eq!(report.proposals.len(), 3, "{report:?}");
    assert_eq!(extractor_calls.load(Ordering::SeqCst), 3);
    assert_eq!(reviewer_calls.load(Ordering::SeqCst), 3);

    let accepted = &report.proposals[0];
    assert_eq!(accepted.outcome, ProposalOutcome::Committed);
    assert!(
        !accepted.record_ids.is_empty(),
        "a settled promotion names its records"
    );
    assert!(
        accepted.candidate_id.is_some(),
        "the capture receipt is named"
    );
    assert_eq!(
        (accepted.anchor.byte_start, accepted.anchor.byte_end),
        (0, 11)
    );
    assert_eq!(accepted.extractor_digest.len(), 64);
    assert_eq!(
        accepted
            .reviewer_digest
            .as_deref()
            .expect("a reviewed claim names its reviewer output")
            .len(),
        64
    );

    let rejected = &report.proposals[1];
    assert_eq!(rejected.outcome, ProposalOutcome::Rejected);
    assert!(rejected.record_ids.is_empty());
    assert!(
        rejected
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("does not support beta"),
        "{rejected:?}"
    );

    let revised = &report.proposals[2];
    assert_eq!(revised.outcome, ProposalOutcome::Committed);
    assert_eq!(revised.action, Some(methodology::ReviewAction::Revise));
    assert_eq!(
        revised.text, "gamma restated",
        "the revision replaced the text"
    );
    assert!(!revised.record_ids.is_empty());

    // The produced Memory is consumable through the existing read surface after the run.
    let persisted = settled_texts(&fixture.store.connection()).await;
    assert!(persisted.contains("alpha note"), "{persisted:?}");
    assert!(persisted.contains("gamma restated"), "{persisted:?}");
    assert!(
        !persisted.contains("beta note"),
        "a rejected claim records nothing"
    );
    let selection = json!({ "mode": "subject_all" });
    let page = ok(fixture
        .handle
        .recall(&Recall {
            subject: "subject_wren",
            selection: &selection,
            max_items: 10,
            max_bytes: None,
            query: None,
            cursor: None,
        })
        .await);
    let page = serde_json::to_value(&page).expect("the recall page");
    let recalled: Vec<&str> = page["records"]
        .as_array()
        .map(|records| {
            records
                .iter()
                .filter_map(|record| record["record_id"].as_str())
                .collect()
        })
        .unwrap_or_default();
    for record_id in accepted.record_ids.iter().chain(revised.record_ids.iter()) {
        assert!(recalled.contains(&record_id.as_str()), "{page}");
    }
}

#[tokio::test]
async fn invalid_role_replies_never_become_records() {
    let fixture = fixture().await;

    // An anchor outside the supplied chunk refuses the whole reply: the chunk fails, nothing
    // settles, and the run reports the failure instead of a success.
    let (extractor, _) = scripted(|request| {
        let payload = payload(request);
        let document = &payload["document"];
        let end = document["byte_end"].as_u64().unwrap_or(0) + 1;
        Ok(json!({
            "claims": [{
                "kind": "note",
                "content": { "text": "out of bounds" },
                "anchor": {
                    "chunk_id": document["chunk_id"],
                    "byte_start": document["byte_start"],
                    "byte_end": end,
                },
            }],
        }))
    });
    let (reviewer, _) = scripted(|_| Ok(json!({ "decisions": [] })));
    let handle = reopen_with(
        &fixture,
        bindings(extractor, reviewer, Arc::new(AutoPolicy)),
    )
    .await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.bounds", "one line\n"))
        .await);
    let refused = ok(handle
        .start_ingest(&run_request("run-bounds", imported, "Record it."))
        .await);
    assert_eq!(refused.state, "failed");
    let report = refused.report.as_ref().expect("the report");
    assert!(report.proposals.is_empty(), "no proposal was claimed");
    assert_eq!(report.chunks[0].state, "failed");
    assert!(
        report.chunks[0]
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("falls outside the chunk"),
        "{:?}",
        report.chunks[0]
    );
    assert!(settled_texts(&fixture.store.connection()).await.is_empty());

    // The refusal is deterministic, so no resume re-prompts the extractor: a handle that binds no
    // collaborator still answers the ended run unchanged.
    let bare = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        &fixture.mind,
        &fixture.repos,
    )
    .await);
    assert_eq!(
        ok(bare.resume_ingest("run-bounds").await),
        refused,
        "a deterministic extractor refusal is terminal"
    );

    // An unknown member in the reviewer's reply fails the closed schema: the chunk fails and the
    // claim never settles, but the extracted claim is still reported as a failed proposal.
    let (extractor, _) = scripted(|request| {
        let claim = whole_chunk_claim(request);
        let mut second = claim.clone();
        second["content"]["text"] = json!("a second claim from the same span");
        Ok(json!({ "claims": [claim, second] }))
    });
    let (reviewer, _) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported",
                    "confidence": 1,
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let handle = reopen_with(
        &fixture,
        bindings(extractor, reviewer, Arc::new(AutoPolicy)),
    )
    .await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.schema", "schema line\n"))
        .await);
    let refused = ok(handle
        .start_ingest(&run_request("run-schema", imported, "Record it."))
        .await);
    assert_eq!(refused.state, "failed");
    let report = refused.report.as_ref().expect("the report");
    assert_eq!(
        report.proposals.len(),
        2,
        "every extracted claim is accounted for, even without a usable review"
    );
    for proposal in &report.proposals {
        assert_eq!(proposal.outcome, ProposalOutcome::Failed);
        assert!(
            proposal.action.is_none()
                && proposal.reviewer_digest.is_none()
                && proposal.reason.is_none(),
            "an unreviewed claim is never credited with a reviewer decision: {proposal:?}"
        );
        assert!(
            proposal
                .detail
                .as_deref()
                .unwrap_or_default()
                .contains("closed schema"),
            "{proposal:?}"
        );
    }
    assert_eq!(report.chunks[0].state, "failed");
    assert!(
        report.chunks[0]
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("closed schema"),
        "{:?}",
        report.chunks[0]
    );
    assert!(settled_texts(&fixture.store.connection()).await.is_empty());
    // A deterministic reviewer refusal is not re-prompted either.
    assert_eq!(
        ok(bare.resume_ingest("run-schema").await),
        refused,
        "a deterministic reviewer refusal is terminal"
    );
}

#[tokio::test]
async fn a_held_settlement_stays_pending_and_is_not_retried_on_resume() {
    let (extractor, extractor_calls) =
        scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (reviewer, reviewer_calls) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let fixture = fixture_with(bindings(extractor, reviewer, Arc::new(HoldPolicy))).await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.held", "held line\n"))
        .await);
    let status = ok(fixture
        .handle
        .start_ingest(&run_request("run-held", imported, "Record it."))
        .await);

    assert_eq!(status.state, "partial", "{status:?}");
    let report = status.report.as_ref().expect("the report");
    assert_eq!(report.chunks[0].state, "pending");
    let proposal = &report.proposals[0];
    assert_eq!(proposal.outcome, ProposalOutcome::Pending);
    assert!(
        proposal.candidate_id.is_some(),
        "the capture staged a candidate"
    );
    assert!(
        proposal
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("reviews production by hand"),
        "{proposal:?}"
    );
    assert!(settled_texts(&fixture.store.connection()).await.is_empty());

    // A resume binds no collaborator at all: the hold is a human decision, not unfinished work.
    let bare = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        &fixture.mind,
        &fixture.repos,
    )
    .await);
    assert_eq!(
        ok(bare.resume_ingest("run-held").await),
        status,
        "a resume of a held run answers the journal unchanged"
    );
    assert_eq!(extractor_calls.load(Ordering::SeqCst), 1);
    assert_eq!(reviewer_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_missing_or_rebound_collaborator_refuses_before_any_model_call() {
    let fixture = fixture().await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.preflight", "preflight line\n"))
        .await);

    // A handle with a publisher but no bound extractor/reviewer/policy.
    let bare = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        &fixture.mind,
        &fixture.repos,
    )
    .await)
    .with_journal_publisher(journal_dir(fixture.journal.clone()));
    let refusal = rejected(
        bare.start_ingest(&run_request("run-bare", imported.clone(), "Record it."))
            .await,
    );
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput, "{refusal:?}");
    assert!(
        refusal.message.contains("binds no extractor"),
        "the refusal names the missing binding: {refusal:?}"
    );
    let journaled = ok(bare.ingest_status("run-bare").await);
    assert_eq!(journaled.state, "declared", "the run did not advance");
    assert!(journaled.report.is_none(), "no report was fabricated");

    // A provider bound under another implementation than the run recorded.
    let (extractor, extractor_calls) =
        scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (reviewer, _) = scripted(|_| Ok(json!({ "decisions": [] })));
    let mut providers = bindings(extractor, reviewer, Arc::new(AutoPolicy));
    providers.extractor.descriptor.implementation = "reasoner.other".to_owned();
    let rebound = reopen_with(&fixture, providers).await;
    let refusal = rejected(
        rebound
            .start_ingest(&run_request("run-bare", imported, "Record it."))
            .await,
    );
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput, "{refusal:?}");
    assert!(
        refusal.message.contains("bound extractor"),
        "the refusal names the rebound role: {refusal:?}"
    );
    assert_eq!(extractor_calls.load(Ordering::SeqCst), 0, "no model call");
    assert_eq!(ok(bare.ingest_status("run-bare").await), journaled);
}

/// The blocking mock only overlaps on a multi-thread runtime, as a real awaited provider call does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn in_flight_role_calls_never_exceed_the_bound_and_zero_is_refused() {
    let in_flight = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&in_flight);
    let high = Arc::clone(&peak);
    let (extractor, _) = scripted(move |request| {
        let now = observed.fetch_add(1, Ordering::SeqCst) + 1;
        high.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(20));
        observed.fetch_sub(1, Ordering::SeqCst);
        Ok(json!({ "claims": [whole_chunk_claim(request)] }))
    });
    let (reviewer, _) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let fixture = fixture_with(bindings(extractor, reviewer, Arc::new(AutoPolicy))).await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.five", "one\ntwo\nthree\nfour\nfive\n"))
        .await);
    let status = ok(fixture
        .handle
        .start_ingest(&run_request_at("run-five", imported, "Record it.", 2))
        .await);
    assert_eq!(status.state, "completed", "{status:?}");
    assert_eq!(
        status.report.as_ref().expect("the report").proposals.len(),
        5
    );
    assert_eq!(
        peak.load(Ordering::SeqCst),
        2,
        "the bound is reached but never exceeded"
    );

    // A journaled bound that is not positive refuses before any role call.
    let mut manifest = serde_json::to_value(&status.manifest).expect("the manifest");
    manifest["concurrency"] = json!(0);
    let digest = ok(jcs_sha256_hex(&manifest));
    sqlx::query(
        "UPDATE ingest_runs SET manifest_json = ?, manifest_digest = ?, state = 'declared', \
         report_json = NULL WHERE space_id = ? AND run_id = 'run-five'",
    )
    .bind(manifest.to_string())
    .bind(&digest)
    .bind(&fixture.mind)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("journal a non-positive bound");
    sqlx::query(
        "UPDATE ingest_chunks SET state = 'declared', extractor_output_json = NULL, \
         extractor_digest = NULL, reviewer_output_json = NULL, reviewer_digest = NULL, \
         reason = NULL WHERE space_id = ? AND run_id = 'run-five'",
    )
    .bind(&fixture.mind)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("reset the chunk checkpoints");
    let refusal = rejected(fixture.handle.resume_ingest("run-five").await);
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput, "{refusal:?}");
    assert!(
        refusal.message.contains("not positive"),
        "the refusal names the bound: {refusal:?}"
    );
}

#[tokio::test]
async fn a_resume_revalidates_completed_checkpoints_and_duplicates_no_record() {
    let fixture = fixture().await;
    let (extractor, extractor_calls) =
        scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (reviewer, reviewer_calls) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        if payload["chunk_text"]
            .as_str()
            .unwrap_or_default()
            .contains("beta")
        {
            return Err(SpiError::ReasonerFailed(
                "the reviewer is unavailable".to_owned(),
            ));
        }
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let first = reopen_with(
        &fixture,
        bindings(
            Arc::clone(&extractor),
            Arc::clone(&reviewer),
            Arc::new(AutoPolicy),
        ),
    )
    .await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.partial", "alpha line\nbeta line\n"))
        .await);
    let partial = ok(first
        .start_ingest(&run_request("run-partial", imported, "Record it."))
        .await);
    assert_eq!(partial.state, "partial", "{partial:?}");
    let report = partial.report.as_ref().expect("the report");
    assert_eq!(
        report.proposals.len(),
        2,
        "the settled chunk and the failed reviewer's extracted claim are both accounted for"
    );
    assert_eq!(report.proposals[0].outcome, ProposalOutcome::Committed);
    assert_eq!(
        report.proposals[1].outcome,
        ProposalOutcome::Failed,
        "an unreviewed claim is reported as a failed proposal"
    );
    assert!(
        report.proposals[1].action.is_none()
            && report.proposals[1].reviewer_digest.is_none()
            && report.proposals[1].reason.is_none(),
        "a failed reviewer leaves no fabricated decision behind: {:?}",
        report.proposals[1]
    );
    assert_eq!(extractor_calls.load(Ordering::SeqCst), 2);
    assert_eq!(reviewer_calls.load(Ordering::SeqCst), 2);
    let settled = settled_texts(&fixture.store.connection()).await;
    assert_eq!(settled.len(), 1, "{settled:?}");

    // A reopened handle with a working reviewer finishes the failed chunk alone.
    let (resume_reviewer, resume_reviewer_calls) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported after the retry",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let second = reopen_with(
        &fixture,
        bindings(
            Arc::clone(&extractor),
            Arc::clone(&resume_reviewer),
            Arc::new(AutoPolicy),
        ),
    )
    .await;
    let completed = ok(second.resume_ingest("run-partial").await);
    assert_eq!(completed.state, "completed", "{completed:?}");
    assert_eq!(
        extractor_calls.load(Ordering::SeqCst),
        2,
        "the durable extractor checkpoints are not called again"
    );
    assert_eq!(
        resume_reviewer_calls.load(Ordering::SeqCst),
        1,
        "only the failed chunk is reviewed"
    );
    let report = completed.report.as_ref().expect("the report");
    assert_eq!(report.proposals.len(), 2);
    assert!(report
        .proposals
        .iter()
        .all(|proposal| proposal.outcome == ProposalOutcome::Committed));
    let retried = &report.proposals[1];
    assert_eq!(
        retried.action,
        Some(methodology::ReviewAction::Accept),
        "the successful retry's own decision replaces the missing one"
    );
    assert_eq!(retried.reason.as_deref(), Some("supported after the retry"));
    assert_eq!(
        retried.reviewer_digest.as_deref().map(str::len),
        Some(64),
        "the successful retry names its own reviewer output"
    );
    let record_ids: BTreeSet<&str> = report
        .proposals
        .iter()
        .flat_map(|proposal| proposal.record_ids.iter().map(String::as_str))
        .collect();
    assert_eq!(record_ids.len(), 2, "each proposal settled its own record");
    let settled = settled_texts(&fixture.store.connection()).await;
    assert_eq!(settled.len(), 2, "no record was duplicated: {settled:?}");
    assert_eq!(
        ok(second.resume_ingest("run-partial").await),
        completed,
        "a completed run answers its journal unchanged"
    );
    assert_eq!(resume_reviewer_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_resume_after_a_reviewer_checkpoint_reuses_the_stored_output() {
    let fixture = fixture().await;
    let (extractor, extractor_calls) =
        scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (reviewer, reviewer_calls) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let policy_calls = Arc::new(AtomicUsize::new(0));
    let handle = reopen_with(
        &fixture,
        bindings(
            Arc::clone(&extractor),
            Arc::clone(&reviewer),
            Arc::new(CountingPolicy {
                calls: Arc::clone(&policy_calls),
                decision: PolicyDecision::AutoSettle,
            }),
        ),
    )
    .await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.reviewed", "reviewed line\n"))
        .await);
    let completed = ok(handle
        .start_ingest(&run_request("run-reviewed", imported, "Record it."))
        .await);
    assert_eq!(completed.state, "completed", "{completed:?}");
    let settled = completed.report.as_ref().expect("the report");
    let record_ids = settled.proposals[0].record_ids.clone();
    assert_eq!(extractor_calls.load(Ordering::SeqCst), 1);
    assert_eq!(reviewer_calls.load(Ordering::SeqCst), 1);
    assert_eq!(policy_calls.load(Ordering::SeqCst), 1);

    // Stop after the reviewer checkpoint, before the chunk settles.
    sqlx::query("DELETE FROM ingest_proposals WHERE space_id = ? AND run_id = 'run-reviewed'")
        .bind(&fixture.mind)
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("drop the proposal journal");
    sqlx::query(
        "UPDATE ingest_chunks SET state = 'reviewing', reason = NULL \
         WHERE space_id = ? AND run_id = 'run-reviewed'",
    )
    .bind(&fixture.mind)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("rewind the chunk");

    // Neither a new role call nor a new policy decision may happen: the checkpoints and the review
    // receipt are the authority.
    let (unused_extractor, unused_extractor_calls) = scripted(|_| {
        Err(SpiError::ReasonerFailed(
            "the extractor must not run".to_owned(),
        ))
    });
    let (unused_reviewer, unused_reviewer_calls) = scripted(|_| {
        Err(SpiError::ReasonerFailed(
            "the reviewer must not run".to_owned(),
        ))
    });
    let resume_policy_calls = Arc::new(AtomicUsize::new(0));
    let resumed = reopen_with(
        &fixture,
        bindings(
            unused_extractor,
            unused_reviewer,
            Arc::new(CountingPolicy {
                calls: Arc::clone(&resume_policy_calls),
                decision: PolicyDecision::Reject {
                    reason: "the recorded decision must stand".to_owned(),
                },
            }),
        ),
    )
    .await;
    let recovered = ok(resumed.resume_ingest("run-reviewed").await);
    assert_eq!(recovered.state, "completed", "{recovered:?}");
    assert_eq!(
        unused_extractor_calls.load(Ordering::SeqCst),
        0,
        "the extractor checkpoint is not rerun"
    );
    assert_eq!(
        unused_reviewer_calls.load(Ordering::SeqCst),
        0,
        "the reviewer checkpoint is not rerun"
    );
    assert_eq!(
        resume_policy_calls.load(Ordering::SeqCst),
        0,
        "a recorded review is not decided again"
    );
    let recovered_report = recovered.report.as_ref().expect("the report");
    assert_eq!(recovered_report.proposals.len(), 1);
    assert_eq!(
        recovered_report.proposals[0].outcome,
        ProposalOutcome::Committed
    );
    assert_eq!(
        recovered_report.proposals[0].record_ids, record_ids,
        "the stored decision's records are reused"
    );
    assert_eq!(settled_texts(&fixture.store.connection()).await.len(), 1);
}

#[tokio::test]
async fn retryable_pending_is_retried_while_a_policy_hold_is_not() {
    let fixture = fixture().await;
    let (extractor, _) = scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (reviewer, _) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let auto_handle = reopen_with(
        &fixture,
        bindings(
            Arc::clone(&extractor),
            Arc::clone(&reviewer),
            Arc::new(AutoPolicy),
        ),
    )
    .await;
    let hold_handle = reopen_with(
        &fixture,
        bindings(
            Arc::clone(&extractor),
            Arc::clone(&reviewer),
            Arc::new(HoldPolicy),
        ),
    )
    .await;

    // A policy hold is a human decision that no resume retakes.
    let held = ok(fixture
        .handle
        .import_documents(&one_document("spec.hold", "held line\n"))
        .await);
    let held_status = ok(hold_handle
        .start_ingest(&run_request("run-hold", held, "Record it."))
        .await);
    assert_eq!(held_status.state, "partial", "{held_status:?}");

    // A settled run re-journaled as an uncertain capture/review: the same proposal identity must be
    // retried and resolved from the recorded review receipt.
    let retried = ok(fixture
        .handle
        .import_documents(&one_document("spec.retry", "retried line\n"))
        .await);
    let settled = ok(auto_handle
        .start_ingest(&run_request("run-retry", retried, "Record it."))
        .await);
    assert_eq!(settled.state, "completed", "{settled:?}");
    let settled_report = settled.report.as_ref().expect("the report");
    let proposal_id = settled_report.proposals[0].proposal_id.clone();
    let records = settled_texts(&fixture.store.connection()).await;
    assert_eq!(records.len(), 1, "{records:?}");
    sqlx::query(
        "UPDATE ingest_proposals SET outcome = 'pending', retryable = 1, \
         record_ids_json = '[]', review_receipt_id = NULL \
         WHERE space_id = ? AND run_id = 'run-retry'",
    )
    .bind(&fixture.mind)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("journal an uncertain settlement");
    sqlx::query(
        "UPDATE ingest_chunks SET state = 'pending' WHERE space_id = ? AND run_id = 'run-retry'",
    )
    .bind(&fixture.mind)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("hold the retryable chunk");

    // The resume binds a policy that would drop: neither the hold nor the recorded review may be
    // decided again.
    let resume_calls = Arc::new(AtomicUsize::new(0));
    let resumed = reopen_with(
        &fixture,
        bindings(
            Arc::clone(&extractor),
            Arc::clone(&reviewer),
            Arc::new(CountingPolicy {
                calls: Arc::clone(&resume_calls),
                decision: PolicyDecision::Reject {
                    reason: "the recorded decision must stand".to_owned(),
                },
            }),
        ),
    )
    .await;
    assert_eq!(
        ok(resumed.resume_ingest("run-hold").await),
        held_status,
        "a policy hold is not retried"
    );
    let retried_status = ok(resumed.resume_ingest("run-retry").await);
    assert_eq!(retried_status.state, "completed", "{retried_status:?}");
    let retried_report = retried_status.report.as_ref().expect("the report");
    assert_eq!(retried_report.proposals.len(), 1);
    assert_eq!(retried_report.proposals[0].proposal_id, proposal_id);
    assert_eq!(
        retried_report.proposals[0].outcome,
        ProposalOutcome::Committed
    );
    assert_eq!(
        resume_calls.load(Ordering::SeqCst),
        0,
        "no policy decision was re-evaluated"
    );
    assert_eq!(
        settled_texts(&fixture.store.connection()).await,
        records,
        "the existing record is reused, not duplicated"
    );
}

/// The one review receipt the ingest run staged, with its status.
async fn review_receipt(fixture: &Fixture) -> (String, String) {
    sqlx::query_as(
        "SELECT receipt_id, status FROM memory_receipts \
         WHERE space_id = ? AND op = 'memory.candidates.review'",
    )
    .bind(&fixture.mind)
    .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("the run staged one review receipt")
}

/// A review whose staging committed but whose settlement never did recovers on resume: the staged
/// receipt settles in place under the same identity, with no new policy decision and no new record.
#[tokio::test]
async fn an_interrupted_review_settlement_resumes_the_staged_receipt() {
    let fixture = fixture().await;
    let (extractor, _) = scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (reviewer, _) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let policy_calls = Arc::new(AtomicUsize::new(0));
    let handle = reopen_with(
        &fixture,
        bindings(
            Arc::clone(&extractor),
            Arc::clone(&reviewer),
            Arc::new(CountingPolicy {
                calls: Arc::clone(&policy_calls),
                decision: PolicyDecision::AutoSettle,
            }),
        ),
    )
    .await;

    // The fault seam: the review's settlement update aborts after its staging committed, leaving
    // the receipt pending and its publication already out.
    sqlx::query(
        "CREATE TRIGGER interrupt_review_settlement BEFORE UPDATE ON memory_journal \
         WHEN OLD.op = 'memory.candidates.review' \
         BEGIN SELECT RAISE(ABORT, 'interrupted review settlement'); END",
    )
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("install the settlement fault");

    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.staged", "staged line\n"))
        .await);
    let interrupted = ok(handle
        .start_ingest(&run_request("run-staged", imported, "Record it."))
        .await);
    assert_eq!(interrupted.state, "partial", "{interrupted:?}");
    assert_eq!(policy_calls.load(Ordering::SeqCst), 1);
    let report = interrupted.report.as_ref().expect("the report");
    assert_eq!(report.proposals.len(), 1);
    let proposal_id = report.proposals[0].proposal_id.clone();
    assert_eq!(report.proposals[0].outcome, ProposalOutcome::Pending);
    let (receipt_id, status) = review_receipt(&fixture).await;
    assert_eq!(
        status, "pending",
        "the staged review receipt is durable but unsettled"
    );
    assert_eq!(
        settled_texts(&fixture.store.connection()).await.len(),
        1,
        "the staged publication is already out"
    );
    sqlx::query("DROP TRIGGER interrupt_review_settlement")
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("remove the settlement fault");

    // The resume binds a policy that would reject: the staged receipt is the authority.
    let resume_calls = Arc::new(AtomicUsize::new(0));
    let resumed = reopen_with(
        &fixture,
        bindings(
            Arc::clone(&extractor),
            Arc::clone(&reviewer),
            Arc::new(CountingPolicy {
                calls: Arc::clone(&resume_calls),
                decision: PolicyDecision::Reject {
                    reason: "the staged decision must stand".to_owned(),
                },
            }),
        ),
    )
    .await;
    let completed = ok(resumed.resume_ingest("run-staged").await);
    assert_eq!(completed.state, "completed", "{completed:?}");
    assert_eq!(
        resume_calls.load(Ordering::SeqCst),
        0,
        "a staged review is not decided again"
    );
    let report = completed.report.as_ref().expect("the report");
    assert_eq!(report.proposals.len(), 1);
    assert_eq!(
        report.proposals[0].proposal_id, proposal_id,
        "the same identity resumes"
    );
    assert_eq!(report.proposals[0].outcome, ProposalOutcome::Committed);
    let (settled_receipt_id, status) = review_receipt(&fixture).await;
    assert_eq!(
        settled_receipt_id, receipt_id,
        "the staged receipt settled in place"
    );
    assert_eq!(status, "committed");
    assert_eq!(
        settled_texts(&fixture.store.connection()).await.len(),
        1,
        "no record was duplicated"
    );
}

/// A replay whose candidate is gone answers a failed proposal and a terminal report, not a
/// whole-run refusal: the missing candidate is the settlement's own answer, not the admission's.
#[tokio::test]
async fn a_replayed_settlement_with_a_missing_candidate_reports_a_failed_proposal() {
    let fixture = fixture().await;
    let (extractor, _) = scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (reviewer, _) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let handle = reopen_with(
        &fixture,
        bindings(
            Arc::clone(&extractor),
            Arc::clone(&reviewer),
            Arc::new(AutoPolicy),
        ),
    )
    .await;
    sqlx::query(
        "CREATE TRIGGER interrupt_review_settlement BEFORE UPDATE ON memory_journal \
         WHEN OLD.op = 'memory.candidates.review' \
         BEGIN SELECT RAISE(ABORT, 'interrupted review settlement'); END",
    )
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("install the settlement fault");

    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.evicted", "evicted line\n"))
        .await);
    let interrupted = ok(handle
        .start_ingest(&run_request("run-evicted", imported, "Record it."))
        .await);
    assert_eq!(interrupted.state, "partial", "{interrupted:?}");
    let report = interrupted.report.as_ref().expect("the report");
    assert_eq!(report.proposals[0].outcome, ProposalOutcome::Pending);
    let candidate_id = report.proposals[0]
        .candidate_id
        .clone()
        .expect("the capture staged a candidate");
    sqlx::query("DROP TRIGGER interrupt_review_settlement")
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("remove the settlement fault");
    // The candidate is drained before the resume replays the staged settlement.
    sqlx::query("DELETE FROM memory_candidates WHERE candidate_id = ?")
        .bind(&candidate_id)
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("evict the candidate");

    let resumed = reopen_with(
        &fixture,
        bindings(extractor, reviewer, Arc::new(AutoPolicy)),
    )
    .await;
    let finished = ok(resumed.resume_ingest("run-evicted").await);
    assert_eq!(
        finished.state, "failed",
        "the run accounts for the missing candidate: {finished:?}"
    );
    let report = finished.report.as_ref().expect("the report");
    assert_eq!(report.proposals.len(), 1);
    assert_eq!(report.proposals[0].outcome, ProposalOutcome::Failed);
    assert!(
        report.proposals[0]
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("candidate"),
        "{:?}",
        report.proposals[0]
    );
    // The failed proposal is terminal: a bare handle answers the ended run unchanged.
    let bare = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        &fixture.mind,
        &fixture.repos,
    )
    .await);
    assert_eq!(
        ok(bare.resume_ingest("run-evicted").await),
        finished,
        "the missing candidate is not retried forever"
    );
}

#[tokio::test]
async fn an_interrupted_duplicate_claim_resumes_as_a_duplicate() {
    let fixture = fixture().await;
    let (extractor, _) = scripted(|request| {
        let claim = whole_chunk_claim(request);
        Ok(json!({ "claims": [claim.clone(), claim] }))
    });
    let (reviewer, _) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let handle = reopen_with(
        &fixture,
        bindings(extractor, reviewer, Arc::new(AutoPolicy)),
    )
    .await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.duplicate", "duplicate line\n"))
        .await);
    let completed = ok(handle
        .start_ingest(&run_request("run-duplicate", imported, "Record it."))
        .await);
    assert_eq!(completed.state, "completed", "{completed:?}");
    let report = completed.report.as_ref().expect("the report");
    assert_eq!(report.proposals.len(), 2);
    assert_eq!(report.proposals[0].outcome, ProposalOutcome::Committed);
    assert_eq!(report.proposals[1].outcome, ProposalOutcome::Rejected);
    assert!(
        report.proposals[1]
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("duplicate"),
        "{:?}",
        report.proposals[1]
    );
    assert_eq!(settled_texts(&fixture.store.connection()).await.len(), 1);

    // Stop after the first claim was recorded, before the duplicate was.
    sqlx::query(
        "DELETE FROM ingest_proposals \
         WHERE space_id = ? AND run_id = 'run-duplicate' AND claim_index = 1",
    )
    .bind(&fixture.mind)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("drop the duplicate row");
    sqlx::query(
        "UPDATE ingest_chunks SET state = 'reviewing' \
         WHERE space_id = ? AND run_id = 'run-duplicate'",
    )
    .bind(&fixture.mind)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("rewind the chunk");

    let recovered = ok(handle.resume_ingest("run-duplicate").await);
    assert_eq!(recovered.state, "completed", "{recovered:?}");
    let report = recovered.report.as_ref().expect("the report");
    assert_eq!(report.proposals.len(), 2, "the duplicate is re-recorded");
    let duplicate = report
        .proposals
        .iter()
        .find(|proposal| proposal.index == 1)
        .expect("the duplicate proposal");
    assert_eq!(duplicate.outcome, ProposalOutcome::Rejected);
    assert!(
        duplicate
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("duplicate"),
        "{duplicate:?}"
    );
    assert_eq!(
        settled_texts(&fixture.store.connection()).await.len(),
        1,
        "the identical claim never becomes a second record"
    );
}

#[tokio::test]
async fn a_denied_start_refuses_before_the_methodology_is_interpreted() {
    let fixture = fixture().await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.denied", "denied line\n"))
        .await);
    let unsupported = {
        let mut request = run_request("run-denied-unsupported", imported.clone(), "Record it.");
        request.methodology_version = "methodology-1".to_owned();
        request
    };

    // The Mind's owner grant is the only live grant; revoking it is the host's revocation.
    sqlx::query("UPDATE memory_grants SET revoked_at = '2026-12-08T00:00:00Z' WHERE space_id = ?")
        .bind(&fixture.mind)
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("revoke the owner grant");

    // A supported and an unsupported methodology answer the identical live-grant refusal: the
    // grant is read before any part of the request is interpreted.
    let supported_refusal = rejected(
        fixture
            .handle
            .start_ingest(&run_request("run-denied", imported, "Record it."))
            .await,
    );
    let unsupported_refusal = rejected(fixture.handle.start_ingest(&unsupported).await);
    assert_eq!(supported_refusal, unsupported_refusal);
    assert_eq!(supported_refusal.code, SpokeRejectCode::NotAuthorized);
    let journaled: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ingest_runs WHERE space_id = ? AND run_id LIKE 'run-denied%'",
    )
    .bind(&fixture.mind)
    .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("the journal count");
    assert_eq!(journaled, 0, "a denied start journals no run");
}

#[tokio::test]
async fn a_persisted_unsupported_methodology_is_refused_before_any_role_call() {
    let fixture = fixture().await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.legacy", "legacy line\n"))
        .await);
    ok(fixture
        .handle
        .start_ingest(&run_request("run-legacy", imported, "Record it."))
        .await);

    // Rewind the journal to the s01 shape: a declared run whose manifest names `methodology-1`
    // and whose chunks carry no checkpoint.
    let mut manifest: Value = sqlx::query_scalar(
        "SELECT manifest_json FROM ingest_runs WHERE space_id = ? AND run_id = 'run-legacy'",
    )
    .bind(&fixture.mind)
    .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .map(|json: String| serde_json::from_str(&json).expect("the manifest"))
    .expect("the journaled manifest");
    manifest["methodology_version"] = json!("methodology-1");
    let digest = ok(jcs_sha256_hex(&manifest));
    sqlx::query(
        "UPDATE ingest_runs SET manifest_json = ?, manifest_digest = ?, state = 'declared', \
         report_json = NULL WHERE space_id = ? AND run_id = 'run-legacy'",
    )
    .bind(manifest.to_string())
    .bind(&digest)
    .bind(&fixture.mind)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("rewrite the manifest");
    sqlx::query(
        "UPDATE ingest_chunks SET state = 'declared', extractor_output_json = NULL, \
         extractor_digest = NULL, reviewer_output_json = NULL, reviewer_digest = NULL, \
         reason = NULL WHERE space_id = ? AND run_id = 'run-legacy'",
    )
    .bind(&fixture.mind)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("rewind the chunks");
    let declared = ok(fixture.handle.ingest_status("run-legacy").await);

    let (extractor, extractor_calls) =
        scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (reviewer, reviewer_calls) = scripted(|_| Ok(json!({ "decisions": [] })));
    let handle = reopen_with(
        &fixture,
        bindings(extractor, reviewer, Arc::new(AutoPolicy)),
    )
    .await;
    let refusal = rejected(handle.resume_ingest("run-legacy").await);
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput, "{refusal:?}");
    assert!(
        refusal.message.contains("methodology-1"),
        "the refusal names the recorded methodology: {refusal:?}"
    );
    assert_eq!(extractor_calls.load(Ordering::SeqCst), 0, "no model call");
    assert_eq!(reviewer_calls.load(Ordering::SeqCst), 0, "no model call");
    assert_eq!(
        ok(handle.ingest_status("run-legacy").await),
        declared,
        "an unsupported saved run stays exactly as journaled"
    );
}

#[tokio::test]
async fn a_retried_revision_reports_the_reviewed_claim() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_in = Arc::clone(&attempts);
    let (extractor, _) = scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (reviewer, reviewer_calls) = scripted(move |request| {
        if attempts_in.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(SpiError::ReasonerFailed(
                "the reviewer is unavailable".to_owned(),
            ));
        }
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "revise",
                    "kind": "clarified",
                    "reason": "restated from the chunk",
                    "content": { "text": "alpha restated" },
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let fixture = fixture_with(bindings(
        Arc::clone(&extractor),
        Arc::clone(&reviewer),
        Arc::new(AutoPolicy),
    ))
    .await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.revised", "alpha line\n"))
        .await);
    let partial = ok(fixture
        .handle
        .start_ingest(&run_request("run-revised", imported, "Record it."))
        .await);
    assert_eq!(
        partial.state, "failed",
        "a run whose only chunk failed records nothing: {partial:?}"
    );
    let failed = &partial.report.as_ref().expect("the report").proposals[0];
    assert_eq!(failed.outcome, ProposalOutcome::Failed);
    assert_eq!(
        failed.text, "alpha line",
        "the extractor's claim is journaled"
    );

    let resumed = reopen_with(
        &fixture,
        bindings(extractor, reviewer, Arc::new(AutoPolicy)),
    )
    .await;
    let completed = ok(resumed.resume_ingest("run-revised").await);
    assert_eq!(completed.state, "completed", "{completed:?}");
    assert_eq!(reviewer_calls.load(Ordering::SeqCst), 2);
    let revised = &completed.report.as_ref().expect("the report").proposals[0];
    assert_eq!(revised.outcome, ProposalOutcome::Committed);
    assert_eq!(revised.action, Some(methodology::ReviewAction::Revise));
    assert_eq!(revised.kind, "clarified", "the revision's kind is reported");
    assert_eq!(
        revised.text, "alpha restated",
        "the revision's text is reported"
    );
    assert_eq!(
        settled_texts(&fixture.store.connection()).await,
        BTreeSet::from(["alpha restated".to_owned()]),
        "the report and the settled record describe the same claim"
    );
}

/// A policy that rejects, counting every evaluation it is asked for.
fn rejecting_policy(calls: Arc<AtomicUsize>, reason: &'static str) -> Arc<dyn PolicyHook> {
    Arc::new(CountingPolicy {
        calls,
        decision: PolicyDecision::Reject {
            reason: reason.to_owned(),
        },
    })
}

#[tokio::test]
async fn a_recovered_policy_drop_keeps_its_reason() {
    let fixture = fixture().await;
    let (extractor, _) = scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (reviewer, _) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let policy_calls = Arc::new(AtomicUsize::new(0));
    let handle = reopen_with(
        &fixture,
        bindings(
            Arc::clone(&extractor),
            Arc::clone(&reviewer),
            rejecting_policy(Arc::clone(&policy_calls), "the owner refuses this claim"),
        ),
    )
    .await;

    // Fault window A: the drop's review receipt is staged, its settlement never commits.
    sqlx::query(
        "CREATE TRIGGER interrupt_review_settlement BEFORE UPDATE ON memory_journal \
         WHEN OLD.op = 'memory.candidates.review' \
         BEGIN SELECT RAISE(ABORT, 'interrupted review settlement'); END",
    )
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("install the settlement fault");
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.stageddrop", "staged drop line\n"))
        .await);
    let interrupted = ok(handle
        .start_ingest(&run_request("run-staged-drop", imported, "Record it."))
        .await);
    assert_eq!(interrupted.state, "partial", "{interrupted:?}");
    assert_eq!(policy_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        interrupted.report.as_ref().expect("the report").proposals[0].outcome,
        ProposalOutcome::Pending
    );
    assert_eq!(review_receipt(&fixture).await.1, "pending");

    // The first resume still meets the fault: the settlement stays uncertain and the staged
    // decision must survive the row it rewrites, or the next resume could never replay it.
    let resume_calls = Arc::new(AtomicUsize::new(0));
    let resumed = reopen_with(
        &fixture,
        bindings(
            Arc::clone(&extractor),
            Arc::clone(&reviewer),
            rejecting_policy(
                Arc::clone(&resume_calls),
                "the resumed policy must not decide",
            ),
        ),
    )
    .await;
    let uncertain = ok(resumed.resume_ingest("run-staged-drop").await);
    assert_eq!(uncertain.state, "partial", "{uncertain:?}");
    let still_pending = &uncertain.report.as_ref().expect("the report").proposals[0];
    assert_eq!(still_pending.outcome, ProposalOutcome::Pending);
    assert_eq!(review_receipt(&fixture).await.1, "pending");
    assert_eq!(
        resume_calls.load(Ordering::SeqCst),
        0,
        "an uncertain resume does not decide again"
    );
    sqlx::query("DROP TRIGGER interrupt_review_settlement")
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("remove the settlement fault");

    // The staged drop settles on the next resume with its recorded policy reason and no new
    // decision.
    let recovered = ok(resumed.resume_ingest("run-staged-drop").await);
    assert_eq!(recovered.state, "completed", "{recovered:?}");
    let dropped = &recovered.report.as_ref().expect("the report").proposals[0];
    assert_eq!(dropped.outcome, ProposalOutcome::Rejected);
    assert_eq!(
        dropped.detail.as_deref(),
        Some("the owner refuses this claim"),
        "the recorded policy reason explains the recovered drop"
    );
    assert_eq!(
        resume_calls.load(Ordering::SeqCst),
        0,
        "the recorded decision is not taken again"
    );
    assert_eq!(policy_calls.load(Ordering::SeqCst), 1);
    assert!(settled_texts(&fixture.store.connection()).await.is_empty());

    // Fault window B: the drop's receipt commits before its proposal row is written.
    sqlx::query(
        "CREATE TRIGGER interrupt_drop_proposal BEFORE INSERT ON ingest_proposals \
         WHEN NEW.outcome IN ('committed', 'rejected', 'failed') \
         BEGIN SELECT RAISE(ABORT, 'interrupted proposal write'); END",
    )
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("install the proposal fault");
    let committed_calls = Arc::new(AtomicUsize::new(0));
    let committing = reopen_with(
        &fixture,
        bindings(
            Arc::clone(&extractor),
            Arc::clone(&reviewer),
            rejecting_policy(Arc::clone(&committed_calls), "the owner refuses this claim"),
        ),
    )
    .await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.committeddrop", "committed drop line\n"))
        .await);
    let refused = rejected(
        committing
            .start_ingest(&run_request("run-committed-drop", imported, "Record it."))
            .await,
    );
    assert_eq!(refused.code, SpokeRejectCode::InternalError, "{refused:?}");
    assert_eq!(committed_calls.load(Ordering::SeqCst), 1);
    assert_eq!(review_receipt(&fixture).await.1, "committed");
    sqlx::query("DROP TRIGGER interrupt_drop_proposal")
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("remove the proposal fault");

    let recovered_calls = Arc::new(AtomicUsize::new(0));
    let recovered_handle = reopen_with(
        &fixture,
        bindings(
            Arc::clone(&extractor),
            Arc::clone(&reviewer),
            rejecting_policy(
                Arc::clone(&recovered_calls),
                "the resumed policy must not decide",
            ),
        ),
    )
    .await;
    let recovered = ok(recovered_handle.resume_ingest("run-committed-drop").await);
    assert_eq!(recovered.state, "completed", "{recovered:?}");
    let dropped = &recovered.report.as_ref().expect("the report").proposals[0];
    assert_eq!(dropped.outcome, ProposalOutcome::Rejected);
    assert_eq!(
        dropped.detail.as_deref(),
        Some("the owner refuses this claim"),
        "a committed drop keeps its recorded policy reason"
    );
    assert_eq!(
        recovered_calls.load(Ordering::SeqCst),
        0,
        "the committed decision is not taken again"
    );
    assert!(settled_texts(&fixture.store.connection()).await.is_empty());
}

#[tokio::test]
async fn a_staged_review_rechecks_the_live_review_grant() {
    let fixture = fixture().await;
    let (extractor, _) = scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (reviewer, _) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let handle = reopen_with(
        &fixture,
        bindings(
            Arc::clone(&extractor),
            Arc::clone(&reviewer),
            Arc::new(AutoPolicy),
        ),
    )
    .await;
    sqlx::query(
        "CREATE TRIGGER interrupt_review_settlement BEFORE UPDATE ON memory_journal \
         WHEN OLD.op = 'memory.candidates.review' \
         BEGIN SELECT RAISE(ABORT, 'interrupted review settlement'); END",
    )
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("install the settlement fault");
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.revoked", "revoked review line\n"))
        .await);
    let interrupted = ok(handle
        .start_ingest(&run_request("run-revoked", imported, "Record it."))
        .await);
    assert_eq!(interrupted.state, "partial", "{interrupted:?}");
    sqlx::query("DROP TRIGGER interrupt_review_settlement")
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("remove the settlement fault");
    let published = settled_texts(&fixture.store.connection()).await;
    assert_eq!(published.len(), 1, "the staged publication is already out");

    // Capture and Knowledge stay granted; the candidate review and record write do not. `admin`
    // would cover every capability, so it is dropped too.
    sqlx::query(
        "UPDATE memory_grants SET capabilities_json = \
         '[\"recall\",\"capture\",\"knowledge_read\",\"knowledge_write\"]' \
         WHERE space_id = ? AND subject_id IS NULL",
    )
    .bind(&fixture.mind)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("revoke review and records_write");
    let refusal = rejected(handle.resume_ingest("run-revoked").await);
    assert_eq!(
        refusal.code,
        SpokeRejectCode::NotFound,
        "the live candidate admission refuses exactly as a direct review replay does: {refusal:?}"
    );
    assert_eq!(review_receipt(&fixture).await.1, "pending");
    assert_eq!(
        settled_texts(&fixture.store.connection()).await,
        published,
        "nothing settled behind the revoked grant"
    );
    assert!(
        ok(fixture.handle.read_document("spec.revoked", 1).await)
            .bytes
            .contains("revoked review line"),
        "the Knowledge read the caller still holds keeps working"
    );

    sqlx::query(
        "UPDATE memory_grants SET capabilities_json = \
         '[\"recall\",\"capture\",\"review\",\"records_write\",\"knowledge_read\",\
           \"knowledge_write\",\"admin\"]' \
         WHERE space_id = ? AND subject_id IS NULL",
    )
    .bind(&fixture.mind)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("restore the review grant");
    let completed = ok(handle.resume_ingest("run-revoked").await);
    assert_eq!(completed.state, "completed", "{completed:?}");
    assert_eq!(review_receipt(&fixture).await.1, "committed");
    assert_eq!(
        settled_texts(&fixture.store.connection()).await.len(),
        1,
        "the restored grant settles the staged receipt once"
    );
}

/// A capture refusal inside `settle_proposal` ends its own transaction before anything else uses
/// the handle: the run still persists its report, and a later capture commits on the same lease.
#[tokio::test]
async fn a_refused_capture_ends_its_transaction_before_the_handle_serves_again() {
    let fixture = fixture().await;
    let (extractor, _) = scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (reviewer, _) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let handle = reopen_with(
        &fixture,
        bindings(extractor, reviewer, Arc::new(AutoPolicy)),
    )
    .await;
    // The first run creates the run's subject and captures under it.
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.settled", "settled line\n"))
        .await);
    let completed = ok(handle
        .start_ingest(&run_request("run-settled", imported, "Record it."))
        .await);
    assert_eq!(completed.state, "completed", "{completed:?}");

    // A fenced subject still passes the run's own subject step; the capture, which gates its write
    // on the subject, refuses inside its transaction.
    sqlx::query(
        "UPDATE memory_subjects SET status = 'fenced' \
         WHERE space_id = ? AND subject_id = 'subject_wren'",
    )
    .bind(&fixture.mind)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("fence the run's subject");
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.fenced", "fenced line\n"))
        .await);
    let refused = ok(handle
        .start_ingest(&run_request("run-fenced", imported, "Record it."))
        .await);
    let report = refused.report.as_ref().expect("the refused run's report");
    assert_eq!(report.proposals.len(), 1, "{report:?}");
    assert_eq!(
        report.proposals[0].outcome,
        ProposalOutcome::Failed,
        "{report:?}"
    );
    assert!(
        report.proposals[0]
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("the capture refused"),
        "the refusal is the capture's own: {:?}",
        report.proposals[0]
    );

    // The refused capture left no transaction open on the handle: a restored subject commits.
    sqlx::query(
        "UPDATE memory_subjects SET status = 'active' \
         WHERE space_id = ? AND subject_id = 'subject_wren'",
    )
    .bind(&fixture.mind)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("restore the run's subject");
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.restored", "restored line\n"))
        .await);
    let completed = ok(handle
        .start_ingest(&run_request("run-restored", imported, "Record it."))
        .await);
    assert_eq!(completed.state, "completed", "{completed:?}");
}

#[tokio::test]
async fn a_stale_terminal_report_is_rebuilt_without_replaying_roles() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_in = Arc::clone(&attempts);
    let (extractor, _) = scripted(move |request| {
        if payload(request)["chunk_text"]
            .as_str()
            .unwrap_or_default()
            .contains("two")
            && attempts_in.fetch_add(1, Ordering::SeqCst) == 0
        {
            return Err(SpiError::ReasonerFailed(
                "the extractor is unavailable".to_owned(),
            ));
        }
        Ok(json!({ "claims": [whole_chunk_claim(request)] }))
    });
    let (reviewer, _) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let fixture = fixture_with(bindings(
        Arc::clone(&extractor),
        Arc::clone(&reviewer),
        Arc::new(AutoPolicy),
    ))
    .await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.stale", "one\ntwo\n"))
        .await);
    let partial = ok(fixture
        .handle
        .start_ingest(&run_request("run-stale", imported, "Record it."))
        .await);
    assert_eq!(partial.state, "partial", "{partial:?}");
    assert_eq!(
        partial.report.as_ref().expect("the report").proposals.len(),
        1,
        "the failed chunk recorded nothing"
    );

    // The retry commits the last chunk but stops before the final state/report write.
    sqlx::query(
        "CREATE TRIGGER interrupt_terminal_report BEFORE UPDATE ON ingest_runs \
         WHEN NEW.state IN ('completed', 'failed', 'partial') \
         BEGIN SELECT RAISE(ABORT, 'interrupted terminal report'); END",
    )
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("install the terminal fault");
    let retried = reopen_with(
        &fixture,
        bindings(
            Arc::clone(&extractor),
            Arc::clone(&reviewer),
            Arc::new(AutoPolicy),
        ),
    )
    .await;
    let refused = rejected(retried.resume_ingest("run-stale").await);
    assert_eq!(refused.code, SpokeRejectCode::InternalError, "{refused:?}");
    sqlx::query("DROP TRIGGER interrupt_terminal_report")
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("remove the terminal fault");
    let stale = ok(fixture.handle.ingest_status("run-stale").await);
    assert_eq!(
        stale.state, "extracting",
        "the pass never marked the run terminal"
    );
    assert_eq!(
        stale
            .report
            .as_ref()
            .expect("the old report")
            .proposals
            .len(),
        1,
        "the persisted report still describes the previous pass"
    );

    let (quiet_extractor, extractor_calls) =
        scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (quiet_reviewer, reviewer_calls) = scripted(|_| Ok(json!({ "decisions": [] })));
    let handle = reopen_with(
        &fixture,
        bindings(quiet_extractor, quiet_reviewer, Arc::new(AutoPolicy)),
    )
    .await;
    let completed = ok(handle.resume_ingest("run-stale").await);
    assert_eq!(completed.state, "completed", "{completed:?}");
    assert_eq!(
        completed
            .report
            .as_ref()
            .expect("the report")
            .proposals
            .len(),
        2,
        "the rebuild accounts for every terminal chunk"
    );
    assert_eq!(
        extractor_calls.load(Ordering::SeqCst),
        0,
        "no role is replayed to rebuild the report"
    );
    assert_eq!(reviewer_calls.load(Ordering::SeqCst), 0);
    assert_eq!(settled_texts(&fixture.store.connection()).await.len(), 2);
}

#[tokio::test]
async fn a_terminal_run_without_a_report_finalizes_without_a_provider() {
    let (extractor, extractor_calls) =
        scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (reviewer, reviewer_calls) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let fixture = fixture_with(bindings(extractor, reviewer, Arc::new(AutoPolicy))).await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.terminal", "one\n"))
        .await);

    // The pass settles every chunk and proposal but stops before its terminal report write.
    sqlx::query(
        "CREATE TRIGGER interrupt_terminal_report BEFORE UPDATE ON ingest_runs \
         WHEN NEW.state IN ('completed', 'failed', 'partial') \
         BEGIN SELECT RAISE(ABORT, 'interrupted terminal report'); END",
    )
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("install the terminal fault");
    let refused = rejected(
        fixture
            .handle
            .start_ingest(&run_request("run-terminal", imported, "Record it."))
            .await,
    );
    assert_eq!(refused.code, SpokeRejectCode::InternalError, "{refused:?}");
    sqlx::query("DROP TRIGGER interrupt_terminal_report")
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("remove the terminal fault");
    let ended = ok(fixture.handle.ingest_status("run-terminal").await);
    assert_eq!(ended.state, "extracting", "{ended:?}");
    assert!(
        ended.report.is_none(),
        "the interrupted pass never wrote its report"
    );

    // Every chunk is terminal, so a handle binding no extractor, reviewer, policy or publisher
    // finalizes the run from its journal alone.
    let handle = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        &fixture.mind,
        &fixture.repos,
    )
    .await);
    let completed = ok(handle.resume_ingest("run-terminal").await);
    assert_eq!(completed.state, "completed", "{completed:?}");
    assert_eq!(
        completed
            .report
            .as_ref()
            .expect("the rebuilt report")
            .proposals
            .len(),
        1,
        "the report accounts for the terminal chunk"
    );
    assert_eq!(extractor_calls.load(Ordering::SeqCst), 1);
    assert_eq!(reviewer_calls.load(Ordering::SeqCst), 1);
    assert_eq!(settled_texts(&fixture.store.connection()).await.len(), 1);
}

#[tokio::test]
async fn a_bound_above_the_supported_maximum_is_refused_without_journaling() {
    let fixture = fixture().await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.bound", "bound line\n"))
        .await);
    let over = 65;
    let refusal = rejected(
        fixture
            .handle
            .start_ingest(&run_request_at(
                "run-over",
                imported.clone(),
                "Record it.",
                over,
            ))
            .await,
    );
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput, "{refusal:?}");
    assert!(
        refusal.message.contains("exceeds the supported maximum"),
        "the refusal names the supported bound: {refusal:?}"
    );
    assert_eq!(
        rejected(fixture.handle.ingest_status("run-over").await).code,
        SpokeRejectCode::NotFound,
        "an out-of-range bound journals no run"
    );

    // A bound journaled by another writer is refused on resume, before any role call.
    let started = ok(fixture
        .handle
        .start_ingest(&run_request("run-bound", imported, "Record it."))
        .await);
    let mut manifest = serde_json::to_value(&started.manifest).expect("the manifest");
    manifest["concurrency"] = json!(over);
    // The JCS digest has no representation for this integer, so the journal carries a placeholder
    // digest: resume reads the manifest by run id and validates the bound before executing.
    let digest = "0".repeat(64);
    sqlx::query(
        "UPDATE ingest_runs SET manifest_json = ?, manifest_digest = ?, state = 'declared', \
         report_json = NULL WHERE space_id = ? AND run_id = 'run-bound'",
    )
    .bind(manifest.to_string())
    .bind(&digest)
    .bind(&fixture.mind)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("journal an out-of-range bound");
    sqlx::query(
        "UPDATE ingest_chunks SET state = 'declared', extractor_output_json = NULL, \
         extractor_digest = NULL, reviewer_output_json = NULL, reviewer_digest = NULL, \
         reason = NULL WHERE space_id = ? AND run_id = 'run-bound'",
    )
    .bind(&fixture.mind)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("rewind the chunk checkpoints");
    let (extractor, extractor_calls) =
        scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (reviewer, reviewer_calls) = scripted(|_| Ok(json!({ "decisions": [] })));
    let handle = reopen_with(
        &fixture,
        bindings(extractor, reviewer, Arc::new(AutoPolicy)),
    )
    .await;
    let refusal = rejected(handle.resume_ingest("run-bound").await);
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput, "{refusal:?}");
    assert!(
        refusal.message.contains("exceeds the supported maximum"),
        "the resume refusal names the supported bound: {refusal:?}"
    );
    assert_eq!(extractor_calls.load(Ordering::SeqCst), 0);
    assert_eq!(reviewer_calls.load(Ordering::SeqCst), 0);
}

/// The ceiling is a small explicit constant, not the semaphore's practical maximum: one, two and
/// the ceiling itself are accepted, and the next bound is refused.
#[tokio::test]
async fn the_concurrency_ceiling_serves_one_two_and_the_maximum() {
    let fixture = fixture().await;
    for (run_id, entry_id, bound) in [
        ("run-bound-one", "spec.one", 1),
        ("run-bound-two", "spec.two", 2),
        ("run-bound-max", "spec.max", 64),
    ] {
        let imported = ok(fixture
            .handle
            .import_documents(&one_document(entry_id, "bound line\n"))
            .await);
        let started = ok(fixture
            .handle
            .start_ingest(&run_request_at(run_id, imported, "Record it.", bound))
            .await);
        assert_eq!(started.state, "completed", "{run_id}: {started:?}");
        assert_eq!(started.manifest.concurrency, bound);
    }
}

/// The blocking mock only overlaps on a multi-thread runtime, as a real awaited provider call does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blocked_second_call_does_not_withhold_the_first_checkpoint() {
    /// Releases the blocked mock call however the test ends, so a failed assertion can never leave
    /// a worker spinning and hang the suite.
    struct Release(Arc<AtomicBool>);

    impl Drop for Release {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let release = Arc::new(AtomicBool::new(false));
    let _release_guard = Release(Arc::clone(&release));
    let release_in = Arc::clone(&release);
    let started = Arc::new(AtomicUsize::new(0));
    let started_in = Arc::clone(&started);
    let (extractor, _) = scripted(move |request| {
        started_in.fetch_add(1, Ordering::SeqCst);
        if payload(request)["chunk_text"]
            .as_str()
            .unwrap_or_default()
            .contains("two")
        {
            let deadline = std::time::Instant::now() + GATE_TIMEOUT;
            while !release_in.load(Ordering::SeqCst) {
                if std::time::Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        Ok(json!({ "claims": [whole_chunk_claim(request)] }))
    });
    let (reviewer, _) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let fixture = fixture().await;
    let running = reopen_with(
        &fixture,
        bindings(extractor, reviewer, Arc::new(AutoPolicy)),
    )
    .await;
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.slow", "one\ntwo\n"))
        .await);
    // The bound of two starts both calls; the second one never answers.
    let request = run_request_at("run-slow", imported, "Record it.", 2);
    let task = tokio::spawn(async move { running.start_ingest(&request).await });

    // The first reply becomes durable while the second call is still in flight.
    let connection = fixture.store.connection();
    let mut checkpointed = 0_i64;
    for _ in 0..500 {
        checkpointed = sqlx::query_scalar(
            "SELECT count(*) FROM ingest_chunks \
             WHERE space_id = ? AND run_id = 'run-slow' AND extractor_output_json IS NOT NULL",
        )
        .bind(&fixture.mind)
        .fetch_one(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("the checkpoint count");
        if checkpointed > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(checkpointed, 1, "the completed call was checkpointed");
    assert_eq!(
        started.load(Ordering::SeqCst),
        2,
        "the second call was still in flight when the first became durable"
    );

    // Interrupt the pass, then resume: only the unfinished call is repeated. The guard repeats this
    // signal on any earlier exit.
    task.abort();
    release.store(true, Ordering::SeqCst);
    let _ = task.await;
    let (quiet_extractor, extractor_calls) =
        scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (quiet_reviewer, reviewer_calls) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let resumed = reopen_with(
        &fixture,
        bindings(quiet_extractor, quiet_reviewer, Arc::new(AutoPolicy)),
    )
    .await;
    let completed = ok(resumed.resume_ingest("run-slow").await);
    assert_eq!(completed.state, "completed", "{completed:?}");
    assert_eq!(
        extractor_calls.load(Ordering::SeqCst),
        1,
        "only the unfinished call runs again"
    );
    assert_eq!(
        reviewer_calls.load(Ordering::SeqCst),
        2,
        "both chunks are reviewed once"
    );
    assert_eq!(settled_texts(&fixture.store.connection()).await.len(), 2);
}

/// A candidate read that never answered is not a settlement failure: the proposal stays pending
/// and retryable, and a resume that can read the candidate settles it exactly once.
#[tokio::test]
async fn a_transient_candidate_read_stays_retryable_and_settles_on_resume() {
    let (extractor, _) = scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (reviewer, _) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let fixture = fixture_with(bindings(extractor, reviewer, Arc::new(AutoPolicy))).await;
    // The capture commits and the read that follows cannot decode the row it staged: the protocol
    // answers that with the retryable `INTERNAL_ERROR` class, the same answer a read whose
    // transaction never began carries.
    sqlx::query(
        "CREATE TRIGGER unreadable_candidate AFTER INSERT ON memory_candidates \
         BEGIN UPDATE memory_candidates SET content_json = '{' \
         WHERE candidate_id = NEW.candidate_id; END",
    )
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("install the candidate fault");
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.unread", "unreadable line\n"))
        .await);
    let partial = ok(fixture
        .handle
        .start_ingest(&run_request("run-unread", imported, "Record it."))
        .await);
    assert_eq!(partial.state, "partial", "{partial:?}");
    let report = partial.report.as_ref().expect("the report");
    assert_eq!(report.proposals.len(), 1);
    assert_eq!(
        report.proposals[0].outcome,
        ProposalOutcome::Pending,
        "a read that never answered is not a failed proposal"
    );
    assert!(
        report.proposals[0]
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("could not be read"),
        "{:?}",
        report.proposals[0]
    );
    let retryable: i64 = sqlx::query_scalar(
        "SELECT retryable FROM ingest_proposals WHERE space_id = ? AND run_id = 'run-unread'",
    )
    .bind(&fixture.mind)
    .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("the journaled proposal");
    assert_eq!(retryable, 1, "the journal keeps the proposal retryable");
    assert!(
        settled_texts(&fixture.store.connection()).await.is_empty(),
        "nothing settled behind the unread candidate"
    );

    // Repair what the read could not decode and resume: the same proposal identity settles once.
    sqlx::query("DROP TRIGGER unreadable_candidate")
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("remove the candidate fault");
    sqlx::query("UPDATE memory_candidates SET content_json = ? WHERE space_id = ?")
        .bind(r#"{"text":"unreadable line"}"#)
        .bind(&fixture.mind)
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("repair the candidate body");
    let completed = ok(fixture.handle.resume_ingest("run-unread").await);
    assert_eq!(completed.state, "completed", "{completed:?}");
    let report = completed.report.as_ref().expect("the report");
    assert_eq!(report.proposals.len(), 1);
    assert_eq!(report.proposals[0].outcome, ProposalOutcome::Committed);
    assert_eq!(
        settled_texts(&fixture.store.connection()).await.len(),
        1,
        "the retried read settles the claim once"
    );
}

/// A fresh candidate read the live admission refuses refuses the run, not the proposal: the run
/// stays declared and unadvanced with no failed report, and a resume under the restored grant
/// settles the claim once.
#[tokio::test]
async fn the_live_admission_refusal_of_a_fresh_candidate_read_refuses_the_run() {
    let (extractor, _) = scripted(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (reviewer, _) = scripted(|request| {
        let payload = payload(request);
        let claims = payload["claims"].as_array().cloned().unwrap_or_default();
        let decisions: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "supported",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    });
    let fixture = fixture_with(bindings(extractor, reviewer, Arc::new(AutoPolicy))).await;
    // The grant row is really revoked once the capture commits, so the read that follows is the
    // live admission answering the one fixed `NOT_AUTHORIZED`, as a direct read would.
    sqlx::query(
        "CREATE TRIGGER revoke_admission AFTER INSERT ON memory_candidates \
         BEGIN UPDATE memory_grants SET revoked_at = datetime('now') \
         WHERE space_id = NEW.space_id; END",
    )
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("install the revocation");
    let imported = ok(fixture
        .handle
        .import_documents(&one_document("spec.revoked-read", "revoked read line\n"))
        .await);
    let refusal = rejected(
        fixture
            .handle
            .start_ingest(&run_request("run-revoked-read", imported, "Record it."))
            .await,
    );
    assert_eq!(
        refusal.code,
        SpokeRejectCode::NotAuthorized,
        "the admission's refusal refuses the run: {refusal:?}"
    );
    assert!(
        refusal.details.is_none(),
        "the admission refusal discloses nothing: {refusal:?}"
    );

    sqlx::query("DROP TRIGGER revoke_admission")
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("remove the revocation");
    sqlx::query("UPDATE memory_grants SET revoked_at = NULL WHERE space_id = ?")
        .bind(&fixture.mind)
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("restore the grant");
    let declared = ok(fixture.handle.ingest_status("run-revoked-read").await);
    assert_eq!(
        declared.state, "extracting",
        "the refused pass is left mid-run, never terminal: {declared:?}"
    );
    assert!(
        declared.report.is_none(),
        "no terminal report was written behind the refusal"
    );
    assert_eq!(declared.chunks.len(), 1);
    let proposals: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ingest_proposals WHERE space_id = ? AND run_id = 'run-revoked-read'",
    )
    .bind(&fixture.mind)
    .fetch_one(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("the journaled proposals");
    assert_eq!(proposals, 0, "the refused run reported no failed proposal");

    let completed = ok(fixture.handle.resume_ingest("run-revoked-read").await);
    assert_eq!(completed.state, "completed", "{completed:?}");
    assert_eq!(
        completed.report.as_ref().expect("the report").proposals[0].outcome,
        ProposalOutcome::Committed
    );
    assert_eq!(settled_texts(&fixture.store.connection()).await.len(), 1);
}
