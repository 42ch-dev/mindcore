//! Cross-process multi-process RW tests for the `mindcore-nshm` client surface.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use mindcore_nshm::{
    AbsorbWriteRequest, AccessModeKind, AdoptWriteRequest, CaptureWriteRequest, CreateMindOptions,
    DeleteRecordWriteRequest, DocumentWriteRequest, EnsureSubjectInput, GrantIssueInput,
    GrantRevokeInput, KnowledgePutWriteRequest, KnowledgeRevokeWriteRequest,
    KnowledgeSupersedeWriteRequest, MindHandle, MindcoreClient, OpenClientOptions, OpenModeKind,
    ProfileInput, RecallContextInput, RecallInput, RecordsListInput, ReviewWriteRequest,
    StartIngestRequest, UpdateRecordWriteRequest, WriteReceiptState,
};
use nsh_core::JsonValue;
use nsh_core::element::{Instance, JsError};
use serde_json::json;
use tempfile::TempDir;

const TENANT: &str = "tenant_mp";
const OWNER: &str = "owner_mp";
const ROLE_ENV: &str = "MINDCORE_NSHM_MP_ROLE";
const ROOT_ENV: &str = "MINDCORE_NSHM_MP_ROOT";

fn opts_with_journal(
    root: &Path,
    mode: Option<OpenModeKind>,
    journal: Option<&Path>,
) -> OpenClientOptions {
    OpenClientOptions {
        authority_root: root.display().to_string(),
        tenant: TENANT.to_owned(),
        principal_id: OWNER.to_owned(),
        journal_dir: journal.map(|p| p.display().to_string()),
        adoption_route: None,
        mode,
        settlement_policy: None,
        prompt_extensions: None,
    }
}

fn opts(root: &Path, mode: Option<OpenModeKind>) -> OpenClientOptions {
    opts_with_journal(root, mode, None)
}

fn knowledge_entry(entry_id: &str, name: &str) -> JsonValue {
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

fn split_refusal(error: JsError) -> (String, String, JsonValue) {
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
    (code.unwrap_or_default(), fields.message, details)
}

fn assert_reason(error: JsError, expected_code: &str, expected_reason: &str, expected_retry: &str) {
    let (code, message, details) = split_refusal(error);
    assert_eq!(code, expected_code, "message={message}, details={details}");
    assert_eq!(
        details["reason"], expected_reason,
        "message={message}, details={details}"
    );
    assert_eq!(
        details["retry_class"], expected_retry,
        "message={message}, details={details}"
    );
}

#[tokio::test]
async fn missing_read_only_root_refuses_without_writing() {
    let dir = TempDir::new().expect("temp dir");
    let root = dir.path().join("authority");

    let err = MindcoreClient::open(opts(&root, Some(OpenModeKind::ReadOnly)))
        .await
        .expect_err("missing read_only root must be refused");
    assert_reason(err, "INTERNAL_ERROR", "STORE_NOT_INITIALIZED", "terminal");
    assert!(!root.exists(), "read_only open must create nothing");
}

#[tokio::test]
async fn access_mode_refuses_after_close() {
    let dir = TempDir::new().expect("temp dir");
    let root = dir.path().join("authority");
    let client = Instance::new(
        MindcoreClient::open(opts(&root, None))
            .await
            .expect("client opens"),
    );
    assert_eq!(
        client.with(|c| c.access_mode()).expect("accessMode"),
        AccessModeKind::ReadWrite
    );
    MindcoreClient::close(client.clone())
        .await
        .expect("client closes");
    let err = client
        .with(|c| c.access_mode())
        .expect_err("closed client refuses accessMode");
    assert_reason(err, "INVALID_INPUT", "HANDLE_CLOSED", "terminal");
}

#[tokio::test]
async fn cross_process_auto_secondary_reads_refuses_writes_and_promotes_after_writer_exits() {
    if let Ok(role) = std::env::var(ROLE_ENV) {
        let root = std::path::PathBuf::from(std::env::var(ROOT_ENV).expect("root env"));
        run_child(&role, &root).await;
        return;
    }

    let dir = TempDir::new().expect("temp dir");
    let root = dir.path().join("authority");
    let exe = std::env::current_exe().expect("current exe");

    // Spawn writer A.
    let mut writer = Command::new(&exe)
        .arg("--exact")
        .arg("cross_process_auto_secondary_reads_refuses_writes_and_promotes_after_writer_exits")
        .arg("--nocapture")
        .env(ROLE_ENV, "writer")
        .env(ROOT_ENV, &root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn writer");

    let mut writer_stdout = BufReader::new(writer.stdout.take().expect("writer stdout"));
    let mut line = String::new();
    loop {
        line.clear();
        let read = writer_stdout
            .read_line(&mut line)
            .expect("read writer line");
        assert!(read > 0, "writer exited before READY");
        if line.trim() == "WRITER_READY" {
            break;
        }
    }

    // Open B in strict `read_only` mode first: reads succeed, ALL writes refuse (incl. SQLite).
    let ro_client = Instance::new(
        MindcoreClient::open(opts(&root, Some(OpenModeKind::ReadOnly)))
            .await
            .expect("read_only client opens"),
    );
    assert_eq!(
        ro_client.with(|c| c.access_mode()).expect("accessMode"),
        AccessModeKind::ReadOnly
    );
    let minds = MindcoreClient::list_minds(ro_client.clone())
        .await
        .expect("read_only list_minds");
    assert_eq!(minds.len(), 1);
    assert_eq!(minds[0].id, "mind_one");
    let ro_handle = Instance::new(
        MindcoreClient::open_mind(ro_client.clone(), "mind_one".to_owned())
            .await
            .expect("read_only open_mind"),
    );
    let err = MindcoreClient::create_mind(
        ro_client.clone(),
        Some(CreateMindOptions {
            mind_id: Some("mind_ro".to_owned()),
            display_name: None,
        }),
    )
    .await
    .expect_err("read_only create_mind refused");
    assert_reason(err, "INTERNAL_ERROR", "READ_ONLY_SECONDARY", "retryable");
    assert_reason(
        MindHandle::ensure_subject(
            ro_handle.clone(),
            EnsureSubjectInput {
                subject_id: "subj_ro_blocked".to_owned(),
            },
        )
        .await
        .expect_err("read_only ensure_subject refused"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindHandle::capture(
            ro_handle.clone(),
            CaptureWriteRequest {
                idempotency_key: "cap-ro-blocked".to_owned(),
                subject: "subj_ro_blocked".to_owned(),
                text: "must not write".to_owned(),
                context: None,
                kind_hint: None,
                extensions: None,
            },
        )
        .await
        .expect_err("read_only capture refused"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindHandle::review(
            ro_handle.clone(),
            ReviewWriteRequest {
                idempotency_key: "rev-ro-blocked".to_owned(),
                candidate_id: "cand_ro".to_owned(),
                decision: json!({ "action": "promote" }),
            },
        )
        .await
        .expect_err("read_only review refused"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindHandle::update_record(
            ro_handle.clone(),
            UpdateRecordWriteRequest {
                idempotency_key: "upd-ro-blocked".to_owned(),
                record_id: "rec_ro_blocked".to_owned(),
                expected_revision: 1,
                content: json!({ "text": "must not write" }),
            },
        )
        .await
        .expect_err("read_only updateRecord refused"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindHandle::delete_record(
            ro_handle.clone(),
            DeleteRecordWriteRequest {
                idempotency_key: "del-ro-blocked".to_owned(),
                record_id: "rec_ro_blocked".to_owned(),
                expected_revision: 1,
                reason: None,
            },
        )
        .await
        .expect_err("read_only deleteRecord refused"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindHandle::supersede_knowledge(
            ro_handle.clone(),
            KnowledgeSupersedeWriteRequest {
                idempotency_key: "sup-ro-blocked".to_owned(),
                entry_id: "note.from_writer".to_owned(),
                expected_base_revision: 1,
                superseding_entry_id: "note.next".to_owned(),
            },
        )
        .await
        .expect_err("read_only supersedeKnowledge refused"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindHandle::revoke_knowledge(
            ro_handle.clone(),
            KnowledgeRevokeWriteRequest {
                idempotency_key: "rvk-ro-blocked".to_owned(),
                entry_id: "note.from_writer".to_owned(),
                expected_base_revision: None,
            },
        )
        .await
        .expect_err("read_only revokeKnowledge refused"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    MindcoreClient::close(ro_client)
        .await
        .expect("read_only client closes");

    // A competing `read_write` open is refused with STORE_WRITER_LOCKED.
    let err = MindcoreClient::open(opts(&root, Some(OpenModeKind::ReadWrite)))
        .await
        .expect_err("second read_write open refused");
    assert_reason(err, "INTERNAL_ERROR", "STORE_WRITER_LOCKED", "retryable");

    // Now open B with `mode: "auto"` while A is still alive -> `shared_sqlite`.
    let journal = dir.path().join("journal");
    std::fs::create_dir_all(&journal).expect("create journal dir");
    let secondary = Instance::new(
        MindcoreClient::open(opts_with_journal(
            &root,
            Some(OpenModeKind::Auto),
            Some(&journal),
        ))
        .await
        .expect("auto secondary opens"),
    );
    assert_eq!(
        secondary.with(|c| c.access_mode()).expect("accessMode"),
        AccessModeKind::SharedSqlite
    );

    // Secondary reads A's committed Mind and Knowledge entry.
    let minds = MindcoreClient::list_minds(secondary.clone())
        .await
        .expect("secondary list_minds");
    assert_eq!(minds.len(), 1);
    assert_eq!(minds[0].id, "mind_one");
    let handle = Instance::new(
        MindcoreClient::open_mind(secondary.clone(), "mind_one".to_owned())
            .await
            .expect("secondary open_mind"),
    );
    let entry = MindHandle::knowledge_get(handle.clone(), "note.from_writer".to_owned(), None)
        .await
        .expect("secondary knowledge_get");
    assert_eq!(entry.entry_id, "note.from_writer");

    // Single-tx pure SQLite atomic writes SUCCEED under `shared_sqlite` while A owns RW.
    let subject = MindHandle::ensure_subject(
        handle.clone(),
        EnsureSubjectInput {
            subject_id: "subj_shared".to_owned(),
        },
    )
    .await
    .expect("ensure_subject succeeds under shared_sqlite");
    assert_eq!(subject.subject_id, "subj_shared");
    assert!(subject.created);

    let text = "Shared sqlite capture with extensions.";
    let custom_ext = json!({
        "viewer": { "pinned": true, "color": "amber" },
        "mindcore": {
            "source_id": "docs/cap-shared-1",
            "quote_span": { "start": 0, "end": text.len() },
            "tag": "shared-capture"
        }
    });
    let captured = MindHandle::capture(
        handle.clone(),
        CaptureWriteRequest {
            idempotency_key: "cap-shared-1".to_owned(),
            subject: "subj_shared".to_owned(),
            text: text.to_owned(),
            context: None,
            kind_hint: Some("fact".to_owned()),
            extensions: Some(custom_ext.clone()),
        },
    )
    .await
    .expect("capture succeeds under shared_sqlite");
    assert_eq!(captured.candidate_ids.len(), 1);
    assert!(!captured.receipt.replayed);
    let captured_candidate = captured.candidate_ids[0].clone();

    let granted = MindHandle::issue_grant(
        handle.clone(),
        GrantIssueInput {
            principal_id: "viewer_peer".to_owned(),
            capabilities: vec!["memory.read".to_owned()],
            context_ids: None,
            shared_access: None,
            subject_id: Some("subj_shared".to_owned()),
            expires_at: None,
            idempotency_key: "grant-shared-1".to_owned(),
        },
    )
    .await
    .expect("issue_grant succeeds under shared_sqlite");
    let revoked = MindHandle::revoke_grant(
        handle.clone(),
        GrantRevokeInput {
            grant_id: granted.grant_id,
            expected_revision: granted.revision,
            idempotency_key: "revoke-shared-1".to_owned(),
        },
    )
    .await
    .expect("revoke_grant succeeds under shared_sqlite");
    assert!(revoked.revoked);

    // Every bare-Git, 2-phase projection, or multi-step ingest write still refuses
    // READ_ONLY_SECONDARY before touching SQLite or Git.
    assert_reason(
        MindcoreClient::create_mind(
            secondary.clone(),
            Some(CreateMindOptions {
                mind_id: Some("mind_blocked".to_owned()),
                display_name: None,
            }),
        )
        .await
        .expect_err("create_mind refused"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindcoreClient::save_profile(
            secondary.clone(),
            "mind_one".to_owned(),
            ProfileInput {
                name: "Blocked".to_owned(),
                tags: vec![],
                description: None,
                aliases: vec![],
            },
        )
        .await
        .expect_err("save_profile refused"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindHandle::knowledge_put(
            handle.clone(),
            KnowledgePutWriteRequest {
                idempotency_key: "put-blocked".to_owned(),
                entry: knowledge_entry("note.blocked", "Blocked"),
                expected_base_revision: None,
            },
        )
        .await
        .expect_err("knowledge_put refused"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindHandle::supersede_knowledge(
            handle.clone(),
            KnowledgeSupersedeWriteRequest {
                idempotency_key: "sup-blocked".to_owned(),
                entry_id: "note.from_writer".to_owned(),
                expected_base_revision: 1,
                superseding_entry_id: "note.blocked".to_owned(),
            },
        )
        .await
        .expect_err("supersede_knowledge refused under shared_sqlite"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindHandle::revoke_knowledge(
            handle.clone(),
            KnowledgeRevokeWriteRequest {
                idempotency_key: "rvk-blocked".to_owned(),
                entry_id: "note.from_writer".to_owned(),
                expected_base_revision: None,
            },
        )
        .await
        .expect_err("revoke_knowledge refused under shared_sqlite"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindHandle::review(
            handle.clone(),
            ReviewWriteRequest {
                idempotency_key: "rev-blocked".to_owned(),
                candidate_id: captured_candidate.clone(),
                decision: json!({ "action": "promote" }),
            },
        )
        .await
        .expect_err("review refused under shared_sqlite"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindHandle::update_record(
            handle.clone(),
            UpdateRecordWriteRequest {
                idempotency_key: "upd-blocked".to_owned(),
                record_id: "rec_blocked".to_owned(),
                expected_revision: 1,
                content: json!({ "text": "must not write" }),
            },
        )
        .await
        .expect_err("update_record refused under journal-bound shared_sqlite"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindHandle::delete_record(
            handle.clone(),
            DeleteRecordWriteRequest {
                idempotency_key: "del-blocked".to_owned(),
                record_id: "rec_blocked".to_owned(),
                expected_revision: 1,
                reason: None,
            },
        )
        .await
        .expect_err("delete_record refused under journal-bound shared_sqlite"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindHandle::adopt(
            handle.clone(),
            AdoptWriteRequest {
                idempotency_key: "adopt-blocked".to_owned(),
                source_scope_id: "shared".to_owned(),
                source_entry_id: "note.src".to_owned(),
                source_revision: 1,
                destination_entry_id: None,
            },
        )
        .await
        .expect_err("adopt refused under shared_sqlite"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindHandle::absorb(
            handle.clone(),
            AbsorbWriteRequest {
                idempotency_key: "absorb-blocked".to_owned(),
                subject: "subj_shared".to_owned(),
                text: "blocked absorb".to_owned(),
                context: None,
                kind_hint: None,
                extensions: None,
            },
        )
        .await
        .expect_err("absorb refused under shared_sqlite"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindHandle::start_ingest(
            handle.clone(),
            StartIngestRequest {
                run_id: "ingest-blocked".to_owned(),
                sources: None,
                import: None,
                source_note: None,
            },
        )
        .await
        .expect_err("start_ingest refused under shared_sqlite"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindHandle::ingest_step(handle.clone(), "run-ro-1".to_owned())
            .await
            .expect_err("ingest_step refused"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );

    // Promotion refuses while A holds the writer lock, keeping B usable in `shared_sqlite` mode.
    assert_reason(
        MindcoreClient::try_promote_writer(secondary.clone())
            .await
            .expect_err("promote refused while writer alive"),
        "INTERNAL_ERROR",
        "STORE_WRITER_LOCKED",
        "retryable",
    );
    assert_eq!(
        secondary
            .with(|c| c.access_mode())
            .expect("still shared_sqlite"),
        AccessModeKind::SharedSqlite
    );

    // Ask writer A to close and exit.
    {
        let mut stdin = writer.stdin.take().expect("writer stdin");
        writeln!(stdin, "EXIT").expect("send EXIT");
        stdin.flush().expect("flush EXIT");
    }
    let status = writer.wait().expect("wait writer");
    assert!(status.success(), "writer exited with {status}");

    // Now B promotes in place to read_write and writes through both client and existing handle.
    let promoted = MindcoreClient::try_promote_writer(secondary.clone())
        .await
        .expect("promote succeeds after writer exits");
    assert_eq!(promoted, AccessModeKind::ReadWrite);
    assert_eq!(
        secondary.with(|c| c.access_mode()).expect("now read_write"),
        AccessModeKind::ReadWrite
    );
    // Calling promote again when already RW is a no-op returning "read_write".
    assert_eq!(
        MindcoreClient::try_promote_writer(secondary.clone())
            .await
            .expect("re-promote idempotent"),
        AccessModeKind::ReadWrite
    );

    // Promote the candidate captured under `shared_sqlite` and verify custom `extensions`
    // round-trip verbatim through `recordsList`, `recall`, and `recallContext`.
    let reviewed = MindHandle::review(
        handle.clone(),
        ReviewWriteRequest {
            idempotency_key: "rev-after-promote".to_owned(),
            candidate_id: captured_candidate,
            decision: json!({ "action": "promote" }),
        },
    )
    .await
    .expect("review succeeds after promote");
    assert_eq!(reviewed.outcome, "promoted");

    let listed = MindHandle::records_list(
        handle.clone(),
        RecordsListInput {
            subject_id: Some("subj_shared".to_owned()),
            profile_subject: None,
            scope: None,
            include_tombstoned: None,
            limit: None,
            cursor: None,
        },
    )
    .await
    .expect("records_list succeeds");
    assert_eq!(listed.records.len(), 1);
    assert_eq!(listed.records[0].extensions, custom_ext);

    let recalled = MindHandle::recall(
        handle.clone(),
        RecallInput {
            subject: "subj_shared".to_owned(),
            selection: json!({"mode": "subject_all"}),
            max_items: 10,
            max_bytes: None,
            query: None,
            cursor: None,
        },
    )
    .await
    .expect("recall succeeds");
    assert_eq!(recalled.records.len(), 1);
    assert_eq!(recalled.records[0].extensions, custom_ext);

    let packed = MindHandle::recall_context(
        handle.clone(),
        RecallContextInput {
            recall: RecallInput {
                subject: "subj_shared".to_owned(),
                selection: json!({"mode": "subject_all"}),
                max_items: 10,
                max_bytes: None,
                query: None,
                cursor: None,
            },
            max_tokens: 8192,
            knowledge: None,
            knowledge_reserve: None,
        },
    )
    .await
    .expect("recall_context succeeds");
    assert_eq!(packed.records.len(), 1);
    assert_eq!(packed.records[0].extensions, custom_ext);

    let created = MindcoreClient::create_mind(
        secondary.clone(),
        Some(CreateMindOptions {
            mind_id: Some("mind_after_promote".to_owned()),
            display_name: None,
        }),
    )
    .await
    .expect("create_mind succeeds after promote");
    assert_eq!(created.id, "mind_after_promote");

    let put = MindHandle::knowledge_put(
        handle.clone(),
        KnowledgePutWriteRequest {
            idempotency_key: "put-after-promote".to_owned(),
            entry: knowledge_entry("note.from_promoted", "Promoted"),
            expected_base_revision: None,
        },
    )
    .await
    .expect("knowledge_put succeeds on existing handle after promote");
    assert_eq!(put.entry.entry_id, "note.from_promoted");

    MindcoreClient::close(secondary)
        .await
        .expect("secondary closes cleanly");
}

async fn run_child(role: &str, root: &Path) {
    assert_eq!(role, "writer");
    let client = Instance::new(
        MindcoreClient::open(opts(root, None))
            .await
            .expect("writer opens"),
    );
    assert_eq!(
        client.with(|c| c.access_mode()).expect("writer accessMode"),
        AccessModeKind::ReadWrite
    );
    MindcoreClient::create_mind(
        client.clone(),
        Some(CreateMindOptions {
            mind_id: Some("mind_one".to_owned()),
            display_name: Some("Mind One".to_owned()),
        }),
    )
    .await
    .expect("writer creates mind_one");
    let handle = Instance::new(
        MindcoreClient::open_mind(client.clone(), "mind_one".to_owned())
            .await
            .expect("writer opens mind_one"),
    );
    MindHandle::knowledge_put(
        handle,
        KnowledgePutWriteRequest {
            idempotency_key: "writer-put-1".to_owned(),
            entry: knowledge_entry("note.from_writer", "Writer"),
            expected_base_revision: None,
        },
    )
    .await
    .expect("writer puts knowledge entry");

    println!("WRITER_READY");
    std::io::stdout().flush().expect("flush WRITER_READY");

    let mut line = String::new();
    std::io::stdin().read_line(&mut line).expect("read command");
    assert_eq!(line.trim(), "EXIT");

    MindcoreClient::close(client)
        .await
        .expect("writer closes cleanly");
}

#[cfg(unix)]
#[tokio::test]
async fn symlink_tenants_dir_refused_in_read_only_and_auto() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new().expect("temp dir");
    let root = dir.path().join("authority");
    std::fs::create_dir_all(&root).expect("create root");
    let missing_target = dir.path().join("never-create");
    symlink(&missing_target, root.join("tenants")).expect("create broken symlink");

    for mode in [OpenModeKind::ReadOnly, OpenModeKind::Auto] {
        let err = MindcoreClient::open(opts(&root, Some(mode)))
            .await
            .expect_err("broken tenants symlink must refuse");
        let (code, _, _) = split_refusal(err);
        assert_eq!(code, "INTERNAL_ERROR");
        assert!(
            !missing_target.exists(),
            "mode={mode:?} must not create target of broken symlink"
        );
    }
}

#[tokio::test]
async fn partial_failure_try_promote_writer_retries_instead_of_short_circuiting() {
    if let Some("writer") = std::env::var("MINDCORE_NSHM_PARTIAL_ROLE").ok().as_deref() {
        let root = std::path::PathBuf::from(std::env::var(ROOT_ENV).expect("root env"));
        let client = Instance::new(
            MindcoreClient::open(opts(&root, None))
                .await
                .expect("writer opens"),
        );
        MindcoreClient::create_mind(
            client.clone(),
            Some(CreateMindOptions {
                mind_id: Some("mind_partial".to_owned()),
                display_name: Some("Partial".to_owned()),
            }),
        )
        .await
        .expect("create mind_partial");
        println!("WRITER_READY");
        std::io::stdout().flush().expect("flush");
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).expect("read");
        MindcoreClient::close(client).await.expect("writer closes");
        return;
    }

    let dir = TempDir::new().expect("temp dir");
    let root = dir.path().join("authority");
    let exe = std::env::current_exe().expect("current exe");
    let mut writer = Command::new(&exe)
        .arg("--exact")
        .arg("partial_failure_try_promote_writer_retries_instead_of_short_circuiting")
        .arg("--nocapture")
        .env("MINDCORE_NSHM_PARTIAL_ROLE", "writer")
        .env(ROOT_ENV, &root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn writer");
    let mut stdout = BufReader::new(writer.stdout.take().expect("stdout"));
    let mut line = String::new();
    while stdout.read_line(&mut line).expect("read") > 0 {
        if line.trim() == "WRITER_READY" {
            break;
        }
        line.clear();
    }

    let secondary = Instance::new(
        MindcoreClient::open(opts(&root, Some(OpenModeKind::Auto)))
            .await
            .expect("secondary opens shared_sqlite"),
    );
    assert_eq!(
        secondary.with(|c| c.access_mode()).expect("accessMode"),
        AccessModeKind::SharedSqlite
    );
    let handle = Instance::new(
        MindcoreClient::open_mind(secondary.clone(), "mind_partial".to_owned())
            .await
            .expect("open mind_partial"),
    );

    // Let writer exit, then temporarily replace knowledge.git with a regular file so SQLite
    // promotes while Git store open fails.
    {
        let mut stdin = writer.stdin.take().expect("stdin");
        writeln!(stdin, "EXIT").expect("send EXIT");
        stdin.flush().expect("flush");
    }
    assert!(writer.wait().expect("wait writer").success());

    let repo = root.join("tenants").join(TENANT).join("knowledge.git");
    let saved_repo = root
        .join("tenants")
        .join(TENANT)
        .join("knowledge.git.saved");
    std::fs::rename(&repo, &saved_repo).expect("move knowledge.git aside");
    std::fs::write(&repo, b"blocker").expect("write blocker file");

    let err = MindcoreClient::try_promote_writer(secondary.clone())
        .await
        .expect_err("first tryPromoteWriter must fail on blocked knowledge.git");
    assert_eq!(split_refusal(err).0, "INTERNAL_ERROR");
    // I-000495: even though SQLite holds the writer lock, bare-Git / activation has not completed
    // (`writer_ready == false`), so `access_mode()` must NOT falsely report `read_write`.
    assert_eq!(
        secondary
            .with(|c| c.access_mode())
            .expect("half-promoted accessMode"),
        AccessModeKind::SharedSqlite
    );

    // While half-promoted (SQLite ReadWrite, writer_ready == false), mutations must still refuse
    // READ_ONLY_SECONDARY (retryable) on both the client and already-open handles.
    let err = MindcoreClient::create_mind(
        secondary.clone(),
        Some(CreateMindOptions {
            mind_id: Some("mind_half_promoted".to_owned()),
            display_name: Some("Half".to_owned()),
        }),
    )
    .await
    .expect_err("createMind must refuse while half-promoted");
    assert_reason(err, "INTERNAL_ERROR", "READ_ONLY_SECONDARY", "retryable");

    let err = MindHandle::write_document(
        handle.clone(),
        DocumentWriteRequest {
            idempotency_key: "doc-while-half-promoted".to_owned(),
            entry_id: "spec.half".to_owned(),
            bytes: "# Half\n\nShould not write yet.\n".to_owned(),
            expected_base_revision: None,
        },
    )
    .await
    .expect_err("writeDocument must refuse while half-promoted");
    assert_reason(err, "INTERNAL_ERROR", "READ_ONLY_SECONDARY", "retryable");

    // Restore real knowledge.git and retry: tryPromoteWriter must NOT short-circuit!
    std::fs::remove_file(&repo).expect("remove blocker");
    std::fs::rename(&saved_repo, &repo).expect("restore knowledge.git");

    let promoted = MindcoreClient::try_promote_writer(secondary.clone())
        .await
        .expect("second tryPromoteWriter completes promotion");
    assert_eq!(promoted, AccessModeKind::ReadWrite);

    let written = MindHandle::write_document(
        handle,
        DocumentWriteRequest {
            idempotency_key: "doc-after-partial-retry".to_owned(),
            entry_id: "spec.retry".to_owned(),
            bytes: "# Retry\n\nPromoted after partial failure.\n".to_owned(),
            expected_base_revision: None,
        },
    )
    .await
    .expect("writeDocument succeeds after retried promotion");
    assert_eq!(written.entry.entry_id, "spec.retry");

    MindcoreClient::close(secondary)
        .await
        .expect("secondary closes cleanly");
}

#[tokio::test]
async fn shared_sqlite_without_journal_allows_grant_gated_review() {
    if let Some("writer") = std::env::var("MINDCORE_NSHM_OPT2A_ROLE").ok().as_deref() {
        let root = std::path::PathBuf::from(std::env::var(ROOT_ENV).expect("root env"));
        let client = Instance::new(
            MindcoreClient::open(opts(&root, None))
                .await
                .expect("writer opens"),
        );
        MindcoreClient::create_mind(
            client.clone(),
            Some(CreateMindOptions {
                mind_id: Some("mind_opt2a".to_owned()),
                display_name: Some("Option 2a".to_owned()),
            }),
        )
        .await
        .expect("writer creates mind_opt2a");
        let handle = Instance::new(
            MindcoreClient::open_mind(client.clone(), "mind_opt2a".to_owned())
                .await
                .expect("writer opens mind_opt2a"),
        );
        MindHandle::ensure_subject(
            handle.clone(),
            EnsureSubjectInput {
                subject_id: "subj_opt2a".to_owned(),
            },
        )
        .await
        .expect("writer ensures subject");
        MindHandle::issue_grant(
            handle.clone(),
            GrantIssueInput {
                principal_id: "cell_no_review".to_owned(),
                capabilities: vec!["capture".to_owned()],
                context_ids: None,
                shared_access: Some(true),
                subject_id: Some("subj_opt2a".to_owned()),
                expires_at: None,
                idempotency_key: "grant-cell-no-review".to_owned(),
            },
        )
        .await
        .expect("writer grants capture-only cell");
        MindHandle::issue_grant(
            handle,
            GrantIssueInput {
                principal_id: "cell_reviewer".to_owned(),
                capabilities: vec!["review".to_owned(), "records_write".to_owned()],
                context_ids: None,
                shared_access: Some(true),
                subject_id: Some("subj_opt2a".to_owned()),
                expires_at: None,
                idempotency_key: "grant-cell-reviewer".to_owned(),
            },
        )
        .await
        .expect("writer grants reviewer cell");
        println!("WRITER_READY");
        std::io::stdout().flush().expect("flush WRITER_READY");
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).expect("read command");
        MindcoreClient::close(client).await.expect("writer closes");
        return;
    }

    let dir = TempDir::new().expect("temp dir");
    let root = dir.path().join("authority");
    let exe = std::env::current_exe().expect("current exe");
    let mut writer = Command::new(&exe)
        .arg("--exact")
        .arg("shared_sqlite_without_journal_allows_grant_gated_review")
        .arg("--nocapture")
        .env("MINDCORE_NSHM_OPT2A_ROLE", "writer")
        .env(ROOT_ENV, &root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn writer");

    let mut stdout = BufReader::new(writer.stdout.take().expect("writer stdout"));
    let mut line = String::new();
    while stdout.read_line(&mut line).expect("read") > 0 {
        if line.trim() == "WRITER_READY" {
            break;
        }
        line.clear();
    }

    // Open secondary in `auto` mode WITHOUT `journalDir` -> `shared_sqlite`.
    let secondary = Instance::new(
        MindcoreClient::open(opts(&root, Some(OpenModeKind::Auto)))
            .await
            .expect("secondary opens shared_sqlite without journalDir"),
    );
    assert_eq!(
        secondary.with(|c| c.access_mode()).expect("accessMode"),
        AccessModeKind::SharedSqlite
    );
    let owner_handle = Instance::new(
        MindcoreClient::open_mind(secondary.clone(), "mind_opt2a".to_owned())
            .await
            .expect("owner opens mind_opt2a"),
    );
    let text = "Option 2a pure sqlite review";
    let captured = MindHandle::capture(
        owner_handle.clone(),
        CaptureWriteRequest {
            idempotency_key: "cap-opt2a-1".to_owned(),
            subject: "subj_opt2a".to_owned(),
            text: text.to_owned(),
            context: None,
            kind_hint: Some("fact".to_owned()),
            extensions: Some(json!({
                "mindcore": {
                    "source_id": "docs/cap-opt2a-1",
                    "quote_span": { "start": 0, "end": text.len() },
                }
            })),
        },
    )
    .await
    .expect("capture succeeds in shared_sqlite");
    let candidate_id = captured.candidate_ids[0].clone();

    // Cell without live `review` grant is concealed as NOT_FOUND.
    let cell_handle = Instance::new(
        MindcoreClient::open_mind_as(
            secondary.clone(),
            "mind_opt2a".to_owned(),
            "cell_no_review".to_owned(),
        )
        .await
        .expect("capture-only cell opens"),
    );
    let (code, _, _) = split_refusal(
        MindHandle::review(
            cell_handle,
            ReviewWriteRequest {
                idempotency_key: "rev-opt2a-no-grant".to_owned(),
                candidate_id: candidate_id.clone(),
                decision: json!({ "action": "promote" }),
            },
        )
        .await
        .expect_err("cell without review grant must be concealed"),
    );
    assert_eq!(code, "NOT_FOUND");

    // Dedicated reviewer whose grant is revoked refuses NOT_AUTHORIZED on the already-open handle.
    let reviewer_handle = Instance::new(
        MindcoreClient::open_mind_as(
            secondary.clone(),
            "mind_opt2a".to_owned(),
            "cell_reviewer".to_owned(),
        )
        .await
        .expect("reviewer cell opens"),
    );
    let grants = MindHandle::list_grants(owner_handle.clone(), None)
        .await
        .expect("owner lists grants");
    let reviewer_grant = grants
        .grants
        .iter()
        .find(|g| g.principal_id == "cell_reviewer")
        .expect("reviewer grant present");
    MindHandle::revoke_grant(
        owner_handle.clone(),
        GrantRevokeInput {
            grant_id: reviewer_grant.grant_id.clone(),
            expected_revision: reviewer_grant.revision,
            idempotency_key: "rvk-cell-reviewer".to_owned(),
        },
    )
    .await
    .expect("reviewer grant revokes in shared_sqlite");
    let (code, _, _) = split_refusal(
        MindHandle::review(
            reviewer_handle,
            ReviewWriteRequest {
                idempotency_key: "rev-opt2a-revoked".to_owned(),
                candidate_id: candidate_id.clone(),
                decision: json!({ "action": "promote" }),
            },
        )
        .await
        .expect_err("revoked reviewer handle must refuse NOT_AUTHORIZED"),
    );
    assert_eq!(code, "NOT_AUTHORIZED");

    // Owner with live `review` grant succeeds in `shared_sqlite` without `journalDir`.
    let reviewed = MindHandle::review(
        owner_handle.clone(),
        ReviewWriteRequest {
            idempotency_key: "rev-opt2a-ok".to_owned(),
            candidate_id: candidate_id.clone(),
            decision: json!({ "action": "promote" }),
        },
    )
    .await
    .expect("pure-sqlite review succeeds under shared_sqlite");
    assert_eq!(reviewed.outcome, "promoted");
    assert!(!reviewed.record_ids.is_empty());

    // Replay returns the same receipt with `replayed: true`.
    let replayed = MindHandle::review(
        owner_handle.clone(),
        ReviewWriteRequest {
            idempotency_key: "rev-opt2a-ok".to_owned(),
            candidate_id,
            decision: json!({ "action": "promote" }),
        },
    )
    .await
    .expect("pure-sqlite review replays");
    assert!(replayed.receipt.replayed);
    assert_eq!(replayed.record_ids, reviewed.record_ids);

    // Pure-SQLite record update and deletion settle under shared_sqlite without journalDir.
    let record_id = reviewed.record_ids[0].clone();
    let updated = MindHandle::update_record(
        owner_handle.clone(),
        UpdateRecordWriteRequest {
            idempotency_key: "upd-opt2a-1".to_owned(),
            record_id: record_id.clone(),
            expected_revision: 1,
            content: json!({ "text": "Option 2a pure sqlite update" }),
        },
    )
    .await
    .expect("updateRecord succeeds under shared_sqlite without journalDir");
    assert_eq!(updated.record_id, record_id);
    assert_eq!(updated.revision, 2);
    assert_eq!(updated.receipt.state, WriteReceiptState::Committed);
    assert_eq!(updated.receipt.operation, "memory.records.update");
    let updated_replay = MindHandle::update_record(
        owner_handle.clone(),
        UpdateRecordWriteRequest {
            idempotency_key: "upd-opt2a-1".to_owned(),
            record_id: record_id.clone(),
            expected_revision: 1,
            content: json!({ "text": "Option 2a pure sqlite update" }),
        },
    )
    .await
    .expect("updateRecord replays under shared_sqlite");
    assert_eq!(
        updated_replay.receipt.receipt_id,
        updated.receipt.receipt_id
    );
    let deleted = MindHandle::delete_record(
        owner_handle.clone(),
        DeleteRecordWriteRequest {
            idempotency_key: "del-opt2a-1".to_owned(),
            record_id: record_id.clone(),
            expected_revision: 2,
            reason: Some("option 2a delete".to_owned()),
        },
    )
    .await
    .expect("deleteRecord succeeds under shared_sqlite without journalDir");
    assert_eq!(deleted.record_id, record_id);
    assert!(deleted.tombstoned);
    assert_eq!(deleted.receipt.state, WriteReceiptState::Committed);
    assert_eq!(deleted.receipt.operation, "memory.records.delete");

    MindcoreClient::close(secondary)
        .await
        .expect("secondary closes");

    // Strictly `read_only` without `journalDir` still refuses READ_ONLY_SECONDARY.
    let ro = Instance::new(
        MindcoreClient::open(opts(&root, Some(OpenModeKind::ReadOnly)))
            .await
            .expect("read_only opens"),
    );
    let ro_handle = Instance::new(
        MindcoreClient::open_mind(ro.clone(), "mind_opt2a".to_owned())
            .await
            .expect("read_only handle opens"),
    );
    assert_reason(
        MindHandle::review(
            ro_handle.clone(),
            ReviewWriteRequest {
                idempotency_key: "rev-opt2a-ro".to_owned(),
                candidate_id: "cand_any".to_owned(),
                decision: json!({ "action": "promote" }),
            },
        )
        .await
        .expect_err("read_only review must refuse"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindHandle::update_record(
            ro_handle.clone(),
            UpdateRecordWriteRequest {
                idempotency_key: "upd-opt2a-ro".to_owned(),
                record_id: "rec_any".to_owned(),
                expected_revision: 1,
                content: json!({ "text": "must not write" }),
            },
        )
        .await
        .expect_err("read_only updateRecord must refuse"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    assert_reason(
        MindHandle::delete_record(
            ro_handle,
            DeleteRecordWriteRequest {
                idempotency_key: "del-opt2a-ro".to_owned(),
                record_id: "rec_any".to_owned(),
                expected_revision: 1,
                reason: None,
            },
        )
        .await
        .expect_err("read_only deleteRecord must refuse"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );
    MindcoreClient::close(ro).await.expect("ro closes");

    {
        let mut stdin = writer.stdin.take().expect("writer stdin");
        writeln!(stdin, "EXIT").expect("send EXIT");
        stdin.flush().expect("flush");
    }
    assert!(writer.wait().expect("wait writer").success());
}
