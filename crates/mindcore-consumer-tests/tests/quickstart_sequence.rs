//! The guided `docs/quickstart.md` step 9 snippets, assembled in one scope and executed in order.
//!
//! A tutorial's snippets are read as one program: the same `mind`, `created` and `record_id`
//! carry from block to block, and a repeated `use` in that one scope is a compile error. This test
//! is that assembly — one import list, the documented request shapes and order — so a snippet that
//! would not compile or whose order is refused fails here instead of at a reader's keyboard.

use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    journal_dir, CallerId, Capture, MemoryCandidatesDismissRequest, MemoryCandidatesListRequest,
    MemoryRecordsCreateRequest, MemoryRecordsDeleteRequest, MemoryRecordsUpdateRequest,
    MemorySubjectsEnsureRequest, MemorySubjectsFenceRequest, MemorySubjectsGetRequest, Mind,
    MindStore, SpokeRejectCode, SpokeResult,
};
use serde_json::json;
use tempfile::TempDir;

const OWNER: &str = "caller_wren";
const SUBJECT: &str = "subj_wren";

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{}: {}", reject.code, reject.message),
    }
}

macro_rules! value_of {
    ($response:expr) => {
        serde_json::to_value($response).expect("the response serializes")
    };
}

#[tokio::test]
async fn the_documented_step_9_sequence_runs_as_assembled() {
    let dir = TempDir::new().expect("temporary root");
    std::fs::create_dir_all(dir.path().join("journal")).expect("the journal root");
    let store = MindStore::open(&dir.path().join("minds.db"))
        .await
        .expect("the authority store");
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Wren".to_string()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let mind = ok(Mind::open(
        &store,
        &CallerId::new(OWNER),
        &mindcore_runtime::MindId::new(created.id.as_str().to_string()),
    )
    .await)
    .with_journal_publisher(journal_dir(dir.path().join("journal")));

    // Step 3's shape: the subject the rest of the page writes under.
    let subject: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
    }))
    .expect("an ensure request");
    ok(mind.ensure_subject(&subject).await);

    // Step 4's product: a record at revision 1, which is what step 9 corrects and tombstones.
    let record_create: MemoryRecordsCreateRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
        "kind": "fact",
        "content": { "text": "the north gate is shut after dusk" },
        "scope": { "visibility": "shared" },
        "idempotency_key": "quickstart-record",
    }))
    .expect("a record creation request");
    let record = value_of!(&ok(mind.create_record(&record_create).await));
    let record_id = record["result"]["record_id"]
        .as_str()
        .expect("a record id")
        .to_string();

    // Step 8's shape: its own second Mind in a second store, under the `ingest_*` names the page
    // uses. Building it must not disturb the step 2 handle or its bindings, which step 9 resumes.
    let ingest_store_path = dir.path().join("ingest.db");
    let (ingest_created, ingest_store) = {
        let ingest_store = MindStore::open(&ingest_store_path)
            .await
            .expect("the step 8 authority store");
        let ingest_created = ok(minds::create(
            &ingest_store,
            &CreateMind {
                mind_id: None,
                display_name: Some("Wren".to_string()),
                owner: CallerId::new(OWNER),
            },
        )
        .await);
        (ingest_created, ingest_store)
    };
    assert_ne!(
        ingest_created.id.as_str(),
        created.id.as_str(),
        "step 8's Mind is its own; the step 1 id names nothing in its store"
    );
    let ingest_mind = ok(Mind::open(
        &ingest_store,
        &CallerId::new(OWNER),
        &mindcore_runtime::MindId::new(ingest_created.id.as_str().to_string()),
    )
    .await)
    .with_journal_publisher(journal_dir(dir.path().join("journal")));
    // The documented ingest section is create-only: its own subject and record are its own.
    let ingest_subject: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": ingest_created.id.as_str(),
        "subject_id": SUBJECT,
    }))
    .expect("an ensure request");
    ok(ingest_mind.ensure_subject(&ingest_subject).await);
    // Step 1's id is not this store's: the step 2 handle's request naming it refuses.
    let foreign: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": ingest_created.id.as_str(),
        "subject_id": SUBJECT,
    }))
    .expect("an ensure request");
    match mind.ensure_subject(&foreign).await {
        SpokeResult::Reject(reject) => assert_eq!(
            reject.code,
            SpokeRejectCode::InvalidInput,
            "the step 2 handle refuses a space_id naming another Mind: {reject:?}"
        ),
        SpokeResult::Ok(_) => panic!("the step 2 handle accepted step 8's Mind id"),
    }
    ingest_store.close().await;

    // Step 9, first block: capture a pending candidate and dismiss it under its revision. The
    // step 2 `mind`, `created` and `record_id` are still the live bindings.
    let other_text = "the lamp was lit at dusk";
    let other = json!({ "text": other_text });
    let other_anchor = json!({
        "mindcore": { "source_id": "docs/north-lamp", "quote_span": { "start": 0, "end": other_text.len() } },
    });
    let pending = ok(mind
        .capture(&Capture {
            subject: SUBJECT,
            context: None,
            content: &other,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: "cap-north-lamp",
            extensions: Some(&other_anchor),
        })
        .await);
    let other_candidate = value_of!(&pending)["result"]["candidate_ids"][0]
        .as_str()
        .expect("the capture stages one candidate")
        .to_string();
    let dismiss: MemoryCandidatesDismissRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "candidate_id": other_candidate,
        "expected_revision": 1,
        "idempotency_key": "dismiss-north-lamp",
    }))
    .expect("a dismissal request");
    ok(mind.dismiss_candidate(&dismiss).await);

    // The prose's claim about the two listings, checked against the same store.
    let all: MemoryCandidatesListRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
    }))
    .expect("a candidate list request");
    let all = value_of!(&ok(mind.list_candidates(&all).await));
    assert_eq!(
        all["candidates"]
            .as_array()
            .expect("a candidate page")
            .len(),
        1,
        "the default list keeps the consumed candidate"
    );
    assert_eq!(all["candidates"][0]["status"], "consumed");
    let only_pending: MemoryCandidatesListRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
        "status": "pending",
    }))
    .expect("a pending candidate list request");
    let only_pending = value_of!(&ok(mind.list_candidates(&only_pending).await));
    assert_eq!(
        only_pending["candidates"]
            .as_array()
            .expect("a candidate page")
            .len(),
        0,
        "the pending filter hides the consumed candidate"
    );

    // Step 9, second block: fence, then unfence on the revision the fence answered.
    let fence: MemorySubjectsFenceRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
        "action": "fence",
        "target": { "type": "subject" },
        "expected_revision": 1,
        "idempotency_key": "fence-subj-wren",
    }))
    .expect("a fence request");
    let fenced = value_of!(&ok(mind.fence_subject(&fence).await));
    assert_eq!(fenced["result"]["status"], "fenced");
    // The documented `expected_revision: 2` for the unfence is what the fence answered.
    assert_eq!(fenced["result"]["revision"], 2);

    let unfence: MemorySubjectsFenceRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
        "action": "unfence",
        "target": { "type": "subject" },
        "expected_revision": 2,
        "idempotency_key": "unfence-subj-wren",
    }))
    .expect("an unfence request");
    let unfenced = value_of!(&ok(mind.fence_subject(&unfence).await));
    assert_eq!(unfenced["result"]["status"], "active");

    let read: MemorySubjectsGetRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
    }))
    .expect("a subject read request");
    let read = value_of!(&ok(mind.get_subject(&read).await));
    assert_eq!(read["subject"]["status"], "active");

    // Step 9, third block: on the now-active subject the correction and tombstone both run.
    let correct: MemoryRecordsUpdateRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "record_id": record_id,
        "content": { "text": "the north gate was shut before dusk" },
        "expected_revision": 1,
        "idempotency_key": "correct-north-gate",
    }))
    .expect("a correction request");
    let corrected = value_of!(&ok(mind.update_record(&correct).await));
    assert_eq!(corrected["result"]["revision"], 2);

    let tombstone: MemoryRecordsDeleteRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "record_id": record_id,
        "expected_revision": 2,
        "idempotency_key": "delete-north-gate",
    }))
    .expect("a deletion request");
    let tombstone = value_of!(&ok(mind.delete_record(&tombstone).await));
    assert_eq!(tombstone["result"]["tombstoned"], true);

    store.close().await;
}

/// The same correction under the fence the page used to leave standing: the write gate refuses it,
/// which is why the documented sequence needs the unfence block before it.
#[tokio::test]
async fn a_record_correction_under_a_fenced_subject_is_refused() {
    let dir = TempDir::new().expect("temporary root");
    std::fs::create_dir_all(dir.path().join("journal")).expect("the journal root");
    let store = MindStore::open(&dir.path().join("minds.db"))
        .await
        .expect("the authority store");
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Wren".to_string()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let mind = ok(Mind::open(
        &store,
        &CallerId::new(OWNER),
        &mindcore_runtime::MindId::new(created.id.as_str().to_string()),
    )
    .await)
    .with_journal_publisher(journal_dir(dir.path().join("journal")));
    let subject: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
    }))
    .expect("an ensure request");
    ok(mind.ensure_subject(&subject).await);
    let record_create: MemoryRecordsCreateRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
        "kind": "fact",
        "content": { "text": "the north gate is shut after dusk" },
        "scope": { "visibility": "shared" },
        "idempotency_key": "quickstart-record",
    }))
    .expect("a record creation request");
    let record = value_of!(&ok(mind.create_record(&record_create).await));
    let record_id = record["result"]["record_id"]
        .as_str()
        .expect("a record id")
        .to_string();

    let fence: MemorySubjectsFenceRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
        "action": "fence",
        "target": { "type": "subject" },
        "expected_revision": 1,
        "idempotency_key": "fence-subj-wren",
    }))
    .expect("a fence request");
    ok(mind.fence_subject(&fence).await);

    let correct: MemoryRecordsUpdateRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "record_id": record_id,
        "content": { "text": "the north gate was shut before dusk" },
        "expected_revision": 1,
        "idempotency_key": "correct-north-gate",
    }))
    .expect("a correction request");
    match mind.update_record(&correct).await {
        SpokeResult::Reject(reject) => assert_eq!(reject.code, SpokeRejectCode::SubjectFenced),
        SpokeResult::Ok(_) => panic!("a fenced subject must refuse the correction"),
    }

    store.close().await;
}
