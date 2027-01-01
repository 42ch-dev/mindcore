//! The required caller key, the receipt it settles and the provenance it reports, driven through
//! the Native Shell handle a host actually opens.
//!
//! Every journey here runs the real composition over one temporary authority root: one owning
//! client, one Mind and the handle it opens. Nothing is mocked, so a replay that created a second
//! record would be visible in the record the next read answers.

use std::path::{Path, PathBuf};

use mindcore_nshm::{
    AbsorbWriteRequest, AdoptWriteRequest, AssembleMindFrameInput, CaptureWriteRequest,
    CaptureWriteResult, ChannelReadinessKind, DeleteRecordWriteRequest, DocumentWriteRequest,
    EnsureSubjectInput, FrameRetrievalInput, GrantIssueInput, GrantRevokeInput,
    KnowledgeListPageOptions, KnowledgePutCarrierWriteRequest, KnowledgePutWriteRequest,
    KnowledgeRevokeWriteRequest, KnowledgeSupersedeWriteRequest, MindHandle, MindcoreClient,
    OpenClientOptions, RecallContextInput, RecallInput, ReviewWriteRequest, SubjectInfo,
    UpdateRecordWriteRequest, WriteOperationKind, WriteReceipt, WriteReceiptQuery,
    WriteReceiptState,
};
use mindcore_runtime::{HostServices, KnowledgeScope, MindStore, SpokeResult, TenantAuthorities};
use nsh_core::JsonValue;
use nsh_core::element::{Instance, JsError};
use serde_json::json;
use tempfile::TempDir;

const TENANT: &str = "tenant_one";
const OWNER: &str = "caller_one";
const CELL: &str = "cell_one";
const MIND: &str = "mn_q07";
const OTHER_MIND: &str = "mn_q07_other";
const SUBJECT: &str = "subject_one";
const OTHER_SUBJECT: &str = "subject_two";
const DOCUMENT: &str = "spec.notes";
const ENTRY: &str = "ke_notes";
const CELL_ENTRY: &str = "ke_cell_notes";

/// One open client and the Mind handle it opened, over its own temporary authority root.
struct Host {
    _dir: TempDir,
    /// The authority root the client opened: the tests' own connection reads the same database.
    root: PathBuf,
    /// Held for the handle's lifetime: dropping the client closes every handle it opened.
    client: Instance<MindcoreClient>,
    handle: Instance<MindHandle>,
}

impl Host {
    /// Awaits the client's worker exit before the temporary root drops: a dropped fixture would
    /// otherwise leave the process-wide file claim live while the next fixture reuses its inode.
    /// A panicking body skips this call; the run is already failing and `drop` still requests the
    /// release.
    async fn shutdown(self) {
        MindcoreClient::close(self.client.clone())
            .await
            .expect("fixture close releases its process claim");
    }
}

async fn host() -> Host {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let journal = dir.path().join("journal");
    std::fs::create_dir_all(&journal).expect("the host creates its journal root");
    let client = open(&root, &journal).await;
    MindcoreClient::create_mind(
        client.clone(),
        Some(mindcore_nshm::CreateMindOptions {
            mind_id: Some(MIND.to_owned()),
            display_name: None,
        }),
    )
    .await
    .expect("the Mind is created");
    let handle = MindcoreClient::open_mind(client.clone(), MIND.to_owned())
        .await
        .expect("the Mind opens");
    Host {
        _dir: dir,
        root,
        client,
        handle: Instance::new(handle),
    }
}

async fn open(root: &Path, journal: &Path) -> Instance<MindcoreClient> {
    Instance::new(
        MindcoreClient::open(OpenClientOptions {
            authority_root: root.display().to_string(),
            tenant: TENANT.to_owned(),
            principal_id: OWNER.to_owned(),
            journal_dir: Some(journal.display().to_string()),
            adoption_route: None,
            mode: None,
            settlement_policy: None,
            prompt_extensions: None,
        })
        .await
        .expect("the client opens"),
    )
}

/// The code, message and details of one structured refusal.
fn refusal(error: JsError) -> (String, String, JsonValue) {
    let JsError::Fields(fields) = error else {
        panic!("expected a structured refusal, got {error:?}");
    };
    let mut code = None;
    let mut details = JsonValue::Null;
    for (name, value) in &fields.fields {
        match *name {
            "code" => code = value.as_str().map(str::to_owned),
            "details" => details = value.clone(),
            _ => {}
        }
    }
    (code.expect("a refusal code"), fields.message, details)
}

/// The code and details one call refused with.
fn refused(error: JsError) -> (String, JsonValue) {
    let (code, _, details) = refusal(error);
    (code, details)
}

/// One subject-scoped grant, least-privilege: the named capabilities on one subject, with access
/// to its shared rows.
fn subject_grant_input(
    principal: &str,
    capabilities: &[&str],
    subject: &str,
    key: &str,
) -> GrantIssueInput {
    GrantIssueInput {
        shared_access: Some(true),
        subject_id: Some(subject.to_owned()),
        ..grant_input(principal, capabilities, key)
    }
}

/// One cell handle over the host's authority store.
async fn open_as(host: &Host, principal: &str) -> Instance<MindHandle> {
    Instance::new(
        MindcoreClient::open_mind_as(host.client.clone(), MIND.to_owned(), principal.to_owned())
            .await
            .expect("the granted cell opens"),
    )
}

fn capture_input(key: &str, text: &str) -> CaptureWriteRequest {
    CaptureWriteRequest {
        idempotency_key: key.to_owned(),
        subject: SUBJECT.to_owned(),
        text: text.to_owned(),
        context: None,
        kind_hint: None,
        extensions: Some(json!({
            "mindcore": {
                "source_id": format!("docs/{key}"),
                "quote_span": { "start": 0, "end": text.len() },
            }
        })),
    }
}

/// One ordinary Knowledge entry, as the wire carries it.
fn knowledge_entry(name: &str) -> JsonValue {
    json!({
        "schema_version": 1,
        "entry_id": ENTRY,
        "entry_type": "character",
        "canonical_name": name,
        "status": "confirmed",
        "body": {},
        "extensions": {},
        "source_anchor": {
            "schema_version": 1,
            "source_id": format!("docs/{ENTRY}"),
            "extensions": {"mindcore": {}},
        },
    })
}

fn knowledge_input(key: &str, name: &str, base: Option<u64>) -> KnowledgePutWriteRequest {
    KnowledgePutWriteRequest {
        idempotency_key: key.to_owned(),
        entry: knowledge_entry(name),
        expected_base_revision: base,
    }
}

fn review_input(key: &str, candidate_id: &str) -> ReviewWriteRequest {
    ReviewWriteRequest {
        idempotency_key: key.to_owned(),
        candidate_id: candidate_id.to_owned(),
        decision: json!({ "action": "promote" }),
    }
}

/// One Knowledge entry under a caller-named id.
fn knowledge_entry_at(entry_id: &str, name: &str) -> JsonValue {
    json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": "character",
        "canonical_name": name,
        "status": "confirmed",
        "body": {},
        "extensions": {},
        "source_anchor": {
            "schema_version": 1,
            "source_id": format!("docs/{entry_id}"),
            "extensions": {"mindcore": {}},
        },
    })
}

/// One ordinary Knowledge entry under a caller-named id.
fn knowledge_input_at(
    key: &str,
    entry_id: &str,
    name: &str,
    base: Option<u64>,
) -> KnowledgePutWriteRequest {
    KnowledgePutWriteRequest {
        idempotency_key: key.to_owned(),
        entry: knowledge_entry_at(entry_id, name),
        expected_base_revision: base,
    }
}

/// One grant issuance for one principal, as the host asks for it.
fn grant_input(principal: &str, capabilities: &[&str], key: &str) -> GrantIssueInput {
    GrantIssueInput {
        principal_id: principal.to_owned(),
        capabilities: capabilities
            .iter()
            .map(|value| (*value).to_owned())
            .collect(),
        context_ids: None,
        shared_access: None,
        subject_id: None,
        expires_at: None,
        idempotency_key: key.to_owned(),
    }
}

/// One registered subject, as every capture below needs it.
async fn registered(host: &Host) -> SubjectInfo {
    MindHandle::ensure_subject(
        host.handle.clone(),
        EnsureSubjectInput {
            subject_id: SUBJECT.to_owned(),
        },
    )
    .await
    .expect("the subject registers")
}

/// One capture through the handle, answering its result.
async fn capture(host: &Host, key: &str, text: &str) -> CaptureWriteResult {
    MindHandle::capture(host.handle.clone(), capture_input(key, text))
        .await
        .expect("the capture settles")
}

/// One capture of another subject, for the grants that must never cross.
fn capture_input_for(key: &str, subject: &str, text: &str) -> CaptureWriteRequest {
    CaptureWriteRequest {
        subject: subject.to_owned(),
        ..capture_input(key, text)
    }
}

/// One registered subject beyond the suite's own.
async fn register(host: &Host, subject: &str) {
    MindHandle::ensure_subject(
        host.handle.clone(),
        EnsureSubjectInput {
            subject_id: subject.to_owned(),
        },
    )
    .await
    .expect("the subject registers");
}

/// One receipt lookup through a handle.
async fn receipt(
    handle: &Instance<MindHandle>,
    operation: WriteOperationKind,
    key: &str,
) -> WriteReceipt {
    MindHandle::write_receipt(
        handle.clone(),
        WriteReceiptQuery {
            operation,
            idempotency_key: key.to_owned(),
            request_digest: None,
        },
    )
    .await
    .expect("the receipt lookup answers")
}

/// How many live records the handle's own principal holds.
async fn records(host: &Host) -> usize {
    MindHandle::records_list(
        host.handle.clone(),
        mindcore_nshm::RecordsListInput {
            subject_id: Some(SUBJECT.to_owned()),
            profile_subject: None,
            scope: None,
            include_tombstoned: None,
            limit: None,
            cursor: None,
        },
    )
    .await
    .expect("the record list answers")
    .records
    .len()
}

#[tokio::test]
async fn every_write_requires_a_caller_key() {
    let host = host().await;
    registered(&host).await;
    let over_long = "k".repeat(129);
    let keys = ["", over_long.as_str(), "key\u{7}one"];

    for key in keys {
        let (code, details) = refused(
            MindHandle::capture(host.handle.clone(), capture_input(key, "birch bark"))
                .await
                .expect_err("an invalid key is refused"),
        );
        assert_eq!(code, "INVALID_INPUT");
        assert_eq!(details["reason"], "IDEMPOTENCY_KEY_INVALID", "{key:?}");

        let (code, details) = refused(
            MindHandle::review(host.handle.clone(), review_input(key, "cnd_missing"))
                .await
                .expect_err("an invalid key is refused"),
        );
        assert_eq!(code, "INVALID_INPUT");
        assert_eq!(details["reason"], "IDEMPOTENCY_KEY_INVALID", "{key:?}");

        let (code, _) = refused(
            MindHandle::absorb(
                host.handle.clone(),
                AbsorbWriteRequest {
                    idempotency_key: key.to_owned(),
                    subject: SUBJECT.to_owned(),
                    text: "birch bark".to_owned(),
                    context: None,
                    kind_hint: None,
                    extensions: None,
                },
            )
            .await
            .expect_err("an invalid key is refused"),
        );
        assert_eq!(code, "INVALID_INPUT");

        // Adoption admits the live grant and its route before any request field, so the
        // route-less handle here answers the fixed refusal whatever the key carries.
        let (code, _) = refused(
            MindHandle::adopt(
                host.handle.clone(),
                AdoptWriteRequest {
                    idempotency_key: key.to_owned(),
                    source_scope_id: "spc_shared".to_owned(),
                    source_entry_id: "ke_shared".to_owned(),
                    source_revision: 1,
                    destination_entry_id: None,
                },
            )
            .await
            .expect_err("an unconfigured handle adopts nothing"),
        );
        assert_eq!(code, "NOT_AUTHORIZED");

        let (code, _) = refused(
            MindHandle::knowledge_put(host.handle.clone(), knowledge_input(key, "the note", None))
                .await
                .expect_err("an invalid key is refused"),
        );
        assert_eq!(code, "INVALID_INPUT");

        let (code, _) = refused(
            MindHandle::knowledge_put_carrier(
                host.handle.clone(),
                KnowledgePutCarrierWriteRequest {
                    idempotency_key: key.to_owned(),
                    entry: knowledge_entry("the carrier"),
                    expected_base_revision: None,
                },
            )
            .await
            .expect_err("an invalid key is refused"),
        );
        assert_eq!(code, "INVALID_INPUT");

        let (code, _) = refused(
            MindHandle::write_document(
                host.handle.clone(),
                DocumentWriteRequest {
                    idempotency_key: key.to_owned(),
                    entry_id: DOCUMENT.to_owned(),
                    bytes: "the birch\n".to_owned(),
                    expected_base_revision: None,
                },
            )
            .await
            .expect_err("an invalid key is refused"),
        );
        assert_eq!(code, "INVALID_INPUT");

        let (code, _) = refused(
            MindHandle::write_receipt(
                host.handle.clone(),
                WriteReceiptQuery {
                    operation: WriteOperationKind::MemoryCapture,
                    idempotency_key: key.to_owned(),
                    request_digest: None,
                },
            )
            .await
            .expect_err("an invalid key is refused"),
        );
        assert_eq!(code, "INVALID_INPUT");
    }

    assert_eq!(records(&host).await, 0, "a refused key wrote nothing");
    host.shutdown().await;
}

#[cfg(feature = "deliberation")]
#[tokio::test]
async fn deliberate_requires_a_valid_caller_key() {
    let host = host().await;
    let over_long = "k".repeat(129);
    for key in ["", over_long.as_str(), "key\u{7}one"] {
        let (code, details) = refused(
            MindHandle::deliberate(
                host.handle.clone(),
                mindcore_nshm::DeliberateInput {
                    target: json!({}),
                    evidence: vec![mindcore_nshm::DeliberateEvidenceInput {
                        id: "ev_test".to_owned(),
                        text: "the gate test passed on this commit".to_owned(),
                    }],
                    timeout_ms: 5_000,
                    idempotency_key: Some(key.to_owned()),
                },
            )
            .await
            .expect_err("an invalid key is refused"),
        );
        assert_eq!(code, "INVALID_INPUT");
        assert_eq!(details["reason"], "IDEMPOTENCY_KEY_INVALID", "{key:?}");
    }
    host.shutdown().await;
}

#[tokio::test]
async fn a_repeated_capture_key_replays_one_receipt_and_classifies_one_candidate() {
    let host = host().await;
    registered(&host).await;

    let first = capture(&host, "cap-1", "silver birch bark").await;
    assert_eq!(first.candidate_ids.len(), 1);
    assert_eq!(first.classified, 1);
    assert_eq!(first.receipt.state, WriteReceiptState::Committed);
    assert!(!first.receipt.replayed);
    assert_eq!(first.receipt.idempotency_key, "cap-1");
    let digest = first
        .receipt
        .request_digest
        .clone()
        .expect("a committed receipt names its request digest");
    assert_eq!(digest.len(), 64);
    assert!(
        digest
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );

    let replay = capture(&host, "cap-1", "silver birch bark").await;
    assert!(replay.receipt.replayed, "the repeated key replays");
    assert_eq!(
        replay.receipt.receipt_id, first.receipt.receipt_id,
        "one receipt, not a second"
    );
    assert_eq!(
        replay.receipt.request_digest.as_deref(),
        Some(digest.as_str())
    );
    assert_eq!(replay.candidate_ids, first.candidate_ids);
    assert_eq!(replay.classified, 1, "the replay classified nothing new");

    let changed = MindHandle::capture(
        host.handle.clone(),
        capture_input("cap-1", "silver birch root"),
    )
    .await
    .expect_err("one key carrying another request conflicts");
    let (code, _) = refused(changed);
    assert_eq!(code, "IDEMPOTENCY_CONFLICT");

    let again = capture(&host, "cap-1", "silver birch bark").await;
    assert_eq!(again.candidate_ids, first.candidate_ids);
    assert_eq!(again.classified, 1, "the conflict wrote nothing");
    host.shutdown().await;
}

#[tokio::test]
async fn a_repeated_review_key_creates_one_record() {
    let host = host().await;
    registered(&host).await;
    let captured = capture(&host, "cap-review", "silver birch bark").await;
    let candidate = captured.candidate_ids[0].clone();
    let second = capture(&host, "cap-other", "granite under moss").await;
    let other_candidate = second.candidate_ids[0].clone();

    let reviewed = MindHandle::review(host.handle.clone(), review_input("rev-1", &candidate))
        .await
        .expect("the decision settles");
    assert_eq!(reviewed.outcome, "promoted");
    assert_eq!(reviewed.record_ids.len(), 1);
    assert!(!reviewed.receipt.replayed);

    let replay = MindHandle::review(host.handle.clone(), review_input("rev-1", &candidate))
        .await
        .expect("the repeated key replays");
    assert!(replay.receipt.replayed);
    assert_eq!(replay.record_ids, reviewed.record_ids);
    assert_eq!(replay.receipt.receipt_id, reviewed.receipt.receipt_id);
    assert_eq!(
        records(&host).await,
        1,
        "the replay created no second record"
    );

    let conflict = MindHandle::review(host.handle.clone(), review_input("rev-1", &other_candidate))
        .await
        .expect_err("one key carrying another decision conflicts");
    assert_eq!(refused(conflict).0, "IDEMPOTENCY_CONFLICT");
    assert_eq!(
        records(&host).await,
        1,
        "the conflicting decision created no record"
    );
    host.shutdown().await;
}

#[tokio::test]
async fn an_absorb_replays_the_capture_receipt_it_shares() {
    let host = host().await;
    registered(&host).await;
    let inputs = || AbsorbWriteRequest {
        idempotency_key: "abs-1".to_owned(),
        subject: SUBJECT.to_owned(),
        text: "silver birch bark".to_owned(),
        context: None,
        kind_hint: None,
        extensions: Some(json!({
            "mindcore": {
                "source_id": "docs/abs-1",
                "quote_span": { "start": 0, "end": "silver birch bark".len() },
            }
        })),
    };

    let first = MindHandle::absorb(host.handle.clone(), inputs())
        .await
        .expect("the absorb settles");
    assert!(!first.receipt.replayed);
    assert_eq!(first.receipt.state, WriteReceiptState::Committed);
    assert_eq!(
        first.receipt.provenance.operation,
        WriteOperationKind::MemoryAbsorb
    );

    let replay = MindHandle::absorb(host.handle.clone(), inputs())
        .await
        .expect("the repeated key replays");
    assert!(replay.receipt.replayed);
    assert_eq!(replay.receipt.receipt_id, first.receipt.receipt_id);
    assert_eq!(
        replay
            .outcomes
            .iter()
            .map(|outcome| outcome.candidate_id.clone())
            .collect::<Vec<_>>(),
        first
            .outcomes
            .iter()
            .map(|outcome| outcome.candidate_id.clone())
            .collect::<Vec<_>>(),
        "the replay answers the same candidates"
    );

    // The capture that absorb replayed is the same dedup row, so the lookup finds it too.
    let held = receipt(&host.handle, WriteOperationKind::MemoryCapture, "abs-1").await;
    assert_eq!(held.state, WriteReceiptState::Committed);
    assert_eq!(held.receipt_id, first.receipt.receipt_id);
    host.shutdown().await;
}

#[tokio::test]
async fn a_document_write_replays_one_version_and_reports_its_receipt() {
    let host = host().await;
    let bytes = "silver birch bark\n";
    let write = |content: &str, revision: Option<u64>| DocumentWriteRequest {
        idempotency_key: "doc-1".to_owned(),
        entry_id: DOCUMENT.to_owned(),
        bytes: content.to_owned(),
        expected_base_revision: revision,
    };

    let first = MindHandle::write_document(host.handle.clone(), write(bytes, None))
        .await
        .expect("the document is written");
    assert_eq!(first.entry.entry_id, DOCUMENT);
    assert_eq!(first.receipt.state, WriteReceiptState::Committed);
    assert!(!first.receipt.replayed);
    assert_eq!(first.receipt.receipt_id, "doc-1");
    assert_eq!(
        first.receipt.provenance.artifact_ids,
        vec![DOCUMENT.to_owned()]
    );
    assert_eq!(
        first.receipt.provenance.committed_revision,
        first.entry.revision
    );
    assert_eq!(first.receipt.outcomes.len(), 1);
    assert!(first.receipt.outcomes[0].published);
    assert_eq!(first.receipt.outcomes[0].entry_id, DOCUMENT);

    let replay = MindHandle::write_document(host.handle.clone(), write(bytes, None))
        .await
        .expect("the repeated key replays");
    assert!(replay.receipt.replayed);
    assert_eq!(replay.entry.revision, first.entry.revision);
    assert_eq!(replay.receipt.receipt_id, first.receipt.receipt_id);

    let conflict = MindHandle::write_document(host.handle.clone(), write("granite\n", None))
        .await
        .expect_err("one key carrying another document conflicts");
    assert_eq!(refused(conflict).0, "IDEMPOTENCY_CONFLICT");

    let held = receipt(
        &host.handle,
        WriteOperationKind::KnowledgeDocumentWrite,
        "doc-1",
    )
    .await;
    assert_eq!(held.state, WriteReceiptState::Committed);
    assert_eq!(held.receipt_id, "doc-1");
    assert_eq!(held.provenance.artifact_ids, vec![DOCUMENT.to_owned()]);
    assert_eq!(held.provenance.committed_revision, first.entry.revision);
    host.shutdown().await;
}

#[tokio::test]
async fn a_repeated_knowledge_key_replays_one_entry_and_reports_its_provenance() {
    let host = host().await;

    let first = MindHandle::knowledge_put(
        host.handle.clone(),
        knowledge_input("kp-1", "the note", None),
    )
    .await
    .expect("the entry is written");
    assert_eq!(first.entry.entry_id, ENTRY);
    assert_eq!(first.entry.revision, Some(1));
    assert_eq!(first.receipt.state, WriteReceiptState::Committed);
    assert!(!first.receipt.replayed);
    assert_eq!(first.receipt.provenance.principal_id, OWNER);
    assert_eq!(first.receipt.provenance.mind_id, MIND);
    assert_eq!(
        first.receipt.provenance.operation,
        WriteOperationKind::KnowledgePut
    );
    assert_eq!(
        first.receipt.provenance.artifact_ids,
        vec![ENTRY.to_owned()]
    );
    assert_eq!(first.receipt.provenance.committed_revision, Some(1));
    assert!(first.receipt.provenance.created_at.is_some());
    assert!(first.receipt.provenance.completed_at.is_some());
    assert_eq!(first.receipt.idempotency_key, "kp-1");
    assert_eq!(
        first.receipt.request_digest.as_deref().map(str::len),
        Some(64)
    );

    let replay = MindHandle::knowledge_put(
        host.handle.clone(),
        knowledge_input("kp-1", "the note", None),
    )
    .await
    .expect("the repeated key replays");
    assert!(replay.receipt.replayed);
    assert_eq!(replay.receipt.receipt_id, first.receipt.receipt_id);
    assert_eq!(
        replay.entry.revision,
        Some(1),
        "the replay wrote no revision"
    );
    assert_eq!(
        replay.receipt.provenance.committed_revision,
        Some(1),
        "the replayed receipt names the revision it settled"
    );

    let held = receipt(&host.handle, WriteOperationKind::KnowledgePut, "kp-1").await;
    assert_eq!(held.state, WriteReceiptState::Committed);
    assert_eq!(held.receipt_id, first.receipt.receipt_id);
    assert_eq!(held.provenance.artifact_ids, vec![ENTRY.to_owned()]);

    let conflict = MindHandle::knowledge_put(
        host.handle.clone(),
        knowledge_input("kp-1", "the changed note", None),
    )
    .await
    .expect_err("one key carrying another entry conflicts");
    let (code, details) = refused(conflict);
    assert_eq!(code, "IDEMPOTENCY_CONFLICT");
    assert_eq!(details["reason"], "REQUEST_DIGEST_MISMATCH");

    let stored = MindHandle::knowledge_get(host.handle.clone(), ENTRY.to_owned(), None)
        .await
        .expect("the entry is readable");
    assert_eq!(stored.revision, Some(1), "the conflict wrote nothing");
    assert_eq!(stored.canonical_name, "the note");
    host.shutdown().await;
}

#[tokio::test]
async fn the_knowledge_put_gate_keeps_cas_and_the_document_label() {
    let host = host().await;

    MindHandle::knowledge_put(
        host.handle.clone(),
        knowledge_input("kp-cas-1", "one", None),
    )
    .await
    .expect("the entry is created");
    let updated = MindHandle::knowledge_put(
        host.handle.clone(),
        knowledge_input("kp-cas-2", "two", Some(1)),
    )
    .await
    .expect("the entry is updated");
    assert_eq!(updated.entry.revision, Some(2));

    let stale = MindHandle::knowledge_put(
        host.handle.clone(),
        knowledge_input("kp-cas-3", "three", Some(1)),
    )
    .await
    .expect_err("a moved revision refuses the write");
    assert_eq!(refused(stale).0, "STORED_REVISION_STALE");

    let mut labelled = knowledge_input("kp-spec", "a document", None);
    labelled.entry["entry_type"] = json!("spec");
    let refusal = MindHandle::knowledge_put(host.handle.clone(), labelled)
        .await
        .expect_err("the reserved document label is refused");
    let (code, details) = refused(refusal);
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "DOCUMENT_LABEL_INVALID");
    host.shutdown().await;
}

#[tokio::test]
async fn a_repeated_carrier_key_replays_one_revision() {
    let host = host().await;
    let carrier_id = host.handle.with(|handle| handle.carrier_entry_id());
    let carrier = MindHandle::knowledge_get(host.handle.clone(), carrier_id.clone(), None)
        .await
        .expect("the carrier is readable");
    let revision = carrier.revision.expect("the carrier has a revision");
    let entry = json!({
        "schema_version": 1,
        "entry_id": carrier_id,
        "entry_type": carrier.entry_type,
        "canonical_name": carrier.canonical_name,
        "status": carrier.status,
        "body": { "summary": "one carrier update" },
        "extensions": {},
    });
    let input = |key: &str| KnowledgePutCarrierWriteRequest {
        idempotency_key: key.to_owned(),
        entry: entry.clone(),
        expected_base_revision: Some(revision),
    };

    let first = MindHandle::knowledge_put_carrier(host.handle.clone(), input("kpc-1"))
        .await
        .expect("the carrier updates");
    assert_eq!(first.entry.revision, Some(revision + 1));
    assert!(!first.receipt.replayed);
    assert_eq!(
        first.receipt.provenance.operation,
        WriteOperationKind::KnowledgePutCarrier
    );
    assert_eq!(
        first.receipt.provenance.committed_revision,
        Some(revision + 1)
    );

    let replay = MindHandle::knowledge_put_carrier(host.handle.clone(), input("kpc-1"))
        .await
        .expect("the repeated key replays");
    assert!(replay.receipt.replayed);
    assert_eq!(replay.entry.revision, Some(revision + 1));
    assert_eq!(replay.receipt.receipt_id, first.receipt.receipt_id);

    let held = receipt(
        &host.handle,
        WriteOperationKind::KnowledgePutCarrier,
        "kpc-1",
    )
    .await;
    assert_eq!(held.state, WriteReceiptState::Committed);
    assert_eq!(held.provenance.artifact_ids, vec![carrier_id]);
    host.shutdown().await;
}

#[tokio::test]
async fn write_receipt_reports_the_state_and_provenance_it_holds() {
    let host = host().await;
    registered(&host).await;

    let unknown = receipt(
        &host.handle,
        WriteOperationKind::MemoryCapture,
        "never-used",
    )
    .await;
    assert_eq!(unknown.state, WriteReceiptState::Unknown);
    assert!(unknown.request_digest.is_none(), "no digest is disclosed");
    assert!(unknown.provenance.artifact_ids.is_empty());
    assert_eq!(unknown.provenance.principal_id, OWNER);
    assert_eq!(unknown.provenance.mind_id, MIND);

    let captured = capture(&host, "cap-provenance", "silver birch bark").await;
    let held = receipt(
        &host.handle,
        WriteOperationKind::MemoryCapture,
        "cap-provenance",
    )
    .await;
    assert_eq!(held.state, WriteReceiptState::Committed);
    assert_eq!(held.receipt_id, captured.receipt.receipt_id);
    assert_eq!(held.provenance.principal_id, OWNER);
    assert_eq!(held.provenance.mind_id, MIND);
    assert_eq!(held.provenance.operation, WriteOperationKind::MemoryCapture);
    assert_eq!(held.provenance.artifact_ids, captured.candidate_ids);
    assert_eq!(held.request_digest, captured.receipt.request_digest);
    assert!(held.provenance.created_at.is_some());
    assert!(held.provenance.completed_at.is_some());

    // A digest the caller holds is verified against the receipt it names.
    let mismatched = MindHandle::write_receipt(
        host.handle.clone(),
        WriteReceiptQuery {
            operation: WriteOperationKind::MemoryCapture,
            idempotency_key: "cap-provenance".to_owned(),
            request_digest: Some("0".repeat(64)),
        },
    )
    .await
    .expect_err("a digest that disagrees conflicts");
    let (code, details) = refused(mismatched);
    assert_eq!(code, "IDEMPOTENCY_CONFLICT");
    assert_eq!(details["reason"], "REQUEST_DIGEST_MISMATCH");

    let verified = MindHandle::write_receipt(
        host.handle.clone(),
        WriteReceiptQuery {
            operation: WriteOperationKind::MemoryCapture,
            idempotency_key: "cap-provenance".to_owned(),
            request_digest: captured.receipt.request_digest.clone(),
        },
    )
    .await
    .expect("the reused collection never settles a record");
    assert_eq!(verified.state, WriteReceiptState::Committed);
    assert_eq!(verified.request_digest, captured.receipt.request_digest);
    host.shutdown().await;
}

#[tokio::test]
async fn an_ungranted_cell_principal_opens_no_handle() {
    let host = host().await;

    let (code, details) = refused(
        MindcoreClient::open_mind_as(host.client.clone(), MIND.to_owned(), String::new())
            .await
            .expect_err("an empty cell principal is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "PRINCIPAL_ID_INVALID");

    let (code, _) = refused(
        MindcoreClient::open_mind_as(host.client.clone(), MIND.to_owned(), CELL.to_owned())
            .await
            .expect_err("a principal with no live grant sees no Mind"),
    );
    assert_eq!(code, "NOT_FOUND");

    // The refusal neither switched the owner's caller nor disturbed the one store it shares.
    assert_eq!(host.handle.with(|handle| handle.principal_id()), OWNER);
    MindHandle::knowledge_put(
        host.handle.clone(),
        knowledge_input("kp-owner-after-refusal", "the note", None),
    )
    .await
    .expect("the owner's handle still serves");
    host.shutdown().await;
}

#[tokio::test]
async fn a_granted_cell_writes_and_reads_its_receipt_under_its_own_principal() {
    let host = host().await;
    let issued = MindHandle::issue_grant(
        host.handle.clone(),
        grant_input(CELL, &["knowledge_read", "knowledge_write"], "g-cell-1"),
    )
    .await
    .expect("the owner issues the cell grant");
    assert_eq!(issued.revision, 1);

    let cell = Instance::new(
        MindcoreClient::open_mind_as(host.client.clone(), MIND.to_owned(), CELL.to_owned())
            .await
            .expect("the granted cell opens over the owner's store"),
    );
    assert_eq!(cell.with(|handle| handle.principal_id()), CELL);
    assert_eq!(
        host.handle.with(|handle| handle.principal_id()),
        OWNER,
        "opening a cell handle never switches the owner's identity"
    );

    let written = MindHandle::knowledge_put(
        cell.clone(),
        knowledge_input_at("kp-cell-1", CELL_ENTRY, "the cell note", None),
    )
    .await
    .expect("the granted cell writes");
    assert_eq!(written.receipt.provenance.principal_id, CELL);
    assert_eq!(written.receipt.provenance.mind_id, MIND);
    let held = MindHandle::write_receipt(
        cell.clone(),
        WriteReceiptQuery {
            operation: WriteOperationKind::KnowledgePut,
            idempotency_key: "kp-cell-1".to_owned(),
            request_digest: None,
        },
    )
    .await
    .expect("the cell reads its own receipt");
    assert_eq!(held.state, WriteReceiptState::Committed);
    assert_eq!(held.receipt_id, written.receipt.receipt_id);

    // Both principals share the Mind; neither sees the other's key or digest.
    MindHandle::knowledge_put(
        host.handle.clone(),
        knowledge_input("kp-owner-1", "the owner note", None),
    )
    .await
    .expect("the owner writes under the same Mind");
    for (handle, key) in [(&host.handle, "kp-cell-1"), (&cell, "kp-owner-1")] {
        let foreign = receipt(handle, WriteOperationKind::KnowledgePut, key).await;
        assert_eq!(foreign.state, WriteReceiptState::Unknown);
        assert!(
            foreign.request_digest.is_none(),
            "another principal's digest is never disclosed"
        );
        assert!(foreign.provenance.artifact_ids.is_empty());
    }

    let stored = MindHandle::knowledge_get(host.handle.clone(), CELL_ENTRY.to_owned(), None)
        .await
        .expect("the owner reads the cell's entry in the shared Mind");
    assert_eq!(stored.canonical_name, "the cell note");
    host.shutdown().await;
}

#[tokio::test]
async fn revoking_a_cell_grant_refuses_the_next_operation_on_the_open_handle() {
    let host = host().await;
    let issued = MindHandle::issue_grant(
        host.handle.clone(),
        grant_input(CELL, &["knowledge_read", "knowledge_write"], "g-cell-live"),
    )
    .await
    .expect("the owner issues the cell grant");
    let cell = Instance::new(
        MindcoreClient::open_mind_as(host.client.clone(), MIND.to_owned(), CELL.to_owned())
            .await
            .expect("the granted cell opens"),
    );
    MindHandle::knowledge_put(
        cell.clone(),
        knowledge_input_at("kp-cell-live", CELL_ENTRY, "the cell note", None),
    )
    .await
    .expect("the granted cell writes while the grant is live");
    let document = MindHandle::write_document(
        cell.clone(),
        DocumentWriteRequest {
            idempotency_key: "doc-cell-1".to_owned(),
            entry_id: "spec.cell".to_owned(),
            bytes: "the cell document\n".to_owned(),
            expected_base_revision: None,
        },
    )
    .await
    .expect("the granted cell writes a document while the grant is live");
    assert_eq!(document.receipt.state, WriteReceiptState::Committed);

    let listed = MindHandle::list_grants(host.handle.clone(), None)
        .await
        .expect("the owner lists the space's grants");
    let row = listed
        .grants
        .iter()
        .find(|grant| grant.grant_id == issued.grant_id)
        .expect("the issued grant is listed");
    assert_eq!(row.principal_id, CELL);
    assert_eq!(row.revision, 1);
    assert!(row.revoked_at.is_none());

    let revoked = MindHandle::revoke_grant(
        host.handle.clone(),
        GrantRevokeInput {
            grant_id: issued.grant_id.clone(),
            expected_revision: 1,
            idempotency_key: "grv-1".to_owned(),
        },
    )
    .await
    .expect("the owner revokes the grant");
    assert!(revoked.revoked);
    assert_eq!(revoked.revision, 2);

    // No reopen: the same already-open handle re-reads its live grants and refuses.
    let (code, _) = refused(
        MindHandle::knowledge_get(cell.clone(), CELL_ENTRY.to_owned(), None)
            .await
            .expect_err("a revoked grant refuses the read"),
    );
    assert_eq!(code, "NOT_AUTHORIZED");
    let (code, _) = refused(
        MindHandle::knowledge_put(
            cell.clone(),
            knowledge_input_at(
                "kp-cell-after-revoke",
                "ke_cell_late",
                "the late note",
                None,
            ),
        )
        .await
        .expect_err("a revoked grant refuses the write"),
    );
    assert_eq!(code, "NOT_AUTHORIZED");

    // Receipt lookups run after live admission too: a revoked grant reads no receipt.
    for (operation, key) in [
        (WriteOperationKind::KnowledgePut, "kp-cell-live"),
        (WriteOperationKind::KnowledgeDocumentWrite, "doc-cell-1"),
    ] {
        let (code, _) = refused(
            MindHandle::write_receipt(
                cell.clone(),
                WriteReceiptQuery {
                    operation,
                    idempotency_key: key.to_owned(),
                    request_digest: None,
                },
            )
            .await
            .expect_err("a revoked grant refuses the receipt lookup"),
        );
        assert_eq!(code, "NOT_AUTHORIZED", "{operation:?}");
    }

    // The refused calls wrote nothing, and the owner still serves the shared Mind.
    let stored = MindHandle::knowledge_get(host.handle.clone(), CELL_ENTRY.to_owned(), None)
        .await
        .expect("the owner still reads the entry");
    assert_eq!(stored.canonical_name, "the cell note");
    let (code, _) = refused(
        MindcoreClient::open_mind_as(host.client.clone(), MIND.to_owned(), CELL.to_owned())
            .await
            .expect_err("the revoked grant opens no new handle"),
    );
    assert_eq!(code, "NOT_FOUND");
    host.shutdown().await;
}

#[tokio::test]
async fn a_cell_grant_opens_only_the_mind_it_covers() {
    let host = host().await;
    MindcoreClient::create_mind(
        host.client.clone(),
        Some(mindcore_nshm::CreateMindOptions {
            mind_id: Some(OTHER_MIND.to_owned()),
            display_name: None,
        }),
    )
    .await
    .expect("the second Mind is created");
    let other = Instance::new(
        MindcoreClient::open_mind(host.client.clone(), OTHER_MIND.to_owned())
            .await
            .expect("the owner opens the second Mind"),
    );

    MindHandle::issue_grant(
        host.handle.clone(),
        grant_input(
            CELL,
            &["knowledge_read", "knowledge_write"],
            "g-cell-one-mind",
        ),
    )
    .await
    .expect("the grant issues in the first Mind");
    let cell = Instance::new(
        MindcoreClient::open_mind_as(host.client.clone(), MIND.to_owned(), CELL.to_owned())
            .await
            .expect("the cell opens the Mind it is granted"),
    );
    let (code, _) = refused(
        MindcoreClient::open_mind_as(host.client.clone(), OTHER_MIND.to_owned(), CELL.to_owned())
            .await
            .expect_err("the grant covers one Mind only"),
    );
    assert_eq!(code, "NOT_FOUND");

    // Closing the cell handle leaves both owner handles serving.
    cell.with_mut(|handle| handle.close());
    assert!(cell.with(|handle| handle.is_closed()));
    assert_eq!(
        host.handle
            .with(|handle| handle.info())
            .expect("the first owner handle still serves")
            .id,
        MIND
    );
    assert_eq!(
        other
            .with(|handle| handle.info())
            .expect("the second owner handle still serves")
            .id,
        OTHER_MIND
    );
    MindHandle::knowledge_put(
        host.handle.clone(),
        knowledge_input_at(
            "kp-after-cell-close",
            "ke_after_close",
            "the late note",
            None,
        ),
    )
    .await
    .expect("the unrelated authorized write still runs");
    host.shutdown().await;
}

// ---------------------------------------------------------------------------------------------
// The clarified contracts: receipt-bound replay projections, the document receipt's stored digest,
// an in-flight receipt read once it settles, operation-scoped receipt admission, and the
// host-configured adoption route.

/// The host's one shared adoption source.
const SHARED_SCOPE: &str = "spc_shared";
const SHARED_COLLECTION: &str = "shared_source";
const SHARED_ENTRY: &str = "ke_shared";

/// The shared entry the host wrote into its own source collection.
fn shared_entry() -> JsonValue {
    json!({
        "schema_version": 1,
        "entry_id": SHARED_ENTRY,
        "entry_type": "location",
        "canonical_name": "the shared gate",
        "status": "confirmed",
        "body": {},
        "extensions": {},
        "source_anchor": {
            "schema_version": 1,
            "source_id": "docs/shared",
            "extensions": {"mindcore": {}},
        },
    })
}

/// A direct SQLite connection to the tenant authority for out-of-band fault-injection mutations
/// while a `MindcoreClient` holds the in-process owner claim.
async fn tenant_sql(root: &Path) -> sqlx::sqlite::SqliteConnection {
    use sqlx::Connection as _;
    let path = root.join("tenants").join(TENANT).join("authority.sqlite3");
    sqlx::sqlite::SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new()
            .filename(path)
            .busy_timeout(std::time::Duration::from_secs(5)),
    )
    .await
    .expect("direct tenant SQL connection")
}

/// One connection set over the authority root, for the persisted states only a fault leaves behind.
async fn tenant_authority(
    root: &Path,
) -> (
    TenantAuthorities,
    std::sync::Arc<mindcore_runtime::TenantDb>,
) {
    let authorities = match TenantAuthorities::open(root.to_path_buf()).await {
        SpokeResult::Ok(authorities) => authorities,
        SpokeResult::Reject(reject) => panic!("the authority cache opens: {reject:?}"),
    };
    let tenant = match authorities.for_tenant(TENANT).await {
        SpokeResult::Ok(tenant) => tenant,
        SpokeResult::Reject(reject) => panic!("the tenant resolves: {reject:?}"),
    };
    (authorities, tenant)
}

/// The host's shared source, written before any client claims the authority: the frozen adoption
/// contract refuses a registered Mind's collection as a source, so the source is the host's own
/// storage, configured the way every facade adoption configures one.
async fn seed_shared_source(root: &Path) {
    let (authorities, tenant) = tenant_authority(root).await;
    let store = MindStore::from_tenant(&tenant, HostServices::single_threaded());
    let written = store
        .knowledge(KnowledgeScope::new(SHARED_COLLECTION))
        .write_carrier_entry(
            serde_json::from_value(shared_entry()).expect("a valid shared entry"),
            None,
        )
        .await;
    assert!(
        matches!(written, SpokeResult::Ok(_)),
        "the shared source seeds: {written:?}"
    );
    store.close().await;
    drop(authorities);
}

/// One open client with the host's adoption route configured, and the Mind handle it opened.
async fn adoption_host() -> Host {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    seed_shared_source(&root).await;
    let journal = dir.path().join("journal");
    std::fs::create_dir_all(&journal).expect("the host creates its journal root");
    let client = Instance::new(
        MindcoreClient::open(OpenClientOptions {
            authority_root: root.display().to_string(),
            tenant: TENANT.to_owned(),
            principal_id: OWNER.to_owned(),
            journal_dir: Some(journal.display().to_string()),
            adoption_route: Some(mindcore_nshm::AdoptionRouteOptions {
                scope_id: SHARED_SCOPE.to_owned(),
                source_collection: SHARED_COLLECTION.to_owned(),
            }),
            mode: None,
            settlement_policy: None,
            prompt_extensions: None,
        })
        .await
        .expect("the client opens over its configured route"),
    );
    MindcoreClient::create_mind(
        client.clone(),
        Some(mindcore_nshm::CreateMindOptions {
            mind_id: Some(MIND.to_owned()),
            display_name: None,
        }),
    )
    .await
    .expect("the Mind is created");
    let handle = Instance::new(
        MindcoreClient::open_mind(client.clone(), MIND.to_owned())
            .await
            .expect("the Mind opens"),
    );
    Host {
        _dir: dir,
        root,
        client,
        handle,
    }
}

fn adopt_input(key: &str, revision: u64) -> AdoptWriteRequest {
    AdoptWriteRequest {
        idempotency_key: key.to_owned(),
        source_scope_id: SHARED_SCOPE.to_owned(),
        source_entry_id: SHARED_ENTRY.to_owned(),
        source_revision: revision,
        destination_entry_id: None,
    }
}

/// A replay projects the entry the receipt bound: a later state read never rewrites it, whether the
/// copy was updated or the row is gone.
#[tokio::test]
async fn a_host_configured_route_adopts_replays_and_projects_the_receipt_bound_copy() {
    let host = adoption_host().await;

    let adopted = MindHandle::adopt(host.handle.clone(), adopt_input("adopt-1", 1))
        .await
        .expect("the shared entry is adopted");
    assert_eq!(adopted.outcome, "adopted");
    assert_eq!(adopted.entry.entry_id, SHARED_ENTRY);
    assert_eq!(adopted.entry.revision, Some(1));
    assert!(
        adopted.entry.adoption_anchor.is_some(),
        "the copy anchors its source"
    );
    assert_eq!(adopted.receipt.state, WriteReceiptState::Committed);
    assert!(!adopted.receipt.replayed);
    assert_eq!(
        adopted.receipt.provenance.operation,
        WriteOperationKind::KnowledgeAdopt
    );
    assert_eq!(
        adopted.receipt.provenance.artifact_ids,
        vec![SHARED_ENTRY.to_owned()]
    );
    assert_eq!(adopted.receipt.provenance.committed_revision, Some(1));

    let replay = MindHandle::adopt(host.handle.clone(), adopt_input("adopt-1", 1))
        .await
        .expect("the repeated key replays");
    assert!(replay.receipt.replayed);
    assert_eq!(replay.receipt.receipt_id, adopted.receipt.receipt_id);
    assert_eq!(replay.entry.revision, Some(1));

    let present = MindHandle::adopt(host.handle.clone(), adopt_input("adopt-2", 1))
        .await
        .expect("a distinct key reports the copy it found");
    assert_eq!(present.outcome, "already_present");
    assert_eq!(present.entry.revision, Some(1));
    assert!(
        !present.receipt.replayed,
        "a fresh key commits its own receipt"
    );

    let conflict = MindHandle::adopt(host.handle.clone(), adopt_input("adopt-1", 2))
        .await
        .expect_err("another request under one key conflicts");
    assert_eq!(refused(conflict).0, "IDEMPOTENCY_CONFLICT");

    let collection = host
        .handle
        .with(|handle| handle.info())
        .expect("the handle info")
        .knowledge_collection;
    use sqlx::Connection as _;
    let mut sql = tenant_sql(&host.root).await;
    {
        // The stored payload carries the served revision, so both move: this is the state a later
        // update of the copy leaves.
        sqlx::query(
            "UPDATE knowledge_entries SET revision = 9, payload = json_set(payload, '$.revision', 9) \
             WHERE collection = ? AND entry_id = ?",
        )
        .bind(&collection)
        .bind(SHARED_ENTRY)
        .execute(&mut sql)
        .await
        .expect("advance the copy's current state");
    }
    let after_update = MindHandle::adopt(host.handle.clone(), adopt_input("adopt-1", 1))
        .await
        .expect("the replay still answers");
    assert_eq!(
        after_update.entry.revision,
        Some(1),
        "the receipt-bound revision, never the current one"
    );

    {
        sqlx::query("DELETE FROM knowledge_entry_revisions WHERE collection = ? AND entry_id = ?")
            .bind(&collection)
            .bind(SHARED_ENTRY)
            .execute(&mut sql)
            .await
            .expect("remove the copy's preimages");
        sqlx::query("DELETE FROM knowledge_entries WHERE collection = ? AND entry_id = ?")
            .bind(&collection)
            .bind(SHARED_ENTRY)
            .execute(&mut sql)
            .await
            .expect("remove the copy");
    }
    let _ = sql.close().await;
    let after_delete = MindHandle::adopt(host.handle.clone(), adopt_input("adopt-1", 1))
        .await
        .expect("a deletion does not break the replay");
    assert_eq!(after_delete.entry.revision, Some(1));
    assert_eq!(
        after_delete.entry.canonical_name, adopted.entry.canonical_name,
        "the receipt's own copy, not the collection's current state"
    );
    host.shutdown().await;
}

/// Without the host's route the exported method keeps its fixed refusal, and nothing is read.
#[tokio::test]
async fn a_client_without_an_adoption_route_keeps_the_fixed_refusal() {
    let host = host().await;
    let over_long = "k".repeat(129);
    for key in ["adopt-noroute", "", over_long.as_str(), "key\u{7}one"] {
        let (code, details) = refused(
            MindHandle::adopt(host.handle.clone(), adopt_input(key, 1))
                .await
                .expect_err("an unconfigured handle adopts nothing"),
        );
        assert_eq!(code, "NOT_AUTHORIZED", "{key:?}");
        assert!(
            details.is_null() || details.get("reason").is_none(),
            "the refusal names no route or key: {details:?}"
        );
    }
    host.shutdown().await;
}

/// On an admitted handle a malformed key is still the key refusal, judged after live admission.
#[tokio::test]
async fn an_admitted_adoption_judges_its_key_after_admission() {
    let host = adoption_host().await;
    let (code, details) = refused(
        MindHandle::adopt(host.handle.clone(), adopt_input("", 1))
            .await
            .expect_err("an empty key adopts nothing"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "IDEMPOTENCY_KEY_INVALID");
    host.shutdown().await;
}

/// A revoked handle answers the fixed refusal before the boundary judges its key or its source.
#[tokio::test]
async fn a_revoked_handle_refuses_adoption_before_its_key() {
    let host = adoption_host().await;
    let grant = MindHandle::issue_grant(
        host.handle.clone(),
        grant_input(CELL, &["knowledge_read", "knowledge_write"], "g-cell-adopt"),
    )
    .await
    .expect("the cell grant issues");
    let cell = Instance::new(
        MindcoreClient::open_mind_as(host.client.clone(), MIND.to_owned(), CELL.to_owned())
            .await
            .expect("the granted cell opens"),
    );
    MindHandle::revoke_grant(
        host.handle.clone(),
        GrantRevokeInput {
            grant_id: grant.grant_id,
            expected_revision: 1,
            idempotency_key: "grv-adopt".to_owned(),
        },
    )
    .await
    .expect("the grant is revoked");

    let over_long = "k".repeat(129);
    for key in ["", over_long.as_str(), "key\u{7}one"] {
        let (code, details) = refused(
            MindHandle::adopt(cell.clone(), adopt_input(key, 1))
                .await
                .expect_err("a revoked handle adopts nothing"),
        );
        assert_eq!(code, "NOT_AUTHORIZED", "{key:?}");
        assert!(
            details.is_null() || details.get("reason").is_none(),
            "the refusal names no key: {details:?}"
        );
    }
    host.shutdown().await;
}

/// A document replay projects the version its receipt bound, not the head a later write left.
#[tokio::test]
async fn a_document_write_replays_the_version_its_receipt_bound() {
    let host = host().await;
    let document = |key: &str, bytes: &str, base: Option<u64>| DocumentWriteRequest {
        idempotency_key: key.to_owned(),
        entry_id: DOCUMENT.to_owned(),
        bytes: bytes.to_owned(),
        expected_base_revision: base,
    };

    let first = MindHandle::write_document(
        host.handle.clone(),
        document("doc-bound", "silver birch bark\n", None),
    )
    .await
    .expect("the document is written");
    assert_eq!(first.entry.revision, Some(1));
    assert_eq!(first.receipt.provenance.committed_revision, Some(1));

    let second = MindHandle::write_document(
        host.handle.clone(),
        document("doc-bound-2", "granite under moss\n", Some(1)),
    )
    .await
    .expect("a second key advances the document");
    assert_eq!(second.entry.revision, Some(2));

    let replay = MindHandle::write_document(
        host.handle.clone(),
        document("doc-bound", "silver birch bark\n", None),
    )
    .await
    .expect("the first key replays");
    assert!(replay.receipt.replayed);
    assert_eq!(
        replay.entry.revision,
        Some(1),
        "the receipt-bound version, never the current head"
    );
    assert_eq!(replay.receipt.provenance.committed_revision, Some(1));
    host.shutdown().await;
}

/// A document receipt answers the digest its stored intent binds, and an unmatched lookup names no
/// receipt at all.
#[tokio::test]
async fn a_document_receipt_answers_its_stored_digest_and_an_unknown_names_none() {
    let host = host().await;
    MindHandle::write_document(
        host.handle.clone(),
        DocumentWriteRequest {
            idempotency_key: "doc-digest".to_owned(),
            entry_id: DOCUMENT.to_owned(),
            bytes: "silver birch bark\n".to_owned(),
            expected_base_revision: None,
        },
    )
    .await
    .expect("the document is written");

    let held = receipt(
        &host.handle,
        WriteOperationKind::KnowledgeDocumentWrite,
        "doc-digest",
    )
    .await;
    let digest = held
        .request_digest
        .clone()
        .expect("a committed document receipt names its stored digest");
    assert_eq!(digest.len(), 64);
    assert!(
        digest
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "the digest is 64 lowercase hex characters: {digest}"
    );
    assert_eq!(held.receipt_id, "doc-digest");

    let missing = receipt(
        &host.handle,
        WriteOperationKind::KnowledgeDocumentWrite,
        "doc-never-written",
    )
    .await;
    assert_eq!(missing.state, WriteReceiptState::Unknown);
    assert_eq!(
        missing.receipt_id, "",
        "an unmatched lookup names no receipt"
    );
    assert!(missing.request_digest.is_none());

    let declared = "0".repeat(64);
    let echoed = MindHandle::write_receipt(
        host.handle.clone(),
        WriteReceiptQuery {
            operation: WriteOperationKind::KnowledgeDocumentWrite,
            idempotency_key: "doc-never-written".to_owned(),
            request_digest: Some(declared.clone()),
        },
    )
    .await
    .expect("an unknown lookup still answers");
    assert_eq!(echoed.state, WriteReceiptState::Unknown);
    assert_eq!(echoed.receipt_id, "");
    assert_eq!(
        echoed.request_digest.as_deref(),
        Some(declared.as_str()),
        "a digest the caller supplied is echoed, never dropped"
    );
    host.shutdown().await;
}

/// A repeat after an interrupted settlement reads the receipt the write settled, not the in-flight
/// row the pre-probe saw.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_in_flight_review_receipt_is_re_read_once_the_repeat_settles_it() {
    let host = host().await;
    registered(&host).await;
    let captured = capture(&host, "cap-recover", "silver birch bark").await;
    let candidate = captured.candidate_ids[0].clone();
    let reviewed = MindHandle::review(host.handle.clone(), review_input("rev-recover", &candidate))
        .await
        .expect("the decision settles");
    assert_eq!(reviewed.receipt.state, WriteReceiptState::Committed);

    // The retained state a settlement fault leaves: the receipt and its intent are durable and
    // unsettled, which no API path can stage deliberately.
    use sqlx::Connection as _;
    let mut sql = tenant_sql(&host.root).await;
    {
        sqlx::query(
            "UPDATE memory_receipts SET status = 'pending', result_json = NULL, completed_at = NULL \
             WHERE op = 'memory.candidates.review' AND idempotency_key = ?",
        )
        .bind("rev-recover")
        .execute(&mut sql)
        .await
        .expect("retain the review receipt");
        sqlx::query("UPDATE memory_journal SET state = 'pending' WHERE state = 'applied'")
            .execute(&mut sql)
            .await
            .expect("restore the intent to pending");
    }
    let _ = sql.close().await;

    let recovered =
        MindHandle::review(host.handle.clone(), review_input("rev-recover", &candidate))
            .await
            .expect("the repeat settles the retained receipt");
    assert_eq!(
        recovered.receipt.state,
        WriteReceiptState::Committed,
        "the settled receipt, never the stale in-flight row"
    );
    assert!(
        !recovered.receipt.replayed,
        "this call settled the write, so it is no replay"
    );
    assert_eq!(
        recovered.receipt.receipt_id, reviewed.receipt.receipt_id,
        "one receipt, settled by the repeat"
    );
    assert_eq!(
        recovered.receipt.provenance.artifact_ids, reviewed.receipt.provenance.artifact_ids,
        "the settled receipt names the records the decision produced"
    );
    assert!(
        recovered.receipt.provenance.completed_at.is_some(),
        "a settled receipt carries its completion instant"
    );

    let replay = MindHandle::review(host.handle.clone(), review_input("rev-recover", &candidate))
        .await
        .expect("a settled key replays");
    assert!(replay.receipt.replayed);
    assert_eq!(replay.receipt.state, WriteReceiptState::Committed);
    host.shutdown().await;
}

/// A receipt answers only under the capability its write path needed: an unrelated live grant in
/// the same Mind never stands in for the revoked one.
#[tokio::test]
async fn a_receipt_lookup_needs_the_capability_its_write_used() {
    let host = host().await;
    MindHandle::issue_grant(
        host.handle.clone(),
        grant_input(CELL, &["recall"], "g-cell-recall"),
    )
    .await
    .expect("the unrelated grant issues");
    let write_grant = MindHandle::issue_grant(
        host.handle.clone(),
        grant_input(CELL, &["knowledge_read", "knowledge_write"], "g-cell-write"),
    )
    .await
    .expect("the write grant issues");
    let cell = Instance::new(
        MindcoreClient::open_mind_as(host.client.clone(), MIND.to_owned(), CELL.to_owned())
            .await
            .expect("the granted cell opens"),
    );
    let written = MindHandle::knowledge_put(
        cell.clone(),
        knowledge_input_at("kp-cell-scoped", CELL_ENTRY, "the cell note", None),
    )
    .await
    .expect("the granted cell writes");
    MindHandle::knowledge_put(
        host.handle.clone(),
        knowledge_input("kp-owner-scoped", "the owner note", None),
    )
    .await
    .expect("the owner writes under the same Mind");
    assert_eq!(
        receipt(&cell, WriteOperationKind::KnowledgePut, "kp-cell-scoped")
            .await
            .receipt_id,
        written.receipt.receipt_id
    );

    MindHandle::revoke_grant(
        host.handle.clone(),
        GrantRevokeInput {
            grant_id: write_grant.grant_id,
            expected_revision: 1,
            idempotency_key: "grv-scoped".to_owned(),
        },
    )
    .await
    .expect("the write grant is revoked");

    // The recall grant is still live, so admission alone would admit this handle.
    let (code, _) = refused(
        MindHandle::write_receipt(
            cell.clone(),
            WriteReceiptQuery {
                operation: WriteOperationKind::KnowledgePut,
                idempotency_key: "kp-cell-scoped".to_owned(),
                request_digest: None,
            },
        )
        .await
        .expect_err("the revoked write capability reads no receipt"),
    );
    assert_eq!(code, "NOT_AUTHORIZED");

    // The owner's own receipt under the same Mind still answers.
    let owner = receipt(
        &host.handle,
        WriteOperationKind::KnowledgePut,
        "kp-owner-scoped",
    )
    .await;
    assert_eq!(owner.state, WriteReceiptState::Committed);
    host.shutdown().await;
}

/// A revoked handle answers the authorization refusal before it interprets any input.
#[tokio::test]
async fn a_revoked_handle_answers_authorization_before_interpreting_its_input() {
    let host = host().await;
    let grant = MindHandle::issue_grant(
        host.handle.clone(),
        grant_input(CELL, &["knowledge_read", "knowledge_write"], "g-cell-order"),
    )
    .await
    .expect("the cell grant issues");
    let cell = Instance::new(
        MindcoreClient::open_mind_as(host.client.clone(), MIND.to_owned(), CELL.to_owned())
            .await
            .expect("the granted cell opens"),
    );
    MindHandle::revoke_grant(
        host.handle.clone(),
        GrantRevokeInput {
            grant_id: grant.grant_id,
            expected_revision: 1,
            idempotency_key: "grv-order".to_owned(),
        },
    )
    .await
    .expect("the grant is revoked");

    let (code, details) = refused(
        MindHandle::knowledge_put(
            cell.clone(),
            knowledge_input_at(
                "kp-spec-after-revoke",
                "spec.late",
                "the late document",
                None,
            ),
        )
        .await
        .expect_err("the reserved label is never interpreted first"),
    );
    assert_eq!(code, "NOT_AUTHORIZED", "{details:?}");

    let (code, _) = refused(
        MindHandle::knowledge_put_carrier(
            cell.clone(),
            KnowledgePutCarrierWriteRequest {
                idempotency_key: "kp-carrier-after-revoke".to_owned(),
                entry: knowledge_entry_at("ke_not_the_carrier", "the wrong carrier"),
                expected_base_revision: None,
            },
        )
        .await
        .expect_err("the carrier mismatch is never interpreted first"),
    );
    assert_eq!(code, "NOT_AUTHORIZED");
    host.shutdown().await;
}

/// F-005: a least-privilege subject-scoped capture grant runs capture, absorb and the receipt
/// lookups their shared `memory.capture` row answers.
#[tokio::test]
async fn a_subject_scoped_capture_grant_captures_and_reads_its_receipt() {
    let host = host().await;
    registered(&host).await;
    MindHandle::issue_grant(
        host.handle.clone(),
        subject_grant_input(CELL, &["capture"], SUBJECT, "g-cell-capture"),
    )
    .await
    .expect("the subject-scoped capture grant issues");
    let cell = open_as(&host, CELL).await;

    let captured = MindHandle::capture(
        cell.clone(),
        capture_input("cap-cell-subject", "silver birch bark"),
    )
    .await
    .expect("the subject-scoped capture settles");
    assert_eq!(captured.receipt.state, WriteReceiptState::Committed);
    assert_eq!(captured.candidate_ids.len(), 1);
    let held = receipt(&cell, WriteOperationKind::MemoryCapture, "cap-cell-subject").await;
    assert_eq!(held.state, WriteReceiptState::Committed);
    assert_eq!(held.receipt_id, captured.receipt.receipt_id);

    let absorbed = MindHandle::absorb(
        cell.clone(),
        AbsorbWriteRequest {
            idempotency_key: "abs-cell-subject".to_owned(),
            subject: SUBJECT.to_owned(),
            text: "silver birch bark".to_owned(),
            context: None,
            kind_hint: None,
            extensions: Some(json!({
                "mindcore": {
                    "source_id": "docs/abs-cell-subject",
                    "quote_span": { "start": 0, "end": "silver birch bark".len() },
                }
            })),
        },
    )
    .await
    .expect("the subject-scoped absorb settles");
    assert_eq!(absorbed.receipt.state, WriteReceiptState::Committed);
    let held_absorb = receipt(&cell, WriteOperationKind::MemoryAbsorb, "abs-cell-subject").await;
    assert_eq!(held_absorb.receipt_id, absorbed.receipt.receipt_id);
    host.shutdown().await;
}

/// F-005: a subject-scoped `review` + `records_write` grant decides one candidate of that subject
/// and reads the review receipt back.
#[tokio::test]
async fn a_subject_scoped_review_grant_reviews_and_reads_its_receipt() {
    let host = host().await;
    registered(&host).await;
    MindHandle::issue_grant(
        host.handle.clone(),
        subject_grant_input(CELL, &["capture"], SUBJECT, "g-cell-capture-review"),
    )
    .await
    .expect("the capture grant issues");
    let cell = open_as(&host, CELL).await;
    let captured = MindHandle::capture(
        cell.clone(),
        capture_input("cap-cell-review", "silver birch bark"),
    )
    .await
    .expect("the capture settles");
    let candidate = captured.candidate_ids[0].clone();

    MindHandle::issue_grant(
        host.handle.clone(),
        subject_grant_input(CELL, &["review", "records_write"], SUBJECT, "g-cell-review"),
    )
    .await
    .expect("the subject-scoped review grant issues");
    let reviewed = MindHandle::review(cell.clone(), review_input("rev-cell-subject", &candidate))
        .await
        .expect("the subject-scoped review settles");
    assert_eq!(reviewed.outcome, "promoted");
    let held = receipt(
        &cell,
        WriteOperationKind::MemoryCandidatesReview,
        "rev-cell-subject",
    )
    .await;
    assert_eq!(held.state, WriteReceiptState::Committed);
    assert_eq!(held.receipt_id, reviewed.receipt.receipt_id);
    assert_eq!(held.provenance.artifact_ids, reviewed.record_ids);
    host.shutdown().await;
}

/// F-005: another subject's live grant with the same capability never authorizes this subject's
/// receipt, and still serves its own subject.
#[tokio::test]
async fn a_live_grant_on_another_subject_never_reads_this_subjects_receipt() {
    let host = host().await;
    registered(&host).await;
    register(&host, OTHER_SUBJECT).await;
    let captured_grant = MindHandle::issue_grant(
        host.handle.clone(),
        subject_grant_input(CELL, &["capture"], SUBJECT, "g-cell-capture-a"),
    )
    .await
    .expect("the subject A grant issues");
    MindHandle::issue_grant(
        host.handle.clone(),
        subject_grant_input(CELL, &["capture"], OTHER_SUBJECT, "g-cell-capture-b"),
    )
    .await
    .expect("the subject B grant issues");
    let cell = open_as(&host, CELL).await;
    MindHandle::capture(
        cell.clone(),
        capture_input("cap-cell-a", "silver birch bark"),
    )
    .await
    .expect("the subject A capture settles");

    MindHandle::revoke_grant(
        host.handle.clone(),
        GrantRevokeInput {
            grant_id: captured_grant.grant_id,
            expected_revision: 1,
            idempotency_key: "grv-cell-capture-a".to_owned(),
        },
    )
    .await
    .expect("the subject A grant is revoked");

    // The subject B grant is live and carries the same capability; it covers only B.
    let (code, details) = refused(
        MindHandle::write_receipt(
            cell.clone(),
            WriteReceiptQuery {
                operation: WriteOperationKind::MemoryCapture,
                idempotency_key: "cap-cell-a".to_owned(),
                request_digest: None,
            },
        )
        .await
        .expect_err("subject B's grant reads no subject A receipt"),
    );
    assert_eq!(code, "NOT_AUTHORIZED", "{details:?}");

    let captured_b = MindHandle::capture(
        cell.clone(),
        capture_input_for("cap-cell-b", OTHER_SUBJECT, "silver birch bark"),
    )
    .await
    .expect("the subject B capture settles");
    let held_b = receipt(&cell, WriteOperationKind::MemoryCapture, "cap-cell-b").await;
    assert_eq!(held_b.receipt_id, captured_b.receipt.receipt_id);
    host.shutdown().await;
}

/// F-005: a revoked or expired subject grant refuses `NOT_AUTHORIZED` before any stored result
/// answers, even while another live grant keeps the handle admitted.
#[tokio::test]
async fn a_revoked_or_expired_subject_grant_reads_no_receipt() {
    let host = host().await;
    registered(&host).await;
    register(&host, OTHER_SUBJECT).await;
    let revoked = MindHandle::issue_grant(
        host.handle.clone(),
        subject_grant_input(CELL, &["capture"], SUBJECT, "g-cell-revoke-a"),
    )
    .await
    .expect("the subject A grant issues");
    MindHandle::issue_grant(
        host.handle.clone(),
        subject_grant_input(CELL, &["capture"], OTHER_SUBJECT, "g-cell-revoke-b"),
    )
    .await
    .expect("the subject B grant keeps the handle admitted");
    let cell = open_as(&host, CELL).await;
    MindHandle::capture(
        cell.clone(),
        capture_input("cap-cell-revoked", "silver birch bark"),
    )
    .await
    .expect("the subject A capture settles");
    MindHandle::revoke_grant(
        host.handle.clone(),
        GrantRevokeInput {
            grant_id: revoked.grant_id,
            expected_revision: 1,
            idempotency_key: "grv-cell-revoke-a".to_owned(),
        },
    )
    .await
    .expect("the subject A grant is revoked");
    let (code, details) = refused(
        MindHandle::write_receipt(
            cell.clone(),
            WriteReceiptQuery {
                operation: WriteOperationKind::MemoryCapture,
                idempotency_key: "cap-cell-revoked".to_owned(),
                request_digest: None,
            },
        )
        .await
        .expect_err("a revoked subject grant reads no receipt"),
    );
    assert_eq!(code, "NOT_AUTHORIZED", "{details:?}");

    // Expiry: the grant row lapses while the other subject's live grant keeps admission alive.
    let expiring = MindHandle::issue_grant(
        host.handle.clone(),
        subject_grant_input(CELL, &["capture"], SUBJECT, "g-cell-expire-a"),
    )
    .await
    .expect("the subject A grant re-issues");
    MindHandle::capture(
        cell.clone(),
        capture_input("cap-cell-expired", "silver birch bark"),
    )
    .await
    .expect("the subject A capture settles");
    {
        use sqlx::Connection as _;
        let mut sql = tenant_sql(&host.root).await;
        sqlx::query("UPDATE memory_grants SET expires_at = ? WHERE grant_id = ?")
            .bind("2000-01-01T00:00:00Z")
            .bind(&expiring.grant_id)
            .execute(&mut sql)
            .await
            .expect("the subject A grant expires");
        let _ = sql.close().await;
    }
    let (code, details) = refused(
        MindHandle::write_receipt(
            cell.clone(),
            WriteReceiptQuery {
                operation: WriteOperationKind::MemoryCapture,
                idempotency_key: "cap-cell-expired".to_owned(),
                request_digest: None,
            },
        )
        .await
        .expect_err("an expired subject grant reads no receipt"),
    );
    assert_eq!(code, "NOT_AUTHORIZED", "{details:?}");
    host.shutdown().await;
}

/// F-009: a subject-scoped `drop` decision settles and replays one receipt, and the candidate is
/// consumed exactly once. The write answers the receipt its own transaction committed, so no part
/// of the answer is a lookup that could refuse it.
#[tokio::test]
async fn a_subject_scoped_drop_review_settles_and_replays_one_receipt() {
    let host = host().await;
    registered(&host).await;
    MindHandle::issue_grant(
        host.handle.clone(),
        subject_grant_input(CELL, &["capture"], SUBJECT, "g-cell-drop-capture"),
    )
    .await
    .expect("the capture grant issues");
    let cell = open_as(&host, CELL).await;
    let captured = MindHandle::capture(
        cell.clone(),
        capture_input("cap-cell-drop", "silver birch bark"),
    )
    .await
    .expect("the capture settles");
    let candidate = captured.candidate_ids[0].clone();
    MindHandle::issue_grant(
        host.handle.clone(),
        subject_grant_input(
            CELL,
            &["review", "records_write"],
            SUBJECT,
            "g-cell-drop-review",
        ),
    )
    .await
    .expect("the review grant issues");

    let drop_input = |key: &str| ReviewWriteRequest {
        idempotency_key: key.to_owned(),
        candidate_id: candidate.clone(),
        decision: json!({ "action": "drop" }),
    };
    let dropped = MindHandle::review(cell.clone(), drop_input("rev-cell-drop"))
        .await
        .expect("the drop settles under the subject-scoped grant");
    assert_eq!(dropped.outcome, "dropped");
    assert!(dropped.record_ids.is_empty(), "a drop writes no record");
    assert_eq!(dropped.receipt.state, WriteReceiptState::Committed);
    assert!(!dropped.receipt.replayed);
    let held = receipt(
        &cell,
        WriteOperationKind::MemoryCandidatesReview,
        "rev-cell-drop",
    )
    .await;
    assert_eq!(held.state, WriteReceiptState::Committed);
    assert_eq!(held.receipt_id, dropped.receipt.receipt_id);

    let replay = MindHandle::review(cell.clone(), drop_input("rev-cell-drop"))
        .await
        .expect("the repeated key replays");
    assert!(replay.receipt.replayed);
    assert_eq!(replay.receipt.receipt_id, dropped.receipt.receipt_id);
    assert_eq!(replay.outcome, "dropped");

    let (code, details) = refused(
        MindHandle::review(cell, review_input("rev-cell-drop-again", &candidate))
            .await
            .expect_err("the consumed candidate is never decided twice"),
    );
    assert_eq!(code, "CANDIDATE_CONSUMED", "{details:?}");
    host.shutdown().await;
}

/// F-009: a capture or absorb the classifier leaves with no candidate still commits its receipt,
/// and a subject-scoped `capture` grant reads that receipt back from the write itself.
#[tokio::test]
async fn a_subject_scoped_zero_candidate_capture_and_absorb_settle_their_receipts() {
    let host = host().await;
    registered(&host).await;
    MindHandle::issue_grant(
        host.handle.clone(),
        subject_grant_input(CELL, &["capture"], SUBJECT, "g-cell-empty"),
    )
    .await
    .expect("the subject-scoped capture grant issues");
    let cell = open_as(&host, CELL).await;

    let captured = MindHandle::capture(cell.clone(), capture_input("cap-cell-empty", "   "))
        .await
        .expect("a capture the classifier drops still settles");
    assert!(captured.candidate_ids.is_empty());
    assert_eq!(captured.classified, 0);
    assert_eq!(captured.receipt.state, WriteReceiptState::Committed);
    assert!(captured.receipt.provenance.artifact_ids.is_empty());

    let absorbed = MindHandle::absorb(
        cell.clone(),
        AbsorbWriteRequest {
            idempotency_key: "abs-cell-empty".to_owned(),
            subject: SUBJECT.to_owned(),
            text: "   ".to_owned(),
            context: None,
            kind_hint: None,
            extensions: Some(json!({
                "mindcore": {
                    "source_id": "docs/abs-cell-empty",
                    "quote_span": { "start": 0, "end": 3 },
                }
            })),
        },
    )
    .await
    .expect("an absorb with no candidate still settles");
    assert!(absorbed.outcomes.is_empty());
    assert_eq!(absorbed.receipt.state, WriteReceiptState::Committed);
    assert!(absorbed.receipt.provenance.artifact_ids.is_empty());
    host.shutdown().await;
}

/// F-009: a repeat after an interrupted settlement settles the retained receipt under the same
/// subject-scoped grant and answers the receipt it just committed, not the stale in-flight row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subject_scoped_in_flight_review_retry_settles_its_receipt() {
    let host = host().await;
    registered(&host).await;
    MindHandle::issue_grant(
        host.handle.clone(),
        subject_grant_input(CELL, &["capture"], SUBJECT, "g-cell-recover-capture"),
    )
    .await
    .expect("the capture grant issues");
    let cell = open_as(&host, CELL).await;
    let captured = MindHandle::capture(
        cell.clone(),
        capture_input("cap-cell-recover", "silver birch bark"),
    )
    .await
    .expect("the capture settles");
    let candidate = captured.candidate_ids[0].clone();
    MindHandle::issue_grant(
        host.handle.clone(),
        subject_grant_input(
            CELL,
            &["review", "records_write"],
            SUBJECT,
            "g-cell-recover-review",
        ),
    )
    .await
    .expect("the review grant issues");
    let reviewed = MindHandle::review(cell.clone(), review_input("rev-cell-recover", &candidate))
        .await
        .expect("the decision settles");
    assert_eq!(reviewed.receipt.state, WriteReceiptState::Committed);

    // The retained state a settlement fault leaves: the receipt and its intent are durable and
    // unsettled, which no API path can stage deliberately.
    use sqlx::Connection as _;
    let mut sql = tenant_sql(&host.root).await;
    {
        sqlx::query(
            "UPDATE memory_receipts SET status = 'pending', result_json = NULL, completed_at = NULL \
             WHERE op = 'memory.candidates.review' AND idempotency_key = ?",
        )
        .bind("rev-cell-recover")
        .execute(&mut sql)
        .await
        .expect("retain the review receipt");
        sqlx::query("UPDATE memory_journal SET state = 'pending' WHERE state = 'applied'")
            .execute(&mut sql)
            .await
            .expect("restore the intent to pending");
    }
    let _ = sql.close().await;

    let recovered = MindHandle::review(cell.clone(), review_input("rev-cell-recover", &candidate))
        .await
        .expect("the repeat settles the retained receipt");
    assert_eq!(recovered.receipt.state, WriteReceiptState::Committed);
    assert!(
        !recovered.receipt.replayed,
        "this call settled the write, so it is no replay"
    );
    assert_eq!(
        recovered.receipt.receipt_id, reviewed.receipt.receipt_id,
        "one receipt, settled by the repeat"
    );

    let replay = MindHandle::review(cell.clone(), review_input("rev-cell-recover", &candidate))
        .await
        .expect("a settled key replays");
    assert!(replay.receipt.replayed);
    host.shutdown().await;
}

/// F-009: a reclaimed key resend answers the adapter's own expiry or conflict refusal under a
/// subject-scoped grant, because the write path no longer probes its receipt first.
#[tokio::test]
async fn a_subject_scoped_evicted_key_answers_expiry_and_conflict() {
    let host = host().await;
    registered(&host).await;
    MindHandle::issue_grant(
        host.handle.clone(),
        subject_grant_input(CELL, &["capture"], SUBJECT, "g-cell-evicted"),
    )
    .await
    .expect("the subject-scoped capture grant issues");
    let cell = open_as(&host, CELL).await;
    let captured = MindHandle::capture(
        cell.clone(),
        capture_input("cap-cell-evicted", "silver birch bark"),
    )
    .await
    .expect("the capture settles");
    assert_eq!(captured.candidate_ids.len(), 1);

    use sqlx::Connection as _;
    let mut sql = tenant_sql(&host.root).await;
    {
        sqlx::query(
            "UPDATE memory_receipts SET result_json = NULL \
             WHERE op = 'memory.capture' AND idempotency_key = ?",
        )
        .bind("cap-cell-evicted")
        .execute(&mut sql)
        .await
        .expect("the receipt body is reclaimed");
    }
    let _ = sql.close().await;

    let (code, details) = refused(
        MindHandle::capture(
            cell.clone(),
            capture_input("cap-cell-evicted", "silver birch bark"),
        )
        .await
        .expect_err("a reclaimed key never re-executes"),
    );
    assert_eq!(code, "RECEIPT_EXPIRED", "{details:?}");

    let (code, details) = refused(
        MindHandle::capture(cell, capture_input("cap-cell-evicted", "larch bark"))
            .await
            .expect_err("a changed payload under the key conflicts"),
    );
    assert_eq!(code, "IDEMPOTENCY_CONFLICT", "{details:?}");
    host.shutdown().await;
}

/// F-010: an absent receipt key answers `unknown` only to a caller that holds a live grant for the
/// queried operation's capabilities; an unrelated grant is refused without learning whether the
/// key was ever used.
#[tokio::test]
async fn an_absent_receipt_lookup_needs_a_live_grant_for_its_capabilities() {
    let host = host().await;
    registered(&host).await;
    MindHandle::issue_grant(
        host.handle.clone(),
        grant_input(CELL, &["recall"], "g-cell-recall-absent"),
    )
    .await
    .expect("the unrelated grant issues");
    let cell = open_as(&host, CELL).await;

    for operation in [
        WriteOperationKind::MemoryCapture,
        WriteOperationKind::MemoryCandidatesReview,
    ] {
        let (code, details) = refused(
            MindHandle::write_receipt(
                cell.clone(),
                WriteReceiptQuery {
                    operation,
                    idempotency_key: "never-written".to_owned(),
                    request_digest: None,
                },
            )
            .await
            .expect_err("an unrelated grant learns nothing about the key"),
        );
        assert_eq!(code, "NOT_AUTHORIZED", "{details:?}");
    }

    MindHandle::issue_grant(
        host.handle.clone(),
        subject_grant_input(CELL, &["capture"], SUBJECT, "g-cell-capture-absent"),
    )
    .await
    .expect("the subject-scoped capture grant issues");
    let held = receipt(&cell, WriteOperationKind::MemoryCapture, "never-written").await;
    assert_eq!(held.state, WriteReceiptState::Unknown);
    assert!(held.receipt_id.is_empty());

    // The review lookup still needs `review` and `records_write` on one live grant.
    let (code, _) = refused(
        MindHandle::write_receipt(
            cell,
            WriteReceiptQuery {
                operation: WriteOperationKind::MemoryCandidatesReview,
                idempotency_key: "never-written".to_owned(),
                request_digest: None,
            },
        )
        .await
        .expect_err("a capture grant never answers a review lookup"),
    );
    assert_eq!(code, "NOT_AUTHORIZED");
    host.shutdown().await;
}

#[tokio::test]
async fn supersede_and_revoke_knowledge_enforce_receipts_cas_carrier_and_grants() {
    let host = host().await;
    registered(&host).await;
    let carrier_id = host.handle.with(|handle| handle.carrier_entry_id());

    // Seed three entries: one to supersede, its live successor, and one to revoke.
    let old = MindHandle::knowledge_put(
        host.handle.clone(),
        knowledge_input_at("kp-ret-old", "ke_ret_old", "alpha retirement note", None),
    )
    .await
    .expect("old entry writes");
    let old_rev = old.entry.revision.expect("old revision");
    let successor = MindHandle::knowledge_put(
        host.handle.clone(),
        knowledge_input_at("kp-ret-new", "ke_ret_new", "beta successor note", None),
    )
    .await
    .expect("successor entry writes");
    let revoked_src = MindHandle::knowledge_put(
        host.handle.clone(),
        knowledge_input_at("kp-ret-rvk", "ke_ret_rvk", "gamma revoked note", None),
    )
    .await
    .expect("revoke target writes");
    let revoked_src_rev = revoked_src.entry.revision.expect("revoked target revision");
    assert_eq!(successor.entry.entry_id, "ke_ret_new");

    // Input validation refuses empty ids and invalid keys before hitting the store.
    let (code, _) = refused(
        MindHandle::supersede_knowledge(
            host.handle.clone(),
            KnowledgeSupersedeWriteRequest {
                idempotency_key: "sup-bad-id".to_owned(),
                entry_id: String::new(),
                expected_base_revision: old_rev,
                superseding_entry_id: "ke_ret_new".to_owned(),
            },
        )
        .await
        .expect_err("empty entry_id must refuse"),
    );
    assert_eq!(code, "INVALID_INPUT");
    let (code, _) = refused(
        MindHandle::revoke_knowledge(
            host.handle.clone(),
            KnowledgeRevokeWriteRequest {
                idempotency_key: String::new(),
                entry_id: "ke_ret_rvk".to_owned(),
                expected_base_revision: None,
            },
        )
        .await
        .expect_err("empty idempotencyKey must refuse"),
    );
    assert_eq!(code, "INVALID_INPUT");

    // Missing `knowledge_write` grant refuses NOT_AUTHORIZED.
    MindHandle::issue_grant(
        host.handle.clone(),
        grant_input(CELL, &["recall"], "g-cell-no-kw"),
    )
    .await
    .expect("grant issues");
    let cell = open_as(&host, CELL).await;
    let (code, _) = refused(
        MindHandle::supersede_knowledge(
            cell.clone(),
            KnowledgeSupersedeWriteRequest {
                idempotency_key: "sup-no-grant".to_owned(),
                entry_id: "ke_ret_old".to_owned(),
                expected_base_revision: old_rev,
                superseding_entry_id: "ke_ret_new".to_owned(),
            },
        )
        .await
        .expect_err("missing knowledge_write refuses supersede"),
    );
    assert_eq!(code, "NOT_AUTHORIZED");
    let (code, _) = refused(
        MindHandle::revoke_knowledge(
            cell,
            KnowledgeRevokeWriteRequest {
                idempotency_key: "rvk-no-grant".to_owned(),
                entry_id: "ke_ret_rvk".to_owned(),
                expected_base_revision: None,
            },
        )
        .await
        .expect_err("missing knowledge_write refuses revoke"),
    );
    assert_eq!(code, "NOT_AUTHORIZED");

    // Carrier entry cannot be superseded or revoked.
    let carrier_rev = MindHandle::knowledge_get(host.handle.clone(), carrier_id.clone(), None)
        .await
        .expect("carrier reads")
        .revision
        .expect("carrier revision");
    let (code, _) = refused(
        MindHandle::supersede_knowledge(
            host.handle.clone(),
            KnowledgeSupersedeWriteRequest {
                idempotency_key: "sup-carrier".to_owned(),
                entry_id: carrier_id.clone(),
                expected_base_revision: carrier_rev,
                superseding_entry_id: "ke_ret_new".to_owned(),
            },
        )
        .await
        .expect_err("carrier supersede must refuse"),
    );
    assert_eq!(code, "INVALID_INPUT");
    let (code, _) = refused(
        MindHandle::revoke_knowledge(
            host.handle.clone(),
            KnowledgeRevokeWriteRequest {
                idempotency_key: "rvk-carrier".to_owned(),
                entry_id: carrier_id,
                expected_base_revision: None,
            },
        )
        .await
        .expect_err("carrier revoke must refuse"),
    );
    assert_eq!(code, "INVALID_INPUT");

    // CAS mismatch refuses STORED_REVISION_STALE for both supersede and revoke.
    let (code, _) = refused(
        MindHandle::supersede_knowledge(
            host.handle.clone(),
            KnowledgeSupersedeWriteRequest {
                idempotency_key: "sup-stale".to_owned(),
                entry_id: "ke_ret_old".to_owned(),
                expected_base_revision: old_rev + 9,
                superseding_entry_id: "ke_ret_new".to_owned(),
            },
        )
        .await
        .expect_err("stale supersede must refuse"),
    );
    assert_eq!(code, "STORED_REVISION_STALE");
    let (code, _) = refused(
        MindHandle::revoke_knowledge(
            host.handle.clone(),
            KnowledgeRevokeWriteRequest {
                idempotency_key: "rvk-stale".to_owned(),
                entry_id: "ke_ret_rvk".to_owned(),
                expected_base_revision: Some(revoked_src_rev + 9),
            },
        )
        .await
        .expect_err("stale revoke must refuse"),
    );
    assert_eq!(code, "STORED_REVISION_STALE");

    // Supersede succeeds, replays identically, conflicts on changed payload, and exposes receipt.
    let sup_first = MindHandle::supersede_knowledge(
        host.handle.clone(),
        KnowledgeSupersedeWriteRequest {
            idempotency_key: "sup-ok-1".to_owned(),
            entry_id: "ke_ret_old".to_owned(),
            expected_base_revision: old_rev,
            superseding_entry_id: "ke_ret_new".to_owned(),
        },
    )
    .await
    .expect("supersede succeeds");
    assert_eq!(sup_first.entry_id, "ke_ret_old");
    assert_eq!(sup_first.revision, old_rev + 1);
    assert_eq!(sup_first.superseded_by.as_deref(), Some("ke_ret_new"));
    assert!(!sup_first.replayed);
    assert!(!sup_first.receipt.replayed);
    assert_eq!(
        sup_first.receipt.provenance.operation,
        WriteOperationKind::KnowledgeSupersede
    );
    assert_eq!(
        sup_first.receipt.provenance.artifact_ids,
        vec!["ke_ret_old"]
    );
    assert_eq!(
        sup_first.receipt.provenance.committed_revision,
        Some(old_rev + 1)
    );

    let sup_replay = MindHandle::supersede_knowledge(
        host.handle.clone(),
        KnowledgeSupersedeWriteRequest {
            idempotency_key: "sup-ok-1".to_owned(),
            entry_id: "ke_ret_old".to_owned(),
            expected_base_revision: old_rev,
            superseding_entry_id: "ke_ret_new".to_owned(),
        },
    )
    .await
    .expect("supersede replays");
    assert!(sup_replay.replayed);
    assert!(sup_replay.receipt.replayed);
    assert_eq!(sup_replay.revision, sup_first.revision);
    assert_eq!(sup_replay.receipt.receipt_id, sup_first.receipt.receipt_id);

    let (code, _) = refused(
        MindHandle::supersede_knowledge(
            host.handle.clone(),
            KnowledgeSupersedeWriteRequest {
                idempotency_key: "sup-ok-1".to_owned(),
                entry_id: "ke_ret_rvk".to_owned(),
                expected_base_revision: revoked_src_rev,
                superseding_entry_id: "ke_ret_new".to_owned(),
            },
        )
        .await
        .expect_err("reused key with different payload conflicts"),
    );
    assert_eq!(code, "IDEMPOTENCY_CONFLICT");

    let sup_held = receipt(
        &host.handle,
        WriteOperationKind::KnowledgeSupersede,
        "sup-ok-1",
    )
    .await;
    assert_eq!(sup_held.state, WriteReceiptState::Committed);
    assert_eq!(sup_held.provenance.artifact_ids, vec!["ke_ret_old"]);
    assert_eq!(sup_held.provenance.committed_revision, Some(old_rev + 1));

    // Revoke succeeds, replays identically, and exposes receipt.
    let rvk_first = MindHandle::revoke_knowledge(
        host.handle.clone(),
        KnowledgeRevokeWriteRequest {
            idempotency_key: "rvk-ok-1".to_owned(),
            entry_id: "ke_ret_rvk".to_owned(),
            expected_base_revision: Some(revoked_src_rev),
        },
    )
    .await
    .expect("revoke succeeds");
    assert_eq!(rvk_first.entry_id, "ke_ret_rvk");
    assert_eq!(rvk_first.revision, revoked_src_rev + 1);
    assert_eq!(rvk_first.superseded_by, None);
    assert!(!rvk_first.replayed);
    assert!(!rvk_first.receipt.replayed);
    assert_eq!(
        rvk_first.receipt.provenance.operation,
        WriteOperationKind::KnowledgeRevoke
    );
    assert_eq!(
        rvk_first.receipt.provenance.artifact_ids,
        vec!["ke_ret_rvk"]
    );
    assert_eq!(
        rvk_first.receipt.provenance.committed_revision,
        Some(revoked_src_rev + 1)
    );

    let rvk_replay = MindHandle::revoke_knowledge(
        host.handle.clone(),
        KnowledgeRevokeWriteRequest {
            idempotency_key: "rvk-ok-1".to_owned(),
            entry_id: "ke_ret_rvk".to_owned(),
            expected_base_revision: Some(revoked_src_rev),
        },
    )
    .await
    .expect("revoke replays");
    assert!(rvk_replay.replayed);
    assert!(rvk_replay.receipt.replayed);
    assert_eq!(rvk_replay.receipt.receipt_id, rvk_first.receipt.receipt_id);

    let rvk_held = receipt(
        &host.handle,
        WriteOperationKind::KnowledgeRevoke,
        "rvk-ok-1",
    )
    .await;
    assert_eq!(rvk_held.state, WriteReceiptState::Committed);
    assert_eq!(rvk_held.provenance.artifact_ids, vec!["ke_ret_rvk"]);
    assert_eq!(
        rvk_held.provenance.committed_revision,
        Some(revoked_src_rev + 1)
    );

    // Retired entries disappear from knowledgeListPage, recallContext, and assembleMindFrame.
    let page = MindHandle::knowledge_list_page(
        host.handle.clone(),
        KnowledgeListPageOptions {
            limit: 50,
            cursor: None,
        },
    )
    .await
    .expect("knowledgeListPage reads");
    let listed_ids: Vec<&str> = page.entries.iter().map(|e| e.entry_id.as_str()).collect();
    assert!(
        listed_ids.contains(&"ke_ret_new"),
        "live successor remains visible: {listed_ids:?}"
    );
    assert!(
        !listed_ids.contains(&"ke_ret_old"),
        "superseded entry disappears: {listed_ids:?}"
    );
    assert!(
        !listed_ids.contains(&"ke_ret_rvk"),
        "revoked entry disappears: {listed_ids:?}"
    );

    let packed = MindHandle::recall_context(
        host.handle.clone(),
        RecallContextInput {
            recall: RecallInput {
                subject: SUBJECT.to_owned(),
                selection: json!({"mode": "subject_all"}),
                max_items: 10,
                max_bytes: None,
                query: None,
                cursor: None,
            },
            max_tokens: 4096,
            knowledge: None,
            knowledge_reserve: None,
        },
    )
    .await
    .expect("recallContext reads");
    let packed_ids: Vec<&str> = packed
        .knowledge
        .iter()
        .map(|e| e.entry_id.as_str())
        .collect();
    assert!(
        packed_ids.contains(&"ke_ret_new"),
        "live successor packed: {packed_ids:?}"
    );
    assert!(
        !packed_ids.contains(&"ke_ret_old"),
        "superseded entry absent from recallContext: {packed_ids:?}"
    );
    assert!(
        !packed_ids.contains(&"ke_ret_rvk"),
        "revoked entry absent from recallContext: {packed_ids:?}"
    );

    let frame = MindHandle::assemble_mind_frame(
        host.handle.clone(),
        AssembleMindFrameInput {
            recall: RecallInput {
                subject: SUBJECT.to_owned(),
                selection: json!({"mode": "subject_all"}),
                max_items: 10,
                max_bytes: None,
                query: None,
                cursor: None,
            },
            counterparty_id: "cp_ret".to_owned(),
            scene_ctx: "retirement check".to_owned(),
            retrieval: FrameRetrievalInput {
                text: "alpha beta gamma note".to_owned(),
                query: None,
                k: 10,
                per_document_cap: 5,
            },
            budget: 4096,
            min_reserve: Some(64),
            now: "2026-12-26T12:00:00Z".to_owned(),
            host_ext: None,
            watermark: None,
        },
    )
    .await
    .expect("assembleMindFrame reads");
    let frame_json = serde_json::to_string(&frame.m2).expect("m2 serializes");
    assert!(
        !frame_json.contains("ke_ret_old"),
        "superseded entry absent from frame m2: {frame_json}"
    );
    assert!(
        !frame_json.contains("ke_ret_rvk"),
        "revoked entry absent from frame m2: {frame_json}"
    );
    let m1_debug = format!("{:?}", frame.m1);
    assert!(
        !m1_debug.contains("ke_ret_old") && !m1_debug.contains("ke_ret_rvk"),
        "retired entries absent from frame m1: {m1_debug}"
    );
    let wm_json = serde_json::to_string(&frame.watermark).expect("watermark serializes");
    assert!(
        !wm_json.contains("ke_ret_old") && !wm_json.contains("ke_ret_rvk"),
        "retired entries absent from frame watermark: {wm_json}"
    );
    assert!(
        !frame
            .completeness_flags
            .suppressed
            .iter()
            .any(|id| id == "ke_ret_new"),
        "live successor is not suppressed: {:?}",
        frame.completeness_flags.suppressed
    );
    assert!(
        frame
            .completeness_flags
            .suppressed
            .iter()
            .any(|id| id.contains("ke_ret_old")),
        "superseded entry recorded as suppressed: {:?}",
        frame.completeness_flags.suppressed
    );
    assert!(
        frame
            .completeness_flags
            .suppressed
            .iter()
            .any(|id| id.contains("ke_ret_rvk")),
        "revoked entry recorded as suppressed: {:?}",
        frame.completeness_flags.suppressed
    );
    let readiness = frame
        .completeness_flags
        .retrieval_readiness
        .as_ref()
        .expect("the frame reports lexical retrieval readiness");
    assert_eq!(readiness.lexical, ChannelReadinessKind::Served);
    assert_eq!(readiness.vector, ChannelReadinessKind::Unavailable);
    assert!(
        frame.cognition.is_none(),
        "a Mind that judged nothing exposes no cognition"
    );
    assert!(
        frame
            .facts
            .iter()
            .any(|item| item.get("entry_id").and_then(JsonValue::as_str) == Some("ke_ret_new")),
        "the live successor is admitted as a fact: {:?}",
        frame.facts
    );
    assert!(
        frame
            .facts
            .iter()
            .all(|item| item.get("entry_id").and_then(JsonValue::as_str) != Some("ke_ret_old")),
        "retired entries are absent from frame facts"
    );

    // The retired page lists both retired rows in entry-id order and paginates on its cursor.
    let first_retired = MindHandle::list_retired_knowledge(host.handle.clone(), 1, None)
        .await
        .expect("the retired page reads");
    assert_eq!(first_retired.entries.len(), 1);
    assert_eq!(first_retired.entries[0].entry_id, "ke_ret_old");
    assert_eq!(first_retired.entries[0].revision, old_rev + 1);
    assert_eq!(
        first_retired.entries[0].superseded_by.as_deref(),
        Some("ke_ret_new")
    );
    assert_eq!(first_retired.entries[0].revoked_at, None);
    assert_eq!(first_retired.entries[0].entry.entry_id, "ke_ret_old");
    assert_eq!(first_retired.entries[0].entry.revision, Some(old_rev + 1));
    let retired_cursor = first_retired
        .next_cursor
        .clone()
        .expect("the retired page continues");
    let second_retired =
        MindHandle::list_retired_knowledge(host.handle.clone(), 1, Some(retired_cursor))
            .await
            .expect("the second retired page reads");
    assert_eq!(second_retired.entries.len(), 1);
    assert_eq!(second_retired.entries[0].entry_id, "ke_ret_rvk");
    assert_eq!(second_retired.entries[0].superseded_by, None);
    assert!(second_retired.entries[0].revoked_at.is_some());
    assert!(
        second_retired.next_cursor.is_none(),
        "the retired walk ends"
    );

    // Bounds and malformed cursors are this boundary's own refusals.
    let (code, details) = refused(
        MindHandle::list_retired_knowledge(host.handle.clone(), 0, None)
            .await
            .expect_err("limit 0 refuses"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "PAGE_LIMIT_INVALID");
    let (code, _) = refused(
        MindHandle::list_retired_knowledge(host.handle.clone(), 513, None)
            .await
            .expect_err("limit 513 refuses"),
    );
    assert_eq!(code, "INVALID_INPUT");
    let (code, _) = refused(
        MindHandle::list_retired_knowledge(
            host.handle.clone(),
            10,
            Some("kr1.not-json".to_owned()),
        )
        .await
        .expect_err("a malformed cursor refuses"),
    );
    assert_eq!(code, "CURSOR_INVALID");

    // Supersession history walks the lineage oldest first with retained revision checkpoints.
    let history = MindHandle::knowledge_history(host.handle.clone(), "ke_ret_old".to_owned())
        .await
        .expect("the history reads");
    assert_eq!(history.entry_id, "ke_ret_old");
    assert_eq!(history.nodes.len(), 2);
    assert!(!history.cycle);
    assert!(!history.truncated);
    assert_eq!(history.nodes[0].entry_id, "ke_ret_old");
    assert_eq!(history.nodes[0].revision, old_rev + 1);
    assert_eq!(
        history.nodes[0].superseded_by.as_deref(),
        Some("ke_ret_new")
    );
    assert_eq!(history.nodes[0].revoked_at, None);
    assert_eq!(history.nodes[0].entry.entry_id, "ke_ret_old");
    assert_eq!(history.nodes[0].revisions.first(), Some(&1));
    assert_eq!(history.nodes[0].revisions.last(), Some(&(old_rev + 1)));
    assert_eq!(history.nodes[1].entry_id, "ke_ret_new");
    assert_eq!(history.nodes[1].revision, 1);
    assert_eq!(history.nodes[1].superseded_by, None);
    assert_eq!(history.nodes[1].entry.entry_id, "ke_ret_new");
    assert_eq!(history.nodes[1].revisions, vec![1]);

    let revoked_history =
        MindHandle::knowledge_history(host.handle.clone(), "ke_ret_rvk".to_owned())
            .await
            .expect("the revoked entry history reads");
    assert_eq!(revoked_history.nodes.len(), 1);
    assert_eq!(revoked_history.nodes[0].entry_id, "ke_ret_rvk");
    assert!(revoked_history.nodes[0].revoked_at.is_some());
    let (code, _) = refused(
        MindHandle::knowledge_history(host.handle.clone(), "ke_ret_missing".to_owned())
            .await
            .expect_err("a missing entry has no history"),
    );
    assert_eq!(code, "KNOWLEDGE_ENTRY_NOT_FOUND");
    let (code, details) = refused(
        MindHandle::knowledge_history(host.handle.clone(), String::new())
            .await
            .expect_err("an empty entry id refuses"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "ENTRY_ID_INVALID");

    host.shutdown().await;
}

#[tokio::test]
async fn update_and_delete_record_settle_with_receipts_cas_and_grants() {
    let host = host().await;
    registered(&host).await;

    // Seed one record through the ordinary keyed write path.
    let captured = capture(&host, "cap-rec-update", "record before update").await;
    let reviewed = MindHandle::review(
        host.handle.clone(),
        review_input("rev-rec-update", &captured.candidate_ids[0]),
    )
    .await
    .expect("the candidate promotes");
    let record_id = reviewed.record_ids[0].clone();

    // Invalid key and record id refuse before the store.
    let (code, details) = refused(
        MindHandle::update_record(
            host.handle.clone(),
            UpdateRecordWriteRequest {
                idempotency_key: String::new(),
                record_id: record_id.clone(),
                expected_revision: 1,
                content: json!({ "text": "never" }),
            },
        )
        .await
        .expect_err("an empty key refuses"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "IDEMPOTENCY_KEY_INVALID");
    let (code, details) = refused(
        MindHandle::delete_record(
            host.handle.clone(),
            DeleteRecordWriteRequest {
                idempotency_key: "del-rec-empty-id".to_owned(),
                record_id: String::new(),
                expected_revision: 1,
                reason: None,
            },
        )
        .await
        .expect_err("an empty record id refuses"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "RECORD_ID_INVALID");

    // Update succeeds, answers the assigned revision and receipt, and replays under the same key.
    let updated = MindHandle::update_record(
        host.handle.clone(),
        UpdateRecordWriteRequest {
            idempotency_key: "upd-rec-1".to_owned(),
            record_id: record_id.clone(),
            expected_revision: 1,
            content: json!({ "text": "record after update" }),
        },
    )
    .await
    .expect("the record update settles");
    assert_eq!(updated.record_id, record_id);
    assert_eq!(updated.revision, 2);
    assert_eq!(updated.receipt.idempotency_key, "upd-rec-1");
    assert_eq!(updated.receipt.operation, "memory.records.update");
    assert_eq!(updated.receipt.state, WriteReceiptState::Committed);
    assert_eq!(updated.receipt.principal_id, OWNER);
    assert_eq!(updated.receipt.mind_id, MIND);
    assert_eq!(updated.receipt.request_digest.len(), 64);
    assert!(!updated.receipt.receipt_id.is_empty());
    assert!(!updated.receipt.created_at.is_empty());
    assert!(!updated.receipt.completed_at.is_empty());

    let replayed = MindHandle::update_record(
        host.handle.clone(),
        UpdateRecordWriteRequest {
            idempotency_key: "upd-rec-1".to_owned(),
            record_id: record_id.clone(),
            expected_revision: 1,
            content: json!({ "text": "record after update" }),
        },
    )
    .await
    .expect("the record update replays");
    assert_eq!(replayed.revision, updated.revision);
    assert_eq!(replayed.receipt.receipt_id, updated.receipt.receipt_id);

    let (code, _) = refused(
        MindHandle::update_record(
            host.handle.clone(),
            UpdateRecordWriteRequest {
                idempotency_key: "upd-rec-1".to_owned(),
                record_id: record_id.clone(),
                expected_revision: 1,
                content: json!({ "text": "a different payload" }),
            },
        )
        .await
        .expect_err("a changed payload under the same key conflicts"),
    );
    assert_eq!(code, "IDEMPOTENCY_CONFLICT");

    let (code, _) = refused(
        MindHandle::update_record(
            host.handle.clone(),
            UpdateRecordWriteRequest {
                idempotency_key: "upd-rec-stale".to_owned(),
                record_id: record_id.clone(),
                expected_revision: 99,
                content: json!({ "text": "stale update" }),
            },
        )
        .await
        .expect_err("a stale revision refuses"),
    );
    assert_eq!(code, "REVISION_CONFLICT");

    // A grant lacking `records_write` coverage conceals the record as NOT_FOUND.
    MindHandle::issue_grant(
        host.handle.clone(),
        grant_input(CELL, &["recall"], "g-cell-no-records-write"),
    )
    .await
    .expect("grant issues");
    let cell = open_as(&host, CELL).await;
    let (code, _) = refused(
        MindHandle::update_record(
            cell,
            UpdateRecordWriteRequest {
                idempotency_key: "upd-rec-no-grant".to_owned(),
                record_id: record_id.clone(),
                expected_revision: 2,
                content: json!({ "text": "not allowed" }),
            },
        )
        .await
        .expect_err("a cell without records_write refuses"),
    );
    assert_eq!(code, "NOT_FOUND");

    // Delete tombstones the record, records the reason, replays and refuses a second delete.
    let deleted = MindHandle::delete_record(
        host.handle.clone(),
        DeleteRecordWriteRequest {
            idempotency_key: "del-rec-1".to_owned(),
            record_id: record_id.clone(),
            expected_revision: 2,
            reason: Some("superseded by a later capture".to_owned()),
        },
    )
    .await
    .expect("the record deletion settles");
    assert_eq!(deleted.record_id, record_id);
    assert!(deleted.tombstoned);
    assert_eq!(deleted.receipt.idempotency_key, "del-rec-1");
    assert_eq!(deleted.receipt.operation, "memory.records.delete");
    assert_eq!(deleted.receipt.state, WriteReceiptState::Committed);
    assert_eq!(deleted.receipt.principal_id, OWNER);
    assert_eq!(deleted.receipt.mind_id, MIND);

    let delete_replay = MindHandle::delete_record(
        host.handle.clone(),
        DeleteRecordWriteRequest {
            idempotency_key: "del-rec-1".to_owned(),
            record_id: record_id.clone(),
            expected_revision: 2,
            reason: Some("superseded by a later capture".to_owned()),
        },
    )
    .await
    .expect("the record deletion replays");
    assert_eq!(delete_replay.receipt.receipt_id, deleted.receipt.receipt_id);

    let (code, _) = refused(
        MindHandle::delete_record(
            host.handle.clone(),
            DeleteRecordWriteRequest {
                idempotency_key: "del-rec-again".to_owned(),
                record_id: record_id.clone(),
                expected_revision: 3,
                reason: None,
            },
        )
        .await
        .expect_err("an already tombstoned record refuses"),
    );
    assert_eq!(code, "INVALID_STATUS_TRANSITION");

    // The tombstoned record reads back emptied with its tombstone.
    let read = MindHandle::records_list(
        host.handle.clone(),
        mindcore_nshm::RecordsListInput {
            subject_id: Some(SUBJECT.to_owned()),
            profile_subject: None,
            scope: None,
            include_tombstoned: Some(true),
            limit: None,
            cursor: None,
        },
    )
    .await
    .expect("the tombstoned record lists");
    let tombstoned = read
        .records
        .iter()
        .find(|record| record.record_id == record_id)
        .expect("the tombstoned record is listed");
    assert_eq!(tombstoned.revision, 3);
    assert_eq!(tombstoned.content["text"], "");
    assert_eq!(
        tombstoned.tombstone.as_ref().unwrap()["reason"],
        "superseded by a later capture"
    );

    host.shutdown().await;
}
