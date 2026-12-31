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
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions as _, Connection as _, SqliteConnection};
use tempfile::TempDir;

/// A test-owned connection on the same file without the migrator, so a test can stage an older
/// schema or doctor the applied set before the client opens the authority.
async fn raw_connection(path: &Path) -> SqliteConnection {
    SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .connect()
        .await
        .expect("open a raw connection on the authority file")
}

/// The tenant authority database path `MindcoreClient::open` resolves under `root`.
fn authority_database(root: &Path) -> std::path::PathBuf {
    root.join("tenants")
        .join("tenant_one")
        .join("authority.sqlite3")
}

/// The embedded migration set as `mindcore-sqlite` applies it, so a staged database carries the
/// same checksums the client compares against.
fn embedded_migrations() -> sqlx::migrate::Migrator {
    sqlx::migrate!("../mindcore-sqlite/migrations")
}

fn options(root: &Path, principal_id: &str) -> OpenClientOptions {
    OpenClientOptions {
        authority_root: root.display().to_string(),
        tenant: "tenant_one".to_owned(),
        principal_id: principal_id.to_owned(),
        journal_dir: None,
        adoption_route: None,
        mode: None,
        settlement_policy: None,
        prompt_extensions: None,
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

#[tokio::test]
async fn opening_an_older_authority_migrates_forward_and_keeps_its_rows() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let database = authority_database(&root);
    std::fs::create_dir_all(database.parent().expect("the tenant directory"))
        .expect("the tenant directory");

    let embedded = embedded_migrations();
    let pending = embedded
        .migrations
        .iter()
        .map(|migration| migration.version)
        .max()
        .expect("the embedded set is not empty");
    let older = sqlx::migrate::Migrator {
        migrations: std::borrow::Cow::Owned(
            embedded
                .migrations
                .iter()
                .filter(|migration| migration.version < pending)
                .cloned()
                .collect(),
        ),
        ..embedded
    };
    let mut connection = raw_connection(&database).await;
    older
        .run(&mut connection)
        .await
        .expect("write the older schema");
    sqlx::query(
        "INSERT INTO memory_spaces \
         (space_id, display_name, authority_host_id, authority_generation, status, revision, \
          created_at) \
         VALUES ('spc_legacy', 'Legacy', 'host-1', 1, 'active', 1, '2026-11-20T09:20:01.123Z')",
    )
    .execute(&mut connection)
    .await
    .expect("seed the older row");
    connection.close().await.expect("close the raw connection");

    // The consumer path opens the older authority and applies the pending migration forward.
    let client = open(&root, "caller_one").await;
    create(&client, "mind_migrated").await;
    MindcoreClient::close(client)
        .await
        .expect("the client closes");

    let mut connection = raw_connection(&database).await;
    let mut expected: Vec<i64> = embedded
        .migrations
        .iter()
        .map(|migration| migration.version)
        .collect();
    expected.sort_unstable();
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut connection)
            .await
            .expect("read the applied set");
    assert_eq!(applied, expected, "the pending migration ran forward");
    let legacy: (Option<String>, String, i64) = sqlx::query_as(
        "SELECT display_name, status, revision FROM memory_spaces WHERE space_id = 'spc_legacy'",
    )
    .fetch_one(&mut connection)
    .await
    .expect("read the seeded row");
    assert_eq!(
        legacy,
        (Some("Legacy".to_owned()), "active".to_owned(), 1,),
        "the older row is preserved across open"
    );
    connection.close().await.expect("close the raw connection");
}

#[tokio::test]
async fn opening_a_newer_authority_schema_is_refused_and_keeps_its_data() {
    const NEWER: i64 = 9_999;
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let database = authority_database(&root);
    std::fs::create_dir_all(database.parent().expect("the tenant directory"))
        .expect("the tenant directory");

    let embedded = embedded_migrations();
    let mut connection = raw_connection(&database).await;
    embedded
        .run(&mut connection)
        .await
        .expect("write the embedded set");
    sqlx::query(
        "INSERT INTO memory_spaces \
         (space_id, display_name, authority_host_id, authority_generation, status, revision, \
          created_at) \
         VALUES ('spc_newer', 'Newer', 'host-1', 1, 'active', 1, '2026-11-20T09:20:01.123Z')",
    )
    .execute(&mut connection)
    .await
    .expect("seed a row");
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (?1, 'written by a newer build', TRUE, X'00', -1)",
    )
    .bind(NEWER)
    .execute(&mut connection)
    .await
    .expect("record the newer migration");
    connection.close().await.expect("close the raw connection");

    let before = std::fs::read(&database).expect("read the authority file");
    let (code, details) = refusal(
        MindcoreClient::open(options(&root, "caller_one"))
            .await
            .expect_err("a newer schema is refused"),
    );
    assert_eq!(code, "INVALID_STATUS");
    assert_eq!(details["kind"], json!("schema_newer"));
    assert_eq!(details["version"], json!(NEWER));
    let applied = details["applied"]
        .as_array()
        .expect("the refusal names the applied set");
    assert!(
        applied
            .iter()
            .any(|version| version.as_i64() == Some(NEWER)),
        "the refusal names the newer version: {details}"
    );
    assert_eq!(
        std::fs::read(&database).expect("read the refused file"),
        before,
        "the refused authority file is byte-identical"
    );

    let mut connection = raw_connection(&database).await;
    let kept: Option<String> =
        sqlx::query_scalar("SELECT display_name FROM memory_spaces WHERE space_id = 'spc_newer'")
            .fetch_optional(&mut connection)
            .await
            .expect("read the seeded row after refusal");
    assert_eq!(
        kept.as_deref(),
        Some("Newer"),
        "the refused open kept the data"
    );
    let versions: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut connection)
            .await
            .expect("read the applied set after refusal");
    assert!(versions.contains(&NEWER), "the newer version row is intact");
    connection.close().await.expect("close the raw connection");
}

/// Every static `from "..."` specifier in a TypeScript source file.
fn import_specifiers(source: &str) -> Vec<String> {
    let mut specifiers = Vec::new();
    let mut rest = source;
    while let Some(index) = rest.find(" from \"") {
        let after = &rest[index + " from \"".len()..];
        let Some(end) = after.find('"') else { break };
        specifiers.push(after[..end].to_owned());
        rest = &after[end + 1..];
    }
    rest = source;
    while let Some(index) = rest.find("import \"") {
        let after = &rest[index + "import \"".len()..];
        let Some(end) = after.find('"') else { break };
        specifiers.push(after[..end].to_owned());
        rest = &after[end + 1..];
    }
    specifiers
}

#[test]
fn the_consumer_fixture_imports_only_mindcore_and_the_nsh_harness() {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/native-shell-consumer");
    for file in ["mindcore.test.tsx", "App.tsx", "baseline.ts"] {
        let source = std::fs::read_to_string(fixture.join(file)).expect("read fixture source");
        let specifiers = import_specifiers(&source);
        for specifier in &specifiers {
            assert!(
                specifier == "mindcore"
                    || specifier == "nsh"
                    || specifier == "nsh/test"
                    || specifier.starts_with("./"),
                "{file} imports {specifier:?}, outside the allowed mindcore/nsh surface"
            );
        }
        assert!(
            specifiers.iter().any(|specifier| specifier == "mindcore"),
            "{file} imports the public mindcore module"
        );
        let lowered = source.to_ascii_lowercase();
        for forbidden in [
            "credential",
            "keychain",
            "socket",
            "websocket",
            "process.env",
            "node:",
            "std::net",
            "tcpstream",
            "unixstream",
        ] {
            assert!(
                !lowered.contains(forbidden),
                "{file} mentions forbidden {forbidden:?}"
            );
        }
    }
    let manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(fixture.join("nsh.json")).expect("read nsh.json"),
    )
    .expect("parse nsh.json");
    let dependencies = manifest["dependencies"]
        .as_object()
        .expect("the fixture declares its nshm dependencies");
    assert_eq!(
        dependencies.keys().map(String::as_str).collect::<Vec<_>>(),
        ["mindcore-nshm"],
        "the fixture depends on no other crate"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn an_escaping_authority_leaf_is_refused_and_the_journal_root_is_not_created() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let tenant = root.join("tenants").join("tenant_one");
    std::fs::create_dir_all(&tenant).expect("the tenant directory");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).expect("the outside directory");
    let target = outside.join("authority.sqlite3");
    std::fs::write(&target, b"another tenant's authority").expect("the outside file");
    std::os::unix::fs::symlink(&target, tenant.join("authority.sqlite3"))
        .expect("the escaping leaf");
    let journal = dir.path().join("host-journal");

    let mut with_journal = options(&root, "caller_one");
    with_journal.journal_dir = Some(journal.display().to_string());
    let (code, details) = refusal(
        MindcoreClient::open(with_journal)
            .await
            .expect_err("an escaping leaf is refused"),
    );
    assert_eq!(code, "INTERNAL_ERROR", "{details}");
    assert_eq!(
        std::fs::read(&target).expect("the target is still readable"),
        b"another tenant's authority",
        "a refused leaf was written through"
    );
    assert!(
        !journal.exists(),
        "a refused open never creates the journal root"
    );

    // A valid root with a configured journal root still opens without creating the journal root.
    let clean = dir.path().join("clean");
    let mut clean_options = options(&clean, "caller_one");
    clean_options.journal_dir = Some(journal.display().to_string());
    let client = Instance::new(
        MindcoreClient::open(clean_options)
            .await
            .expect("a valid authority opens"),
    );
    create(&client, "mind_no_journal").await;
    let handle = handle(&client, "mind_no_journal").await;
    handle.with_mut(|handle| handle.close());
    MindcoreClient::close(client)
        .await
        .expect("the client closes");
    assert!(
        !journal.exists(),
        "the module never creates the host-owned journal root"
    );
}
