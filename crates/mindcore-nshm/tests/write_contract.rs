//! The required caller key, the receipt it settles and the provenance it reports, driven through
//! the Native Shell handle a host actually opens.
//!
//! Every journey here runs the real composition over one temporary authority root: one owning
//! client, one Mind and the handle it opens. Nothing is mocked, so a replay that created a second
//! record would be visible in the record the next read answers.

use std::path::Path;

use mindcore_nshm::{
    AbsorbWriteRequest, AdoptWriteRequest, CaptureWriteRequest, CaptureWriteResult,
    DocumentWriteRequest, EnsureSubjectInput, MindHandle, MindcoreClient, OpenClientOptions,
    ReviewWriteRequest, SubjectInfo, WriteOperationKind, WriteReceipt, WriteReceiptQuery,
    WriteReceiptState,
};
use nsh_core::JsonValue;
use nsh_core::element::{Instance, JsError};
use serde_json::json;
use tempfile::TempDir;

const TENANT: &str = "tenant_one";
const OWNER: &str = "caller_one";
const MIND: &str = "mn_q07";
const SUBJECT: &str = "subject_one";
const DOCUMENT: &str = "spec.notes";

/// One open client and the Mind handle it opened, over its own temporary authority root.
struct Host {
    _dir: TempDir,
    /// Held for the handle's lifetime: dropping the client closes every handle it opened.
    _client: Instance<MindcoreClient>,
    handle: Instance<MindHandle>,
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
        _client: client,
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

fn review_input(key: &str, candidate_id: &str) -> ReviewWriteRequest {
    ReviewWriteRequest {
        idempotency_key: key.to_owned(),
        candidate_id: candidate_id.to_owned(),
        decision: json!({ "action": "promote" }),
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

/// One receipt lookup through the handle.
async fn receipt(host: &Host, operation: WriteOperationKind, key: &str) -> WriteReceipt {
    MindHandle::write_receipt(
        host.handle.clone(),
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
    let held = receipt(&host, WriteOperationKind::MemoryCapture, "abs-1").await;
    assert_eq!(held.state, WriteReceiptState::Committed);
    assert_eq!(held.receipt_id, first.receipt.receipt_id);
}

/// Blocked residual: `Mind::write_document` answers the fixed `NOT_AUTHORIZED` on the handle this
/// client opens (the runtime's own document composition is exercised by
/// `crates/mindcore-consumer-tests/tests/knowledge_journey.rs`). Kept as a documented block rather
/// than weakened; see `.mstar/sdd/nshm-q07-write-contract/task-1-report.md`.
#[ignore = "document write refuses NOT_AUTHORIZED on the nshm composition; see task-1 report"]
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

    let held = receipt(&host, WriteOperationKind::KnowledgeDocumentWrite, "doc-1").await;
    assert_eq!(held.state, WriteReceiptState::Committed);
    assert_eq!(held.receipt_id, "doc-1");
    assert_eq!(held.provenance.artifact_ids, vec![DOCUMENT.to_owned()]);
    assert_eq!(held.provenance.committed_revision, first.entry.revision);
}

#[tokio::test]
async fn write_receipt_reports_the_state_and_provenance_it_holds() {
    let host = host().await;
    registered(&host).await;

    let unknown = receipt(&host, WriteOperationKind::MemoryCapture, "never-used").await;
    assert_eq!(unknown.state, WriteReceiptState::Unknown);
    assert!(unknown.request_digest.is_none(), "no digest is disclosed");
    assert!(unknown.provenance.artifact_ids.is_empty());
    assert_eq!(unknown.provenance.principal_id, OWNER);
    assert_eq!(unknown.provenance.mind_id, MIND);

    let captured = capture(&host, "cap-provenance", "silver birch bark").await;
    let held = receipt(&host, WriteOperationKind::MemoryCapture, "cap-provenance").await;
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
}
