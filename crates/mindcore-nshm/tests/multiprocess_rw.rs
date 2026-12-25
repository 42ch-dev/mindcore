//! Cross-process multi-process RW tests for the `mindcore-nshm` client surface.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use mindcore_nshm::{
    AccessModeKind, CreateMindOptions, DocumentWriteRequest, EnsureSubjectInput,
    KnowledgePutWriteRequest, MindHandle, MindcoreClient, OpenClientOptions, OpenModeKind,
    ProfileInput,
};
use nsh_core::JsonValue;
use nsh_core::element::{Instance, JsError};
use serde_json::json;
use tempfile::TempDir;

const TENANT: &str = "tenant_mp";
const OWNER: &str = "owner_mp";
const ROLE_ENV: &str = "MINDCORE_NSHM_MP_ROLE";
const ROOT_ENV: &str = "MINDCORE_NSHM_MP_ROOT";

fn opts(root: &Path, mode: Option<OpenModeKind>) -> OpenClientOptions {
    OpenClientOptions {
        authority_root: root.display().to_string(),
        tenant: TENANT.to_owned(),
        principal_id: OWNER.to_owned(),
        journal_dir: None,
        adoption_route: None,
        mode,
    }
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

    // Open B in strict `read_only` mode first: reads succeed, write refuses.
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
    MindcoreClient::close(ro_client)
        .await
        .expect("read_only client closes");

    // A competing `read_write` open is refused with STORE_WRITER_LOCKED.
    let err = MindcoreClient::open(opts(&root, Some(OpenModeKind::ReadWrite)))
        .await
        .expect_err("second read_write open refused");
    assert_reason(err, "INTERNAL_ERROR", "STORE_WRITER_LOCKED", "retryable");

    // Now open B with `mode: "auto"` while A is still alive.
    let secondary = Instance::new(
        MindcoreClient::open(opts(&root, Some(OpenModeKind::Auto)))
            .await
            .expect("auto secondary opens"),
    );
    assert_eq!(
        secondary.with(|c| c.access_mode()).expect("accessMode"),
        AccessModeKind::ReadOnly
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

    // Every mutating call refuses READ_ONLY_SECONDARY before touching SQLite or Git.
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
        MindHandle::ensure_subject(
            handle.clone(),
            EnsureSubjectInput {
                subject_id: "subj_blocked".to_owned(),
            },
        )
        .await
        .expect_err("ensure_subject refused"),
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
        MindHandle::ingest_step(handle.clone(), "run-ro-1".to_owned())
            .await
            .expect_err("ingest_step refused"),
        "INTERNAL_ERROR",
        "READ_ONLY_SECONDARY",
        "retryable",
    );

    // Promotion refuses while A holds the writer lock, keeping B usable in read_only mode.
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
            .expect("still read_only"),
        AccessModeKind::ReadOnly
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
            .expect("secondary opens read_only"),
    );
    assert_eq!(
        secondary.with(|c| c.access_mode()).expect("accessMode"),
        AccessModeKind::ReadOnly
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
    assert_eq!(
        secondary
            .with(|c| c.access_mode())
            .expect("sqlite promoted"),
        AccessModeKind::ReadWrite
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
