//! The external Memory lifecycle proof over the public `mindcore-runtime` API only.
//!
//! One journey drives the whole owner lifecycle and reopens the store between every phase: the
//! subject is ensured, read, fenced and unfenced; a capture's pending candidate is discovered and
//! dismissed; a record is created, corrected, promoted and tombstoned; a grant is issued, read by
//! its grantee and revoked; the space is frozen and thawed. Two further proofs cover what a
//! reopened store must not change: one caller's handle stays open across the owner revoking its
//! grant, and the next subject, candidate and record operation on that same handle is refused by
//! live admission with no reopen and no cached row standing in for the adapter's own per-operation
//! grant read; and a non-admin caller listing grants sees only its own.
//!
//! Nothing here constructs an internal DTO or opens a transaction: every request and answer is
//! one of the SPOKE DTOs the runtime re-exports, and the store is an ordinary `MindStore`.

use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    journal_dir, CallerId, Capture, MemoryCandidatesDismissRequest, MemoryCandidatesGetRequest,
    MemoryCandidatesListRequest, MemoryGrantsGrantRequest, MemoryGrantsListRequest,
    MemoryGrantsRevokeRequest, MemoryRecordsCreateRequest, MemoryRecordsDeleteRequest,
    MemoryRecordsGetRequest, MemoryRecordsListRequest, MemoryRecordsPromoteRequest,
    MemoryRecordsUpdateRequest, MemorySpacesFreezeRequest, MemorySpacesUnfreezeRequest,
    MemorySubjectsEnsureRequest, MemorySubjectsFenceRequest, MemorySubjectsGetRequest, Mind,
    MindStore, SpokeRejectCode, SpokeResult,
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

fn subjects_fence(
    space_id: &str,
    action: &str,
    expected_revision: u64,
    key: &str,
) -> MemorySubjectsFenceRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT,
        "action": action,
        "target": { "type": "subject" },
        "expected_revision": expected_revision,
        "idempotency_key": key,
    }))
    .expect("a fence request")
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

fn records_list_with(space_id: &str, include_tombstoned: bool) -> MemoryRecordsListRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT,
        "selection": { "mode": "subject_all" },
        "include_tombstoned": include_tombstoned,
    }))
    .expect("a record list request")
}

fn record_update(
    space_id: &str,
    record_id: &str,
    expected_revision: u64,
    text: &str,
    key: &str,
) -> MemoryRecordsUpdateRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "record_id": record_id,
        "content": { "text": text },
        "expected_revision": expected_revision,
        "idempotency_key": key,
    }))
    .expect("a record update request")
}

fn record_promote(
    space_id: &str,
    record_id: &str,
    expected_revision: u64,
    context_id: &str,
    key: &str,
) -> MemoryRecordsPromoteRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "record_id": record_id,
        "expected_revision": expected_revision,
        "target_scope": { "visibility": "context", "context_id": context_id },
        "idempotency_key": key,
    }))
    .expect("a record promotion request")
}

fn record_delete(
    space_id: &str,
    record_id: &str,
    expected_revision: u64,
    key: &str,
) -> MemoryRecordsDeleteRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "record_id": record_id,
        "expected_revision": expected_revision,
        "idempotency_key": key,
    }))
    .expect("a record deletion request")
}

fn freeze_request(space_id: &str, expected_revision: u64, key: &str) -> MemorySpacesFreezeRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "expected_revision": expected_revision,
        "idempotency_key": key,
    }))
    .expect("a freeze request")
}

fn unfreeze_request(
    space_id: &str,
    expected_revision: u64,
    key: &str,
) -> MemorySpacesUnfreezeRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "expected_revision": expected_revision,
        "idempotency_key": key,
    }))
    .expect("an unfreeze request")
}

fn grants_list(space_id: &str) -> MemoryGrantsListRequest {
    serde_json::from_value(json!({ "space_id": space_id })).expect("a grant list request")
}

fn grants_list_for(space_id: &str, principal_id: &str) -> MemoryGrantsListRequest {
    serde_json::from_value(json!({ "space_id": space_id, "principal_id": principal_id }))
        .expect("a principal-scoped grant list request")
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
async fn a_non_admin_lists_only_its_own_grants() {
    const NOA: &str = "caller_noa";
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
    let owner = ok(Mind::open(&store, &CallerId::new(OWNER), &created.id).await);

    let mira_grant = value_of!(&ok(owner
        .issue_grant(&grant_request(&space_id, MIRA, "g-list-mira"))
        .await));
    let mira_grant_id = mira_grant["result"]["grant_id"]
        .as_str()
        .expect("a grant id")
        .to_string();
    let noa_grant = value_of!(&ok(owner
        .issue_grant(&grant_request(&space_id, NOA, "g-list-noa"))
        .await));
    let noa_grant_id = noa_grant["result"]["grant_id"]
        .as_str()
        .expect("a grant id")
        .to_string();

    let mira = ok(Mind::open(&store, &CallerId::new(MIRA), &created.id).await);
    let own = value_of!(&ok(mira.list_grants(&grants_list(&space_id)).await));
    let own_rows = own["grants"].as_array().expect("a grant page");
    assert_eq!(own_rows.len(), 1, "a non-admin sees exactly its own grants");
    assert_eq!(own_rows[0]["grant_id"], mira_grant_id.as_str());
    assert_eq!(own_rows[0]["principal_id"], MIRA);
    assert!(
        own_rows
            .iter()
            .all(|grant| grant["grant_id"] != noa_grant_id.as_str()),
        "the other principal's grant is absent from the own view"
    );

    let foreign = value_of!(&ok(mira
        .list_grants(&grants_list_for(&space_id, NOA))
        .await));
    let foreign_rows = foreign["grants"].as_array().expect("a grant page");
    assert_eq!(
        foreign_rows.len(),
        1,
        "a non-admin asking for another principal is narrowed to itself"
    );
    assert_eq!(foreign_rows[0]["grant_id"], mira_grant_id.as_str());
    assert_eq!(foreign_rows[0]["principal_id"], MIRA);
    assert!(
        foreign_rows
            .iter()
            .all(|grant| grant["grant_id"] != noa_grant_id.as_str()),
        "the foreign grant is not disclosed by an explicit request"
    );

    let all = value_of!(&ok(owner
        .list_grants(&grants_list_for(&space_id, NOA))
        .await));
    let all_rows = all["grants"].as_array().expect("a grant page");
    assert_eq!(all_rows.len(), 1, "the admin selection narrows to NOA");
    assert_eq!(all_rows[0]["grant_id"], noa_grant_id.as_str());
    assert_eq!(all_rows[0]["principal_id"], NOA);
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

/// The whole owner lifecycle over the public API, and the store reopened between every phase: a
/// subject is ensured, read, fenced and unfenced; a capture's pending candidate is discovered and
/// dismissed; a record is created, corrected, promoted and tombstoned; grants are issued, listed
/// and revoked; the space is frozen and thawed. Every phase's observations come from a fresh
/// `MindStore` and a fresh handle, so nothing reads a cached row.
#[tokio::test]
async fn the_owner_lifecycle_survives_a_store_reopen() {
    let dir = TempDir::new().expect("temporary root");
    let store_path = dir.path().join("minds.db");
    std::fs::create_dir_all(dir.path().join("journal")).expect("the journal root");
    let space_id = {
        let store = MindStore::open(&store_path)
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
        store.close().await;
        space_id
    };
    let caller = CallerId::new(OWNER);
    let mind_id = mindcore_runtime::MindId::new(space_id.clone());
    // The reopen under test: every phase opens its own store and handle from the same file.
    let reopen = |path: &std::path::Path, caller: &CallerId, mind_id: &mindcore_runtime::MindId| {
        let path = path.to_path_buf();
        let caller = caller.clone();
        let mind_id = mind_id.clone();
        async move {
            let store = MindStore::open(&path)
                .await
                .expect("the authority store reopens");
            let handle = match Mind::open(&store, &caller, &mind_id).await {
                SpokeResult::Ok(handle) => handle.with_journal_publisher(journal_dir(
                    path.parent().expect("a directory").join("journal"),
                )),
                SpokeResult::Reject(reject) => panic!("{}: {}", reject.code, reject.message),
            };
            (store, handle)
        }
    };

    // Phase 1 — subject ensure, read, fence and unfence.
    {
        let (store, handle) = reopen(&store_path, &caller, &mind_id).await;
        let created = value_of!(&ok(handle
            .ensure_subject(&subjects_ensure(&space_id))
            .await));
        assert_eq!(created["result"]["created"], true);
        assert_eq!(created["result"]["status"], "active");
        assert_eq!(created["result"]["revision"], 1);
        let again = value_of!(&ok(handle
            .ensure_subject(&subjects_ensure(&space_id))
            .await));
        assert_eq!(
            again["result"]["created"], false,
            "a repeated ensure preserves the subject"
        );
        assert_eq!(again["result"]["revision"], 1);
        let read = value_of!(&ok(handle.get_subject(&subjects_get(&space_id)).await));
        assert_eq!(read["subject"]["status"], "active");
        let fenced = value_of!(&ok(handle
            .fence_subject(&subjects_fence(&space_id, "fence", 1, "lifecycle-fence"))
            .await));
        assert_eq!(fenced["result"]["status"], "fenced");
        assert_eq!(fenced["result"]["revision"], 2);
        let unfenced = value_of!(&ok(handle
            .fence_subject(&subjects_fence(
                &space_id,
                "unfence",
                2,
                "lifecycle-unfence",
            ))
            .await));
        assert_eq!(unfenced["result"]["status"], "active");
        assert_eq!(unfenced["result"]["revision"], 3);
        store.close().await;
    }

    // Phase 2 — the fenced subject refuses a write, and a reopen keeps the fence.
    {
        let (store, handle) = reopen(&store_path, &caller, &mind_id).await;
        let read = value_of!(&ok(handle.get_subject(&subjects_get(&space_id)).await));
        assert_eq!(
            read["subject"]["revision"], 3,
            "the unfence survived the reopen"
        );
        ok(handle
            .fence_subject(&subjects_fence(&space_id, "fence", 3, "lifecycle-fence-2"))
            .await);
        let content = json!({ "text": "a write under a fenced subject" });
        let extensions = json!({
            "mindcore": {
                "source_id": "docs/lifecycle-fenced",
                "quote_span": { "start": 0, "end": 32 },
            }
        });
        assert_eq!(
            refused_code(
                handle
                    .capture(&Capture {
                        subject: SUBJECT,
                        context: None,
                        content: &content,
                        occurred_at: None,
                        kind_hint: None,
                        idempotency_key: "cap-fenced",
                        extensions: Some(&extensions),
                    })
                    .await
            ),
            SpokeRejectCode::SubjectFenced,
            "a fenced subject refuses the next write on a reopened handle"
        );
        let unfenced = value_of!(&ok(handle
            .fence_subject(&subjects_fence(
                &space_id,
                "unfence",
                4,
                "lifecycle-unfence-2",
            ))
            .await));
        assert_eq!(unfenced["result"]["status"], "active");
        assert_eq!(unfenced["result"]["revision"], 5);
        store.close().await;
    }

    // Phase 3 — a capture's pending candidate is discovered after reopen and dismissed.
    let (candidate_id, record_id) = {
        let (store, handle) = reopen(&store_path, &caller, &mind_id).await;
        let content = json!({ "text": "the north gate opens at dawn" });
        let extensions = json!({
            "mindcore": {
                "source_id": "docs/lifecycle",
                "quote_span": { "start": 0, "end": 27 },
            }
        });
        let captured = value_of!(&ok(handle
            .capture(&Capture {
                subject: SUBJECT,
                context: None,
                content: &content,
                occurred_at: None,
                kind_hint: None,
                idempotency_key: "cap-lifecycle",
                extensions: Some(&extensions),
            })
            .await));
        let candidate_id = captured["result"]["candidate_ids"][0]
            .as_str()
            .expect("a candidate id")
            .to_string();
        let record = value_of!(&ok(handle
            .create_record(&record_create(
                &space_id,
                "rec-lifecycle",
                "the gate is open",
            ))
            .await));
        assert_eq!(record["result"]["revision"], 1);
        let record_id = record["result"]["record_id"]
            .as_str()
            .expect("a record id")
            .to_string();
        store.close().await;
        (candidate_id, record_id)
    };
    {
        let (store, handle) = reopen(&store_path, &caller, &mind_id).await;
        let candidates = value_of!(&ok(handle
            .list_candidates(&candidates_list(&space_id))
            .await));
        let pending = candidates["candidates"]
            .as_array()
            .expect("a candidate page");
        assert_eq!(
            pending.len(),
            1,
            "the pending candidate survived the reopen"
        );
        assert_eq!(pending[0]["candidate_id"], candidate_id.as_str());
        let read = value_of!(&ok(handle
            .get_candidate(&candidates_get(&space_id, &candidate_id))
            .await));
        assert_eq!(read["candidate"]["status"], "pending");
        assert_eq!(read["candidate"]["revision"], 1);
        let dismissed = value_of!(&ok(handle
            .dismiss_candidate(&candidates_dismiss(
                &space_id,
                &candidate_id,
                1,
                "lifecycle-dismiss",
            ))
            .await));
        assert_eq!(dismissed["status"], "committed");
        assert_eq!(dismissed["result"]["outcome"], "dismissed");
        let replayed = value_of!(&ok(handle
            .dismiss_candidate(&candidates_dismiss(
                &space_id,
                &candidate_id,
                1,
                "lifecycle-dismiss",
            ))
            .await));
        assert_eq!(
            replayed["receipt_id"], dismissed["receipt_id"],
            "the same key replays the dismissal"
        );
        assert_eq!(
            refused_code(
                handle
                    .dismiss_candidate(&candidates_dismiss(
                        &space_id,
                        &candidate_id,
                        1,
                        "lifecycle-dismiss-stale",
                    ))
                    .await
            ),
            SpokeRejectCode::CandidateConsumed,
            "a consumed candidate refuses a second dismissal"
        );
        let consumed = value_of!(&ok(handle
            .get_candidate(&candidates_get(&space_id, &candidate_id))
            .await));
        assert_eq!(consumed["candidate"]["status"], "consumed");
        assert_eq!(consumed["candidate"]["revision"], 2);
        let page = value_of!(&ok(handle
            .list_candidates(&candidates_list(&space_id))
            .await));
        let listed = page["candidates"].as_array().expect("a candidate page");
        assert_eq!(
            listed.len(),
            1,
            "the default selection keeps the consumed candidate"
        );
        assert_eq!(listed[0]["candidate_id"], candidate_id.as_str());
        assert_eq!(listed[0]["status"], "consumed");
        assert_eq!(
            listed[0]["revision"], 2,
            "the dismissal bumped the revision once"
        );
        store.close().await;
    }

    // Phase 4 — the record is corrected, promoted and tombstoned, its revision carried by replay.
    {
        let (store, handle) = reopen(&store_path, &caller, &mind_id).await;
        let updated = value_of!(&ok(handle
            .update_record(&record_update(
                &space_id,
                &record_id,
                1,
                "the gate is open until dusk",
                "lifecycle-update",
            ))
            .await));
        assert_eq!(updated["result"]["revision"], 2);
        assert_eq!(
            refused_code(
                handle
                    .update_record(&record_update(
                        &space_id,
                        &record_id,
                        1,
                        "a stale correction",
                        "lifecycle-update-stale",
                    ))
                    .await
            ),
            SpokeRejectCode::RevisionConflict,
            "a stale revision refuses"
        );
        let promoted = value_of!(&ok(handle
            .promote_record(&record_promote(
                &space_id,
                &record_id,
                2,
                "ctx_room",
                "lifecycle-promote",
            ))
            .await));
        assert_eq!(promoted["result"]["revision"], 3);
        assert_eq!(
            promoted["result"]["scope"],
            json!({ "visibility": "context", "context_id": "ctx_room" })
        );
        let listed = value_of!(&ok(handle.list_records(&records_list(&space_id)).await));
        assert_eq!(
            listed["records"].as_array().expect("a record page").len(),
            1,
            "the promoted record is still the subject's"
        );
        let deleted = value_of!(&ok(handle
            .delete_record(&record_delete(&space_id, &record_id, 3, "lifecycle-delete",))
            .await));
        assert_eq!(deleted["result"]["tombstoned"], true);
        let tombstone = value_of!(&ok(handle
            .get_record(&record_get(&space_id, &record_id))
            .await));
        assert_eq!(tombstone["record"]["content"]["text"], "");
        assert!(tombstone["record"]["tombstone"].is_object());
        assert_eq!(tombstone["record"]["revision"], 4);
        let live = value_of!(&ok(handle.list_records(&records_list(&space_id)).await));
        assert_eq!(
            live["records"].as_array().expect("a record page").len(),
            0,
            "a tombstoned record is not a live selection"
        );
        store.close().await;
    }
    {
        let (store, handle) = reopen(&store_path, &caller, &mind_id).await;
        let tombstone = value_of!(&ok(handle
            .get_record(&record_get(&space_id, &record_id))
            .await));
        assert_eq!(
            tombstone["record"]["revision"], 4,
            "the tombstone survived the reopen"
        );
        let with_tombstones = value_of!(&ok(handle
            .list_records(&records_list_with(&space_id, true))
            .await));
        assert_eq!(
            with_tombstones["records"]
                .as_array()
                .expect("a record page")
                .len(),
            1,
            "the administrative selection keeps the tombstone"
        );
        store.close().await;
    }

    // Phase 5 — grants are issued, listed by the grantee, revoked, and the revocation is live.
    let grant_id = {
        let (store, handle) = reopen(&store_path, &caller, &mind_id).await;
        let issued = value_of!(&ok(handle
            .issue_grant(&grant_request(&space_id, MIRA, "lifecycle-grant"))
            .await));
        assert_eq!(issued["result"]["revision"], 1);
        let grant_id = issued["result"]["grant_id"]
            .as_str()
            .expect("a grant id")
            .to_string();
        let all = value_of!(&ok(handle.list_grants(&grants_list(&space_id)).await));
        let ids: Vec<&str> = all["grants"]
            .as_array()
            .expect("a grant page")
            .iter()
            .map(|grant| grant["grant_id"].as_str().expect("a grant id"))
            .collect();
        assert!(
            ids.contains(&grant_id.as_str()),
            "the owner's list names the issued grant"
        );
        store.close().await;
        grant_id
    };
    let (store, owner) = reopen(&store_path, &caller, &mind_id).await;
    let mira = match Mind::open(&store, &CallerId::new(MIRA), &mind_id).await {
        SpokeResult::Ok(handle) => handle,
        SpokeResult::Reject(reject) => panic!("{}: {}", reject.code, reject.message),
    };
    let own = value_of!(&ok(mira.list_grants(&grants_list(&space_id)).await));
    assert_eq!(
        own["grants"].as_array().expect("a grant page").len(),
        1,
        "the grantee reads its own grant after the reopen"
    );
    let revoked = value_of!(&ok(owner
        .revoke_grant(&grant_revoke(&space_id, &grant_id, 1, "lifecycle-revoke"))
        .await));
    assert_eq!(revoked["result"]["revoked"], true);
    // No reopen of the grantee handle: the next operation re-reads the live grants.
    assert_eq!(
        refused_code(mira.get_subject(&subjects_get(&space_id)).await),
        SpokeRejectCode::NotAuthorized,
        "the revocation reached the already-open grantee handle"
    );
    store.close().await;

    // Phase 6 — freeze refuses the next mutation and leaves reads answering; unfreeze resumes.
    {
        let (store, handle) = reopen(&store_path, &caller, &mind_id).await;
        let frozen = value_of!(&ok(handle
            .freeze(&freeze_request(&space_id, 1, "lifecycle-freeze"))
            .await));
        assert_eq!(frozen["result"]["status"], "frozen");
        assert_eq!(frozen["result"]["revision"], 2);
        assert_eq!(
            refused_code(
                handle
                    .create_record(&record_create(&space_id, "rec-frozen", "no"))
                    .await
            ),
            SpokeRejectCode::SpaceFrozen,
            "the freeze refuses the next mutation on the open handle"
        );
        assert_eq!(
            refused_code(handle.ensure_subject(&subjects_ensure(&space_id)).await),
            SpokeRejectCode::SpaceFrozen,
            "the freeze gate covers ensure subject"
        );
        let read = value_of!(&ok(handle.get_subject(&subjects_get(&space_id)).await));
        assert_eq!(
            read["subject"]["status"], "active",
            "a read is not freeze gated"
        );
        store.close().await;
    }
    {
        let (store, handle) = reopen(&store_path, &caller, &mind_id).await;
        let frozen = value_of!(&ok(handle.get_subject(&subjects_get(&space_id)).await));
        assert_eq!(
            frozen["subject"]["status"], "active",
            "the frozen status is the space's, not the subject's"
        );
        let unfrozen = value_of!(&ok(handle
            .unfreeze(&unfreeze_request(&space_id, 2, "lifecycle-unfreeze"))
            .await));
        assert_eq!(unfrozen["result"]["status"], "active");
        assert_eq!(unfrozen["result"]["revision"], 3);
        let created = value_of!(&ok(handle
            .create_record(&record_create(&space_id, "rec-thawed", "after the thaw"))
            .await));
        assert_eq!(
            created["status"], "committed",
            "the reopened handle resumes after the unfreeze"
        );
        store.close().await;
    }
}

/// Without the subject's `admin` grant the three read forms answer differently: a tombstone is
/// hidden from `get_record` as `NotFound`, omitted by a normal list, and refused as
/// `NOT_AUTHORIZED` when a list asks for it explicitly.
#[tokio::test]
async fn a_non_admin_reader_sees_the_tombstone_three_ways() {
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
    let space_id = created.id.as_str().to_string();
    let owner = ok(Mind::open(&store, &CallerId::new(OWNER), &created.id).await)
        .with_journal_publisher(journal_dir(dir.path().join("journal")));
    ok(owner.ensure_subject(&subjects_ensure(&space_id)).await);
    let record_id = value_of!(&ok(owner
        .create_record(&record_create(&space_id, "rec-tombstone-read", "the gate"))
        .await))["result"]["record_id"]
        .as_str()
        .expect("a record id")
        .to_string();

    // A read-only grant, deliberately without `admin`.
    let grant: MemoryGrantsGrantRequest = serde_json::from_value(json!({
        "space_id": space_id,
        "principal_id": MIRA,
        "capabilities": ["records_read"],
        "context_ids": [],
        "shared_access": false,
        "idempotency_key": "grant-mira-read",
    }))
    .expect("a read-only grant request");
    ok(owner.issue_grant(&grant).await);
    let deleted = value_of!(&ok(owner
        .delete_record(&record_delete(&space_id, &record_id, 1, "tombstone-read"))
        .await));
    assert_eq!(deleted["result"]["tombstoned"], true);

    let mira = ok(Mind::open(&store, &CallerId::new(MIRA), &created.id).await);
    assert_eq!(
        refused_code(mira.get_record(&record_get(&space_id, &record_id)).await),
        SpokeRejectCode::NotFound,
        "get_record hides the tombstone as an unknown record"
    );
    let live = value_of!(&ok(mira.list_records(&records_list(&space_id)).await));
    assert_eq!(
        live["records"].as_array().expect("a record page").len(),
        0,
        "a normal list omits the tombstone without refusing"
    );
    assert_eq!(
        refused_code(mira.list_records(&records_list_with(&space_id, true)).await),
        SpokeRejectCode::NotAuthorized,
        "an explicit include_tombstoned list refuses without the admin grant"
    );

    store.close().await;
}
