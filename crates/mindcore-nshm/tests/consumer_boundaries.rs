//! What an ordinary generated-module consumer may and may not cross with the new methods: the
//! legacy import path before a definition exists, the definition's admin and revocation guards, a
//! Mind's own run and items, the identity a start cannot omit, and a call answered twice.
//!
//! Every case composes the real tenant authority under a temporary root and reads the authority's
//! own refusal code. Nothing is mocked and no handle is left open.

use std::path::Path;

use mindcore_nshm::{
    CreateMindOptions, DocumentImportRequest, DocumentImportResult, GrantIssueInput,
    GrantRevokeInput, IngestAnswerInput, IngestStep, IngestStepKind, KnowledgeListPageOptions,
    MindHandle, MindcoreClient, OpenClientOptions, PassageRequest, ProfileInput, RoleReply,
    RoleReplyKind, SourceDocumentInput, SourceIdentityQuery, StartIngestRequest,
};
use nsh_core::JsonValue;
use nsh_core::element::{Instance, JsError};
use serde_json::json;
use tempfile::TempDir;

fn options(root: &Path, principal_id: &str) -> OpenClientOptions {
    OpenClientOptions {
        authority_root: root.display().to_string(),
        tenant: "tenant_one".to_owned(),
        principal_id: principal_id.to_owned(),
        journal_dir: None,
        adoption_route: None,
    }
}

async fn open(root: &Path, principal_id: &str) -> Instance<MindcoreClient> {
    Instance::new(
        MindcoreClient::open(options(root, principal_id))
            .await
            .expect("the client opens"),
    )
}

async fn create(client: &Instance<MindcoreClient>, mind_id: &str) -> String {
    MindcoreClient::create_mind(
        client.clone(),
        Some(CreateMindOptions {
            mind_id: Some(mind_id.to_owned()),
            display_name: Some(format!("{mind_id} display")),
        }),
    )
    .await
    .expect("the Mind is created")
    .id
}

async fn handle(client: &Instance<MindcoreClient>, mind_id: &str) -> Instance<MindHandle> {
    Instance::new(
        MindcoreClient::open_mind(client.clone(), mind_id.to_owned())
            .await
            .expect("the handle opens"),
    )
}

/// The code and details of one structured refusal.
fn refusal(error: JsError) -> (String, JsonValue) {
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
    (code.expect("a refusal code"), details)
}

fn definition(name: &str) -> ProfileInput {
    ProfileInput {
        name: name.to_owned(),
        tags: vec!["科考".to_owned()],
        description: None,
        aliases: Vec::new(),
    }
}

fn source(bytes: &str, path: Option<&str>) -> SourceDocumentInput {
    SourceDocumentInput {
        bytes: bytes.to_owned(),
        path: path.map(str::to_owned),
    }
}

const PLAIN: &str = "# 站务记录\n\n10 月 22 日，白湖科考站在站务会议上记下了松树的结实情况。\n";
const SOURCE_PATH: &str = "notes/station.md";

/// The stable part of one step: its kind and the call ids it names.
fn step_signature(step: &IngestStep) -> (IngestStepKind, Option<String>) {
    (
        step.kind,
        step.request.as_ref().map(|request| request.call_id.clone()),
    )
}

fn start_import(run_id: &str, import: DocumentImportResult) -> StartIngestRequest {
    StartIngestRequest {
        run_id: run_id.to_owned(),
        import: Some(import),
        sources: None,
        source_note: None,
    }
}

#[tokio::test]
async fn an_unprofiled_mind_keeps_the_legacy_path_and_only_start_reserves_profile_absent() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root, "caller_one").await;
    create(&client, "mind_legacy").await;
    let handle = handle(&client, "mind_legacy").await;

    // The path a host already used keeps working before a definition exists: import, identity,
    // the versioned read and one passage cut from the pinned bytes.
    let imported = MindHandle::import_documents(
        handle.clone(),
        DocumentImportRequest {
            batch_id: "batch-legacy".to_owned(),
            documents: vec![source(PLAIN, Some(SOURCE_PATH))],
        },
    )
    .await
    .expect("an import needs no definition");
    let entry_id = imported.documents[0].entry_id.clone();
    let present = MindHandle::source_identities(
        handle.clone(),
        SourceIdentityQuery {
            documents: vec![source(PLAIN, Some(SOURCE_PATH))],
        },
    )
    .await
    .expect("an identity query needs no definition");
    assert!(present[0].present);
    let read = MindHandle::read_source(handle.clone(), entry_id.clone(), None)
        .await
        .expect("a source read needs no definition");
    assert_eq!(read.bytes, PLAIN);
    assert_eq!(read.path.as_deref(), Some(SOURCE_PATH));
    let passage = MindHandle::source_passage(
        handle.clone(),
        PassageRequest {
            entry_id: entry_id.clone(),
            version: 1,
            byte_start: 0,
            byte_end: PLAIN.find('\n').expect("the first line ends") as u64,
        },
    )
    .await
    .expect("a passage needs no definition");
    assert_eq!(passage.text, "# 站务记录");

    // The legacy reads answer their own view: no definition, no run, and the imported entry.
    assert!(
        MindHandle::profile(handle.clone())
            .await
            .expect("the blank handle answers")
            .is_none()
    );
    assert!(
        MindHandle::list_ingest_runs(handle.clone())
            .await
            .expect("the listing answers")
            .is_empty()
    );
    MindHandle::knowledge_get(handle.clone(), entry_id.clone(), None)
        .await
        .expect("the imported entry reads without a definition");

    // A run id this Mind never journaled is the same not-found it always was; a definition is
    // not what these methods ask for.
    for error in [
        MindHandle::ingest_step(handle.clone(), "run-legacy".to_owned())
            .await
            .expect_err("an unseen run has no step"),
        MindHandle::ingest_status(handle.clone(), "run-legacy".to_owned())
            .await
            .expect_err("an unseen run has no status"),
        MindHandle::run_contributions(handle.clone(), "run-legacy".to_owned())
            .await
            .expect_err("an unseen run contributed nothing"),
        MindHandle::ingest_answer(
            handle.clone(),
            IngestAnswerInput {
                run_id: "run-legacy".to_owned(),
                call_id: "call-legacy".to_owned(),
                reply: RoleReply {
                    kind: RoleReplyKind::Failed,
                    value: None,
                    detail: Some("the host did not answer".to_owned()),
                },
            },
        )
        .await
        .expect_err("an unseen run answers no call"),
    ] {
        let (code, details) = refusal(error);
        assert_eq!(code, "NOT_FOUND", "{details}");
    }

    // Only the new contract's entry point asks for the missing definition.
    let (code, details) = refusal(
        MindHandle::start_ingest(handle.clone(), start_import("run-legacy", imported.clone()))
            .await
            .expect_err("a run needs a saved definition"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "PROFILE_ABSENT");

    // The refusal journaled no run and wrote no definition.
    assert!(
        MindHandle::list_ingest_runs(handle.clone())
            .await
            .expect("the listing answers after the refusal")
            .is_empty(),
        "a refused start journals nothing"
    );
    assert!(
        MindHandle::profile(handle.clone())
            .await
            .expect("the blank handle still answers")
            .is_none(),
        "a refused start writes no definition"
    );

    MindcoreClient::close(client)
        .await
        .expect("the client closes");
}

#[tokio::test]
async fn a_definition_needs_a_live_admin_and_a_refused_save_leaves_no_row() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let owner = open(&root, "caller_one").await;
    create(&owner, "mind_adminless").await;
    let owner_handle = handle(&owner, "mind_adminless").await;
    MindHandle::issue_grant(
        owner_handle.clone(),
        GrantIssueInput {
            principal_id: "cell_one".to_owned(),
            capabilities: vec!["knowledge_read".to_owned(), "knowledge_write".to_owned()],
            context_ids: None,
            shared_access: None,
            subject_id: None,
            expires_at: None,
            idempotency_key: "g-adminless".to_owned(),
        },
    )
    .await
    .expect("the owner issues the cell grant");
    MindcoreClient::close(owner)
        .await
        .expect("the owner's client closes");

    // A grantee that can read and write the space, but holds no `admin`, is refused by the
    // authority's own admission before the definition transaction writes a row.
    let cell = open(&root, "cell_one").await;
    let (code, details) = refusal(
        MindcoreClient::save_profile(
            cell.clone(),
            "mind_adminless".to_owned(),
            definition("白湖科考站"),
        )
        .await
        .expect_err("a grantee without admin cannot define the Mind"),
    );
    assert_eq!(code, "NOT_AUTHORIZED", "{details}");
    MindcoreClient::close(cell)
        .await
        .expect("the cell's client closes");

    let owner = open(&root, "caller_one").await;
    let owner_handle = handle(&owner, "mind_adminless").await;
    assert!(
        MindHandle::profile(owner_handle)
            .await
            .expect("the owner reads the unfinished setup")
            .is_none(),
        "the refused save wrote no definition"
    );
    MindcoreClient::close(owner)
        .await
        .expect("the owner's client closes");
}

#[tokio::test]
async fn a_revoked_grant_refuses_the_continuation_and_the_definition() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let owner = open(&root, "caller_one").await;
    create(&owner, "mind_revoked").await;
    let owner_handle = handle(&owner, "mind_revoked").await;
    let issued = MindHandle::issue_grant(
        owner_handle.clone(),
        GrantIssueInput {
            principal_id: "cell_one".to_owned(),
            capabilities: vec!["knowledge_read".to_owned(), "knowledge_write".to_owned()],
            context_ids: None,
            shared_access: None,
            subject_id: None,
            expires_at: None,
            idempotency_key: "g-revoked".to_owned(),
        },
    )
    .await
    .expect("the owner issues the cell grant");
    let cell = Instance::new(
        MindcoreClient::open_mind_as(
            owner.clone(),
            "mind_revoked".to_owned(),
            "cell_one".to_owned(),
        )
        .await
        .expect("the granted cell opens"),
    );
    MindHandle::revoke_grant(
        owner_handle,
        GrantRevokeInput {
            grant_id: issued.grant_id,
            expected_revision: 1,
            idempotency_key: "g-revoked-out".to_owned(),
        },
    )
    .await
    .expect("the owner revokes the grant");

    // The already-open handle is refused by the live grant check, not by a missing definition.
    for error in [
        MindHandle::ingest_step(cell.clone(), "run-revoked".to_owned())
            .await
            .expect_err("a revoked caller gets no step"),
        MindHandle::ingest_answer(
            cell.clone(),
            IngestAnswerInput {
                run_id: "run-revoked".to_owned(),
                call_id: "call-revoked".to_owned(),
                reply: RoleReply {
                    kind: RoleReplyKind::Failed,
                    value: None,
                    detail: Some("the host did not answer".to_owned()),
                },
            },
        )
        .await
        .expect_err("a revoked caller answers no call"),
    ] {
        let (code, details) = refusal(error);
        assert_eq!(code, "NOT_AUTHORIZED", "{details}");
    }
    MindcoreClient::close(owner)
        .await
        .expect("the owner's client closes");

    // A revoked principal has no visible Mind, so the definition write refuses before any row.
    let outsider = open(&root, "cell_one").await;
    let (code, details) = refusal(
        MindcoreClient::save_profile(
            outsider.clone(),
            "mind_revoked".to_owned(),
            definition("白湖科考站"),
        )
        .await
        .expect_err("a revoked principal cannot define the Mind"),
    );
    assert_eq!(code, "NOT_FOUND", "{details}");
    MindcoreClient::close(outsider)
        .await
        .expect("the revoked client closes");

    let owner = open(&root, "caller_one").await;
    let owner_handle = handle(&owner, "mind_revoked").await;
    assert!(
        MindHandle::profile(owner_handle)
            .await
            .expect("the owner reads the unfinished setup")
            .is_none(),
        "the revoked save wrote no definition"
    );
    // A closed client refuses the continuation before the authority is asked.
    MindcoreClient::close(owner)
        .await
        .expect("the owner's client closes");
    let (code, details) = refusal(
        MindHandle::ingest_answer(
            cell,
            IngestAnswerInput {
                run_id: "run-revoked".to_owned(),
                call_id: "call-revoked".to_owned(),
                reply: RoleReply {
                    kind: RoleReplyKind::Failed,
                    value: None,
                    detail: Some("the host did not answer".to_owned()),
                },
            },
        )
        .await
        .expect_err("a closed handle refuses the answer"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "HANDLE_CLOSED");
}

#[tokio::test]
async fn a_started_run_stays_inside_its_mind_and_a_forged_identity_never_restarts_it() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root, "caller_one").await;
    create(&client, "mind_owner").await;
    create(&client, "mind_other").await;
    MindcoreClient::save_profile(
        client.clone(),
        "mind_owner".to_owned(),
        definition("白湖科考站"),
    )
    .await
    .expect("the definition saves");
    let owner = handle(&client, "mind_owner").await;
    let other = handle(&client, "mind_other").await;
    let imported = MindHandle::import_documents(
        owner.clone(),
        DocumentImportRequest {
            batch_id: "batch-owner".to_owned(),
            documents: vec![source(PLAIN, Some(SOURCE_PATH))],
        },
    )
    .await
    .expect("the batch imports");
    let entry_id = imported.documents[0].entry_id.clone();
    let first =
        MindHandle::start_ingest(owner.clone(), start_import("run-owner", imported.clone()))
            .await
            .expect("the run starts");
    assert_eq!(first.kind, IngestStepKind::Needs);
    let first_call = first
        .request
        .as_ref()
        .expect("the start names a call")
        .call_id
        .clone();

    // The public identity is not optional: an emptied request id, digest or both cannot fall
    // back to the ordered-pins branch, cannot replay the journaled run and cannot journal
    // another one. The authority's own code is pinned per forgery.
    let forgeries = [
        (
            String::new(),
            imported.request_digest.clone(),
            "INVALID_INPUT",
            None,
        ),
        (
            imported.request_id.clone(),
            String::new(),
            "IDEMPOTENCY_CONFLICT",
            Some("REQUEST_DIGEST_MISMATCH"),
        ),
        (String::new(), String::new(), "INVALID_INPUT", None),
    ];
    for (index, (request_id, request_digest, expected, reason)) in forgeries.into_iter().enumerate()
    {
        let forged = DocumentImportResult {
            request_id,
            request_digest,
            ..imported.clone()
        };
        // The forged reattempt names the run the honest start journaled.
        let (code, details) = refusal(
            MindHandle::start_ingest(owner.clone(), start_import("run-owner", forged.clone()))
                .await
                .expect_err("an omitted receipt identity is refused"),
        );
        assert_eq!(code, expected, "forged reattempt {index}: {details}");
        if let Some(reason) = reason {
            assert_eq!(details["reason"], reason, "forged reattempt {index}");
        }
        // A fresh run id refuses the same way, so the omission never becomes a new run.
        let (code, details) = refusal(
            MindHandle::start_ingest(
                owner.clone(),
                start_import(&format!("run-forged-{index}"), forged),
            )
            .await
            .expect_err("an omitted identity starts no other run"),
        );
        assert_eq!(code, expected, "forged fresh start {index}: {details}");
    }
    let unchanged = MindHandle::list_ingest_runs(owner.clone())
        .await
        .expect("the listing answers after the forgeries");
    assert_eq!(unchanged.len(), 1, "no forged start journals a run");
    let step = MindHandle::ingest_step(owner.clone(), "run-owner".to_owned())
        .await
        .expect("the journaled run still continues");
    assert_eq!(
        step_signature(&step).1.as_deref(),
        Some(first_call.as_str())
    );

    // The other Mind sees none of the owner's run, items or contributions.
    assert!(
        MindHandle::list_ingest_runs(other.clone())
            .await
            .expect("the other Mind lists its own runs")
            .is_empty()
    );
    for error in [
        MindHandle::ingest_step(other.clone(), "run-owner".to_owned())
            .await
            .expect_err("another Mind has no such step"),
        MindHandle::ingest_status(other.clone(), "run-owner".to_owned())
            .await
            .expect_err("another Mind has no such status"),
        MindHandle::run_contributions(other.clone(), "run-owner".to_owned())
            .await
            .expect_err("another Mind contributed nothing"),
    ] {
        let (code, details) = refusal(error);
        assert_eq!(code, "NOT_FOUND", "{details}");
    }
    // An item is one Mind's own: its knowledge read answers the collection's not-found.
    let (code, details) = refusal(
        MindHandle::knowledge_get(other.clone(), entry_id.clone(), None)
            .await
            .expect_err("another Mind cannot read the item"),
    );
    assert_eq!(code, "KNOWLEDGE_ENTRY_NOT_FOUND", "{details}");
    let page = MindHandle::knowledge_list_page(
        other,
        KnowledgeListPageOptions {
            limit: 512,
            cursor: None,
        },
    )
    .await
    .expect("the other Mind lists its own collection");
    assert!(
        page.entries.iter().all(|entry| entry.entry_id != entry_id),
        "another Mind's listing never carries this item"
    );

    MindcoreClient::close(client)
        .await
        .expect("the client closes");
}

#[tokio::test]
async fn an_answered_call_replays_and_a_divergent_reply_conflicts() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root, "caller_one").await;
    create(&client, "mind_replay").await;
    MindcoreClient::save_profile(
        client.clone(),
        "mind_replay".to_owned(),
        definition("白湖科考站"),
    )
    .await
    .expect("the definition saves");
    let handle = handle(&client, "mind_replay").await;
    let imported = MindHandle::import_documents(
        handle.clone(),
        DocumentImportRequest {
            batch_id: "batch-replay".to_owned(),
            documents: vec![source(PLAIN, Some(SOURCE_PATH))],
        },
    )
    .await
    .expect("the batch imports");
    let entry_id = imported.documents[0].entry_id.clone();
    let step = MindHandle::start_ingest(handle.clone(), start_import("run-replay", imported))
        .await
        .expect("the run starts");
    let request = step.request.expect("the run asks for an access decision");
    assert_eq!(
        request.document_id.as_deref(),
        Some(entry_id.as_str()),
        "the access call names the imported document"
    );

    // `none` carries no quote; the authority accepts it and answers the next step.
    let reply = RoleReply {
        kind: RoleReplyKind::Output,
        value: Some(json!({"access": "none", "anchors": [], "date_quote": null})),
        detail: None,
    };
    let next = MindHandle::ingest_answer(
        handle.clone(),
        IngestAnswerInput {
            run_id: "run-replay".to_owned(),
            call_id: request.call_id.clone(),
            reply: reply.clone(),
        },
    )
    .await
    .expect("the answer checkpoints");

    // The same call and the same reply replay the same next step without a second checkpoint.
    let replayed = MindHandle::ingest_answer(
        handle.clone(),
        IngestAnswerInput {
            run_id: "run-replay".to_owned(),
            call_id: request.call_id.clone(),
            reply,
        },
    )
    .await
    .expect("the same answer replays");
    assert_eq!(step_signature(&next), step_signature(&replayed));

    // A different decision for the same call is the authority's conflict.
    let (code, details) = refusal(
        MindHandle::ingest_answer(
            handle,
            IngestAnswerInput {
                run_id: "run-replay".to_owned(),
                call_id: request.call_id,
                reply: RoleReply {
                    kind: RoleReplyKind::Output,
                    value: Some(json!({
                        "access": "experienced",
                        "anchors": ["白湖科考站"],
                        "date_quote": "10 月 22 日",
                    })),
                    detail: None,
                },
            },
        )
        .await
        .expect_err("another reply for the same call conflicts"),
    );
    assert_eq!(code, "IDEMPOTENCY_CONFLICT", "{details}");

    MindcoreClient::close(client)
        .await
        .expect("the client closes");
}
