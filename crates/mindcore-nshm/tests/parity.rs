//! Deterministic nshm parity against the facade reference: the same authority state written
//! through the Native Shell handle is read, replayed and refused through the runtime facade, so
//! success values, `replayed: true` answers, single-record replay and refusal `code`+`details`
//! match across the two forms.

use std::path::Path;
use std::sync::Arc;

use mindcore_nshm::{
    AdoptWriteRequest, CaptureWriteRequest, CreateMindOptions, DocumentWriteRequest,
    EnsureSubjectInput, KnowledgeEntryView, KnowledgePutWriteRequest, MindHandle, MindcoreClient,
    OpenClientOptions, ReviewWriteRequest, WriteOperationKind, WriteReceipt, WriteReceiptState,
};
use mindcore_runtime::ingest::SourceDocument;
use mindcore_runtime::{
    Capture, HostServices, KnowledgeAdoptRequest, KnowledgeEntry, MemoryCandidatesReviewDecision,
    MemoryRecordsListRequest, MemoryWriteReceipt, MemoryWriteReceiptState, Mind, MindStore,
    Principal, SpokeResult, TenantAuthorities, TenantRepos, activation, journal_dir,
};
use nsh_core::element::{Instance, JsError};
use serde_json::{Value, json};
use tempfile::TempDir;

const TENANT: &str = "tenant_one";
const OWNER: &str = "caller_one";
const MIND: &str = "mn_q10_parity";
const SUBJECT: &str = "subject_one";
const ENTRY: &str = "ke_parity";
const DOCUMENT: &str = "spec.parity";
const SHARED_SCOPE: &str = "spc_shared";
const SHARED_ENTRY: &str = "ke_shared";

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

/// The code and optional details of one structured nshm refusal.
fn refusal(error: JsError) -> (String, Option<Value>) {
    let JsError::Fields(fields) = error else {
        panic!("expected a structured refusal, got {error:?}");
    };
    let code = fields
        .field("code")
        .and_then(Value::as_str)
        .expect("a refusal code")
        .to_owned();
    (code, fields.field("details").cloned())
}

/// The code and optional details of one facade refusal.
fn rejected<T>(result: SpokeResult<T>) -> (String, Option<Value>) {
    match result {
        SpokeResult::Reject(reject) => (
            reject.code.as_str().to_owned(),
            reject.details.map(Value::Object),
        ),
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

/// One ordinary Knowledge entry, as the wire carries it.
fn knowledge_entry_at(entry_id: &str, name: &str) -> Value {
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

fn knowledge_entry(name: &str) -> Value {
    knowledge_entry_at(ENTRY, name)
}

fn knowledge_input_at(key: &str, entry_id: &str, name: &str) -> KnowledgePutWriteRequest {
    KnowledgePutWriteRequest {
        idempotency_key: key.to_owned(),
        entry: knowledge_entry_at(entry_id, name),
        expected_base_revision: None,
    }
}

fn knowledge_input(key: &str, name: &str) -> KnowledgePutWriteRequest {
    knowledge_input_at(key, ENTRY, name)
}

fn capture_extensions(key: &str, text: &str) -> Value {
    json!({
        "mindcore": {
            "source_id": format!("docs/{key}"),
            "quote_span": { "start": 0, "end": text.len() },
        }
    })
}

fn capture_input(key: &str, text: &str) -> CaptureWriteRequest {
    CaptureWriteRequest {
        idempotency_key: key.to_owned(),
        subject: SUBJECT.to_owned(),
        text: text.to_owned(),
        context: None,
        kind_hint: None,
        extensions: Some(capture_extensions(key, text)),
    }
}

fn review_input(key: &str, candidate_id: &str) -> ReviewWriteRequest {
    ReviewWriteRequest {
        idempotency_key: key.to_owned(),
        candidate_id: candidate_id.to_owned(),
        decision: json!({ "action": "promote" }),
    }
}

fn document_input(key: &str, bytes: &str) -> DocumentWriteRequest {
    DocumentWriteRequest {
        idempotency_key: key.to_owned(),
        entry_id: DOCUMENT.to_owned(),
        bytes: bytes.to_owned(),
        expected_base_revision: None,
    }
}

/// The nshm entry view equals the facade entry's own wire projection.
fn assert_entry_parity(view: &KnowledgeEntryView, entry: &KnowledgeEntry) {
    let wire = serde_json::to_value(entry).expect("the facade entry prints");
    assert_eq!(wire["entry_id"].as_str(), Some(view.entry_id.as_str()));
    assert_eq!(wire["entry_type"].as_str(), Some(view.entry_type.as_str()));
    assert_eq!(
        wire["canonical_name"].as_str(),
        Some(view.canonical_name.as_str())
    );
    assert_eq!(wire["status"].as_str(), Some(view.status.as_str()));
    assert_eq!(wire.get("revision").and_then(Value::as_u64), view.revision);
    assert_eq!(
        wire.get("owner").and_then(Value::as_str),
        view.owner.as_deref()
    );
    assert_eq!(
        wire.get("disclosure").and_then(Value::as_str),
        view.disclosure.as_deref()
    );
    assert_eq!(wire.get("body").cloned().unwrap_or(Value::Null), view.body);
    assert_eq!(
        wire.get("modules").cloned().unwrap_or(Value::Null),
        view.modules
    );
    assert_eq!(
        wire.get("extensions").cloned().unwrap_or(Value::Null),
        view.extensions
    );
    assert_eq!(
        wire.get("source_anchor")
            .filter(|value| !value.is_null())
            .cloned(),
        view.source_anchor
    );
    assert_eq!(
        wire.get("adoption_anchor")
            .filter(|value| !value.is_null())
            .cloned(),
        view.adoption_anchor
    );
}

/// The receipt nshm projected and the facade's persisted receipt describe one row.
fn assert_persisted_receipt(
    nshm: &WriteReceipt,
    facade: &MemoryWriteReceipt,
    receipt_id: &str,
    digest: &str,
) {
    assert_eq!(nshm.receipt_id, receipt_id);
    assert_eq!(nshm.request_digest.as_deref(), Some(digest));
    assert_eq!(nshm.state, WriteReceiptState::Committed);
    assert_eq!(facade.receipt_id, receipt_id);
    assert_eq!(facade.request_digest, digest);
    assert!(matches!(
        facade.state,
        MemoryWriteReceiptState::Committed { .. }
    ));
}

async fn open_client(root: &Path, journal: &Path) -> Instance<MindcoreClient> {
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

#[tokio::test]
async fn nshm_answers_match_the_facade_reference_for_success_replay_and_refusal() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let journal = dir.path().join("journal");
    std::fs::create_dir_all(&journal).expect("the host creates its journal root");

    let client = open_client(&root, &journal).await;
    MindcoreClient::create_mind(
        client.clone(),
        Some(CreateMindOptions {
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
    MindHandle::ensure_subject(
        handle.clone(),
        EnsureSubjectInput {
            subject_id: SUBJECT.to_owned(),
        },
    )
    .await
    .expect("the subject registers");

    // Knowledge put: success, replay, conflict and reserved-label refusal.
    let first_put = MindHandle::knowledge_put(
        handle.clone(),
        knowledge_input("kp-parity", "the parity note"),
    )
    .await
    .expect("the entry is written");
    assert_eq!(first_put.entry.entry_id, ENTRY);
    assert_eq!(first_put.entry.revision, Some(1));
    assert_eq!(first_put.receipt.state, WriteReceiptState::Committed);
    assert!(!first_put.receipt.replayed);
    assert_eq!(
        first_put.receipt.provenance.operation,
        WriteOperationKind::KnowledgePut
    );
    assert_eq!(first_put.receipt.provenance.principal_id, OWNER);
    assert_eq!(first_put.receipt.provenance.mind_id, MIND);
    assert_eq!(
        first_put.receipt.provenance.artifact_ids,
        vec![ENTRY.to_owned()]
    );
    assert_eq!(first_put.receipt.provenance.committed_revision, Some(1));
    let put_receipt_id = first_put.receipt.receipt_id.clone();
    let put_digest = first_put
        .receipt
        .request_digest
        .clone()
        .expect("a committed receipt names its request digest");
    assert_eq!(put_digest.len(), 64);

    let replay_put = MindHandle::knowledge_put(
        handle.clone(),
        knowledge_input("kp-parity", "the parity note"),
    )
    .await
    .expect("the repeated key replays");
    assert!(replay_put.receipt.replayed);
    assert_eq!(replay_put.receipt.receipt_id, put_receipt_id);
    assert_eq!(
        replay_put.receipt.request_digest.as_deref(),
        Some(put_digest.as_str())
    );
    assert_eq!(replay_put.entry.revision, Some(1));

    let put_conflict = refusal(
        MindHandle::knowledge_put(
            handle.clone(),
            knowledge_input("kp-parity", "the changed note"),
        )
        .await
        .expect_err("one key carrying another entry conflicts"),
    );
    assert_eq!(put_conflict.0, "IDEMPOTENCY_CONFLICT");
    assert_eq!(
        put_conflict
            .1
            .as_ref()
            .and_then(|details| details["reason"].as_str()),
        Some("REQUEST_DIGEST_MISMATCH")
    );

    let reserved_refusal = refusal(
        MindHandle::knowledge_put(
            handle.clone(),
            knowledge_input_at("kp-reserved", DOCUMENT, "a document by id"),
        )
        .await
        .expect_err("the reserved document label is refused"),
    );
    assert_eq!(reserved_refusal.0, "INVALID_INPUT");
    assert_eq!(
        reserved_refusal
            .1
            .as_ref()
            .and_then(|details| details["reason"].as_str()),
        Some("DOCUMENT_LABEL_INVALID")
    );

    // Capture: success, replay and conflict.
    let first_capture = MindHandle::capture(
        handle.clone(),
        capture_input("cap-parity", "silver birch bark"),
    )
    .await
    .expect("the capture settles");
    assert_eq!(first_capture.candidate_ids.len(), 1);
    assert_eq!(first_capture.classified, 1);
    assert_eq!(first_capture.receipt.state, WriteReceiptState::Committed);
    assert!(!first_capture.receipt.replayed);
    let capture_receipt_id = first_capture.receipt.receipt_id.clone();
    let capture_digest = first_capture
        .receipt
        .request_digest
        .clone()
        .expect("a committed receipt names its request digest");

    let replay_capture = MindHandle::capture(
        handle.clone(),
        capture_input("cap-parity", "silver birch bark"),
    )
    .await
    .expect("the repeated key replays");
    assert!(replay_capture.receipt.replayed);
    assert_eq!(replay_capture.receipt.receipt_id, capture_receipt_id);
    assert_eq!(
        replay_capture.receipt.request_digest.as_deref(),
        Some(capture_digest.as_str())
    );
    assert_eq!(replay_capture.candidate_ids, first_capture.candidate_ids);
    assert_eq!(replay_capture.classified, 1);

    let capture_conflict = refusal(
        MindHandle::capture(
            handle.clone(),
            capture_input("cap-parity", "silver birch root"),
        )
        .await
        .expect_err("one key carrying another capture conflicts"),
    );
    assert_eq!(capture_conflict.0, "IDEMPOTENCY_CONFLICT");

    // Review: promote, replay with one record, and conflict against a second candidate.
    let candidate = first_capture.candidate_ids[0].clone();
    let first_review = MindHandle::review(handle.clone(), review_input("rev-parity", &candidate))
        .await
        .expect("the decision settles");
    assert_eq!(first_review.outcome, "promoted");
    assert_eq!(first_review.record_ids.len(), 1);
    assert!(!first_review.receipt.replayed);
    assert_eq!(
        first_review.receipt.provenance.operation,
        WriteOperationKind::MemoryCandidatesReview
    );
    assert_eq!(
        first_review.receipt.provenance.artifact_ids,
        first_review.record_ids
    );
    let review_receipt_id = first_review.receipt.receipt_id.clone();
    let review_digest = first_review
        .receipt
        .request_digest
        .clone()
        .expect("a committed receipt names its request digest");

    let replay_review = MindHandle::review(handle.clone(), review_input("rev-parity", &candidate))
        .await
        .expect("the repeated key replays");
    assert!(replay_review.receipt.replayed);
    assert_eq!(replay_review.receipt.receipt_id, review_receipt_id);
    assert_eq!(
        replay_review.receipt.request_digest.as_deref(),
        Some(review_digest.as_str())
    );
    assert_eq!(replay_review.record_ids, first_review.record_ids);

    let other_capture = MindHandle::capture(
        handle.clone(),
        capture_input("cap-other", "granite under moss"),
    )
    .await
    .expect("the second capture settles");
    let other_candidate = other_capture.candidate_ids[0].clone();
    let review_conflict = refusal(
        MindHandle::review(handle.clone(), review_input("rev-parity", &other_candidate))
            .await
            .expect_err("one key carrying another decision conflicts"),
    );
    assert_eq!(review_conflict.0, "IDEMPOTENCY_CONFLICT");

    // Document write: success, replay and conflict.
    let first_doc = MindHandle::write_document(
        handle.clone(),
        document_input("doc-parity", "the parity document\n"),
    )
    .await
    .expect("the document is written");
    assert_eq!(first_doc.entry.entry_id, DOCUMENT);
    assert_eq!(first_doc.entry.revision, Some(1));
    assert_eq!(first_doc.receipt.state, WriteReceiptState::Committed);
    assert!(!first_doc.receipt.replayed);
    assert_eq!(first_doc.receipt.receipt_id, "doc-parity");
    assert_eq!(
        first_doc.receipt.provenance.operation,
        WriteOperationKind::KnowledgeDocumentWrite
    );
    assert_eq!(
        first_doc.receipt.provenance.artifact_ids,
        vec![DOCUMENT.to_owned()]
    );
    assert_eq!(first_doc.receipt.provenance.committed_revision, Some(1));
    assert_eq!(first_doc.receipt.outcomes.len(), 1);
    assert!(first_doc.receipt.outcomes[0].published);

    let replay_doc = MindHandle::write_document(
        handle.clone(),
        document_input("doc-parity", "the parity document\n"),
    )
    .await
    .expect("the repeated key replays");
    assert!(replay_doc.receipt.replayed);
    assert_eq!(replay_doc.entry.revision, Some(1));
    assert_eq!(replay_doc.receipt.receipt_id, first_doc.receipt.receipt_id);

    let doc_conflict = refusal(
        MindHandle::write_document(
            handle.clone(),
            document_input("doc-parity", "changed bytes\n"),
        )
        .await
        .expect_err("one key carrying another document conflicts"),
    );
    assert_eq!(doc_conflict.0, "IDEMPOTENCY_CONFLICT");

    // A handle without an adoption route answers the fixed NOT_AUTHORIZED refusal.
    let adopt_refusal = refusal(
        MindHandle::adopt(
            handle.clone(),
            AdoptWriteRequest {
                idempotency_key: "adopt-parity".to_owned(),
                source_scope_id: SHARED_SCOPE.to_owned(),
                source_entry_id: SHARED_ENTRY.to_owned(),
                source_revision: 1,
                destination_entry_id: None,
            },
        )
        .await
        .expect_err("a route-less handle adopts nothing"),
    );
    assert_eq!(adopt_refusal.0, "NOT_AUTHORIZED");
    assert!(adopt_refusal.1.is_none());

    MindcoreClient::close(client)
        .await
        .expect("the client closes and releases its claim");

    // Facade reference over the same persisted authority root.
    let authorities = Arc::new(ok(TenantAuthorities::open(root.clone()).await));
    let tenant = ok(authorities.for_tenant(TENANT).await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    let _documents = ok(repos.for_tenant(TENANT).await);
    ok(activation::activate(&tenant.connection).await);
    let store = MindStore::from_tenant(&tenant, HostServices::single_threaded());
    let principal: Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": {"mindcore": {"tenant": TENANT}},
    }))
    .expect("the host principal");
    let mind = ok(Mind::open_authenticated(&store, principal, MIND, &repos).await)
        .with_journal_publisher(journal_dir(journal.clone()));

    let stored = ok(mind.knowledge_get(ENTRY, None).await);
    assert_entry_parity(&first_put.entry, &stored);
    let entry: KnowledgeEntry =
        serde_json::from_value(knowledge_entry("the parity note")).expect("the entry decodes");
    let facade_put = ok(mind.knowledge_put(entry, None, "kp-parity").await);
    assert!(facade_put.replayed, "the facade replays the nshm receipt");
    assert_entry_parity(&first_put.entry, &facade_put.entry);
    assert_persisted_receipt(
        &first_put.receipt,
        &facade_put.receipt,
        &put_receipt_id,
        &put_digest,
    );
    let facade_put_conflict = rejected(
        mind.knowledge_put(
            serde_json::from_value(knowledge_entry("the changed note")).expect("the entry decodes"),
            None,
            "kp-parity",
        )
        .await,
    );
    assert_eq!(facade_put_conflict, put_conflict);
    let facade_reserved = rejected(
        mind.knowledge_put(
            serde_json::from_value(knowledge_entry_at(DOCUMENT, "a document by id"))
                .expect("the entry decodes"),
            None,
            "kp-reserved",
        )
        .await,
    );
    assert_eq!(facade_reserved, reserved_refusal);

    let text = "silver birch bark";
    let content = json!({ "text": text });
    let extensions = capture_extensions("cap-parity", text);
    let facade_capture = ok(mind
        .capture_with_receipt(&Capture {
            subject: SUBJECT,
            context: None,
            content: &content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: "cap-parity",
            extensions: Some(&extensions),
        })
        .await);
    assert!(facade_capture.replayed, "the facade replays the capture");
    assert_persisted_receipt(
        &first_capture.receipt,
        &facade_capture.receipt,
        &capture_receipt_id,
        &capture_digest,
    );
    let capture_body =
        serde_json::to_value(&facade_capture.response).expect("the capture response prints");
    assert_eq!(
        capture_body["result"]["candidate_ids"],
        serde_json::to_value(&first_capture.candidate_ids).expect("the candidates print")
    );
    assert_eq!(
        capture_body["result"]["classified"].as_u64(),
        Some(first_capture.classified)
    );
    let changed_text = "silver birch root";
    let changed_content = json!({ "text": changed_text });
    let changed_extensions = capture_extensions("cap-parity", changed_text);
    let facade_capture_conflict = rejected(
        mind.capture_with_receipt(&Capture {
            subject: SUBJECT,
            context: None,
            content: &changed_content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: "cap-parity",
            extensions: Some(&changed_extensions),
        })
        .await,
    );
    assert_eq!(facade_capture_conflict, capture_conflict);

    let decision: MemoryCandidatesReviewDecision =
        serde_json::from_value(json!({ "action": "promote" })).expect("the promote decision");
    let facade_review = ok(mind
        .review_with_receipt(&candidate, &decision, "rev-parity")
        .await);
    assert!(facade_review.replayed, "the facade replays the review");
    assert_persisted_receipt(
        &first_review.receipt,
        &facade_review.receipt,
        &review_receipt_id,
        &review_digest,
    );
    let review_body =
        serde_json::to_value(&facade_review.response).expect("the review response prints");
    assert_eq!(
        review_body["result"]["outcome"].as_str(),
        Some(first_review.outcome.as_str())
    );
    assert_eq!(
        review_body["result"]["record_ids"],
        serde_json::to_value(&first_review.record_ids).expect("the records print")
    );
    let records_request: MemoryRecordsListRequest = serde_json::from_value(json!({
        "space_id": MIND,
        "subject_id": SUBJECT,
        "selection": {"mode": "subject_all"},
        "include_tombstoned": false,
    }))
    .expect("the records list request");
    let listed = serde_json::to_value(ok(mind.list_records(&records_request).await))
        .expect("the record page prints");
    assert_eq!(
        listed["records"].as_array().expect("a record page").len(),
        1,
        "the replay created no second record"
    );
    let facade_review_conflict = rejected(
        mind.review_with_receipt(&other_candidate, &decision, "rev-parity")
            .await,
    );
    assert_eq!(facade_review_conflict, review_conflict);

    let source = SourceDocument {
        entry_id: DOCUMENT.to_owned(),
        bytes: "the parity document\n".to_owned(),
    };
    let (doc_entry, doc_replayed) = ok(mind
        .write_document_with_receipt(&source, None, "doc-parity")
        .await);
    assert!(doc_replayed, "the facade replays the document write");
    assert_entry_parity(&first_doc.entry, &doc_entry);
    let changed_source = SourceDocument {
        entry_id: DOCUMENT.to_owned(),
        bytes: "changed bytes\n".to_owned(),
    };
    let facade_doc_conflict = rejected(
        mind.write_document_with_receipt(&changed_source, None, "doc-parity")
            .await,
    );
    assert_eq!(facade_doc_conflict, doc_conflict);

    let adopt_request: KnowledgeAdoptRequest = serde_json::from_value(json!({
        "source_scope_id": SHARED_SCOPE,
        "source_entry_id": SHARED_ENTRY,
        "source_revision": 1,
        "destination_scope_id": MIND,
        "idempotency_key": "adopt-parity",
    }))
    .expect("the adoption request");
    let facade_adopt = rejected(mind.adopt_with_receipt(&adopt_request).await);
    assert_eq!(facade_adopt, adopt_refusal);

    drop(mind);
    store.close().await;
    let _ = tenant.connection.close().await;
    drop(repos);
    drop(authorities);
}
