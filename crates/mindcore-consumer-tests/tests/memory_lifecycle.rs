//! The external Memory lifecycle proof over the public `mindcore-runtime` API only: one caller's
//! handle stays open across the owner revoking its grant, and the next subject, candidate and
//! record operation on that same handle is refused by live admission. No handle is reopened and
//! no cached row stands in for the adapter's own per-operation grant read.
//!
//! Nothing here constructs an internal DTO or opens a transaction: every request and answer is
//! one of the SPOKE DTOs the runtime re-exports, and the store is an ordinary `MindStore`.

use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    journal_dir, CallerId, Capture, MemoryCandidatesDismissRequest, MemoryCandidatesGetRequest,
    MemoryCandidatesListRequest, MemoryGrantsGrantRequest, MemoryGrantsRevokeRequest,
    MemoryRecordsCreateRequest, MemoryRecordsGetRequest, MemoryRecordsListRequest,
    MemorySubjectsEnsureRequest, MemorySubjectsGetRequest, Mind, MindStore, SpokeRejectCode,
    SpokeResult,
};
use serde_json::json;
use tempfile::TempDir;

const OWNER: &str = "caller_wren";
const MIRA: &str = "caller_mira";
const SUBJECT: &str = "subject_wren";

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{}: {}", reject.code, reject.message),
    }
}

fn refused_code<T>(result: SpokeResult<T>) -> SpokeRejectCode {
    match result {
        SpokeResult::Reject(reject) => reject.code,
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

/// Responses are the runtime's pinned DTOs; only their wire projection is read here.
macro_rules! value_of {
    ($response:expr) => {
        serde_json::to_value($response).expect("response serializes")
    };
}

fn subjects_ensure(space_id: &str) -> MemorySubjectsEnsureRequest {
    serde_json::from_value(json!({ "space_id": space_id, "subject_id": SUBJECT }))
        .expect("an ensure request")
}

fn subjects_get(space_id: &str) -> MemorySubjectsGetRequest {
    serde_json::from_value(json!({ "space_id": space_id, "subject_id": SUBJECT }))
        .expect("a subject read request")
}

fn candidates_list(space_id: &str) -> MemoryCandidatesListRequest {
    serde_json::from_value(json!({ "space_id": space_id, "subject_id": SUBJECT }))
        .expect("a candidate list request")
}

fn candidates_get(space_id: &str, candidate_id: &str) -> MemoryCandidatesGetRequest {
    serde_json::from_value(json!({ "space_id": space_id, "candidate_id": candidate_id }))
        .expect("a candidate read request")
}

fn candidates_dismiss(
    space_id: &str,
    candidate_id: &str,
    expected_revision: u64,
    key: &str,
) -> MemoryCandidatesDismissRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "candidate_id": candidate_id,
        "expected_revision": expected_revision,
        "idempotency_key": key,
    }))
    .expect("a dismissal request")
}

fn record_create(space_id: &str, key: &str, text: &str) -> MemoryRecordsCreateRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT,
        "kind": "fact",
        "content": { "text": text },
        "scope": { "visibility": "shared" },
        "idempotency_key": key,
    }))
    .expect("a record creation request")
}

fn record_get(space_id: &str, record_id: &str) -> MemoryRecordsGetRequest {
    serde_json::from_value(json!({ "space_id": space_id, "record_id": record_id }))
        .expect("a record read request")
}

fn records_list(space_id: &str) -> MemoryRecordsListRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT,
        "selection": { "mode": "subject_all" },
    }))
    .expect("a record list request")
}

fn grant_request(space_id: &str, grantee: &str, key: &str) -> MemoryGrantsGrantRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "principal_id": grantee,
        "capabilities": ["capture", "review", "records_write", "recall"],
        "context_ids": [],
        "shared_access": false,
        "idempotency_key": key,
    }))
    .expect("a grant issuance request")
}

fn grant_revoke(
    space_id: &str,
    grant_id: &str,
    expected_revision: u64,
    key: &str,
) -> MemoryGrantsRevokeRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "grant_id": grant_id,
        "expected_revision": expected_revision,
        "idempotency_key": key,
    }))
    .expect("a grant revocation request")
}

#[tokio::test]
async fn a_revoked_grant_is_refused_by_the_next_operation_on_the_open_handle() {
    let dir = TempDir::new().expect("temporary root");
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
    let space_id = created.id.as_str().to_string();
    let owner = ok(Mind::open(&store, &CallerId::new(OWNER), &created.id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    ok(owner.ensure_subject(&subjects_ensure(&space_id)).await);

    // One pending candidate and one live record exist before the grant is issued.
    let content = json!({ "text": "the north gate opens at dawn" });
    let extensions = json!({
        "mindcore": {
            "source_id": "docs/live-admission",
            "quote_span": { "start": 0, "end": 27 },
        }
    });
    let captured = ok(owner
        .capture(&Capture {
            subject: SUBJECT,
            context: None,
            content: &content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: "cap-live-admission",
            extensions: Some(&extensions),
        })
        .await);
    let captured = value_of!(&captured);
    let candidate_id = captured["result"]["candidate_ids"][0]
        .as_str()
        .expect("a candidate id")
        .to_string();
    let record = value_of!(&ok(owner
        .create_record(&record_create(
            &space_id,
            "rec-live-admission",
            "the gate is open"
        ))
        .await));
    let record_id = record["result"]["record_id"]
        .as_str()
        .expect("a record id")
        .to_string();

    let issued = value_of!(&ok(owner
        .issue_grant(&grant_request(&space_id, MIRA, "g-live-admission"))
        .await));
    let grant_id = issued["result"]["grant_id"]
        .as_str()
        .expect("a grant id")
        .to_string();

    // The granted caller's handle is opened while the grant is live and every operation below
    // uses this same handle, before and after the revocation.
    let mira = ok(Mind::open(&store, &CallerId::new(MIRA), &created.id).await);
    let admitted = value_of!(&ok(mira.get_subject(&subjects_get(&space_id)).await));
    assert_eq!(
        admitted["subject"]["subject_id"], SUBJECT,
        "the live grant admits the caller"
    );
    let records = value_of!(&ok(mira.list_records(&records_list(&space_id)).await));
    assert_eq!(
        records["records"].as_array().expect("a record page").len(),
        1,
        "the granted caller reads the record"
    );
    let candidates = value_of!(&ok(mira.list_candidates(&candidates_list(&space_id)).await));
    assert_eq!(
        candidates["candidates"]
            .as_array()
            .expect("a candidate page")
            .len(),
        1,
        "the granted caller discovers the pending candidate"
    );

    let revoked = value_of!(&ok(owner
        .revoke_grant(&grant_revoke(&space_id, &grant_id, 1, "g-live-revoke"))
        .await));
    assert_eq!(revoked["status"], "committed");
    assert_eq!(revoked["result"]["revoked"], true);

    // No reopen: the next operation on `mira` reads the live grants and is refused.
    assert_eq!(
        refused_code(mira.get_subject(&subjects_get(&space_id)).await),
        SpokeRejectCode::NotAuthorized
    );
    assert_eq!(
        refused_code(mira.list_candidates(&candidates_list(&space_id)).await),
        SpokeRejectCode::NotAuthorized
    );
    assert_eq!(
        refused_code(
            mira.get_candidate(&candidates_get(&space_id, &candidate_id))
                .await
        ),
        SpokeRejectCode::NotAuthorized
    );
    assert_eq!(
        refused_code(
            mira.dismiss_candidate(&candidates_dismiss(
                &space_id,
                &candidate_id,
                1,
                "dis-after-revoke",
            ))
            .await
        ),
        SpokeRejectCode::NotAuthorized
    );
    assert_eq!(
        refused_code(mira.get_record(&record_get(&space_id, &record_id)).await),
        SpokeRejectCode::NotAuthorized
    );
    assert_eq!(
        refused_code(mira.list_records(&records_list(&space_id)).await),
        SpokeRejectCode::NotAuthorized
    );
    assert_eq!(
        refused_code(
            mira.create_record(&record_create(&space_id, "rec-after-revoke", "no"))
                .await
        ),
        SpokeRejectCode::NotAuthorized
    );

    // None of the refused operations wrote anything: the owner still reads the pending
    // candidate and the record at its original revision.
    let pending = value_of!(&ok(owner
        .get_candidate(&candidates_get(&space_id, &candidate_id))
        .await));
    assert_eq!(pending["candidate"]["status"], "pending");
    assert_eq!(pending["candidate"]["revision"], 1);
    let unchanged = value_of!(&ok(owner
        .get_record(&record_get(&space_id, &record_id))
        .await));
    assert_eq!(unchanged["record"]["revision"], 1);
}
