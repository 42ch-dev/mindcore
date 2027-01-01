//! Cross-process read-write / read-only coexistence, zero Git writes via
//! `ReadOnlyStore::open_read_only`, `READ_ONLY_SECONDARY` fast-fail refusals, and in-place
//! promotion for both SQLite and bare-Git knowledge storage.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_runtime::ingest::{
    DocumentImportResult, ProductionImportStart, ProductionPinsStart, ProductionStart, RoleReply,
    SourceDocument, SourceDocumentInput,
};
use mindcore_runtime::minds::{self, CreateMind, ProfileInput};
use mindcore_runtime::spoke::entry::batch::{BatchReceipt, BatchState, Family, Mode};
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_runtime::{
    activation, is_read_only_secondary, journal_dir, AccessMode, Capture, Deliberation,
    DocumentRef, HostServices, KnowledgeEntry, Mind, MindStore, OpenMode, Principal, Recall,
    SpokeReject, SpokeRejectCode, SpokeResult, TenantAuthorities, READ_ONLY_SECONDARY,
};
use mindcore_runtime::{
    MemoryCandidatesDismissRequest, MemoryGrantsGrantRequest, MemoryGrantsRevokeRequest,
    MemoryRecordsCreateRequest, MemoryRecordsGetRequest, MemoryRecordsListRequest,
    MemorySpacesFreezeRequest, MemorySpacesUnfreezeRequest, MemorySubjectsEnsureRequest,
    MemorySubjectsFenceRequest,
};
use mindcore_spi::frame::{FrameAdmission, RuleReader, RuleSet};
use mindcore_spi::knowledge::MemoryDocumentStore;
use mindcore_spi::{FrameDeps, FrameRequest, RetrievalInput, RuleHead, VisibleSet};
use serde_json::json;
use spoke_schemas::data::cognition::CognitionTarget;
use spoke_schemas::data::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
use spoke_schemas::memory_candidates_review_request::Decision;
use tempfile::TempDir;

const TENANT: &str = "acme";
const OWNER: &str = "caller_wren";
const SUBJECT: &str = "subj_alice";
const DOC_A: &str = "spec.alpha";
const DOC_B: &str = "spec.beta";

fn expect_ok<T>(result: SpokeResult<T>, ctx: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{ctx}: unexpected reject: {reject:?}"),
    }
}

fn expect_ro_secondary<T>(result: SpokeResult<T>, ctx: &str) {
    match result {
        SpokeResult::Reject(reject) => assert_ro_secondary(&reject, ctx),
        SpokeResult::Ok(_) => panic!("{ctx}: expected READ_ONLY_SECONDARY, got Ok"),
    }
}

fn assert_ro_secondary(reject: &SpokeReject, ctx: &str) {
    assert!(
        is_read_only_secondary(reject),
        "{ctx}: expected reason {READ_ONLY_SECONDARY}, got {reject:?}"
    );
    let details = reject
        .details
        .as_ref()
        .unwrap_or_else(|| panic!("{ctx}: missing details on {reject:?}"));
    assert_eq!(
        details.get("reason").and_then(|v| v.as_str()),
        Some(READ_ONLY_SECONDARY),
        "{ctx}: wrong reason"
    );
    assert_eq!(
        details.get("retry_class").and_then(|v| v.as_str()),
        Some("retryable"),
        "{ctx}: expected retryable retry_class"
    );
}

fn principal() -> Principal {
    serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": { "mindcore": { "tenant": TENANT } },
    }))
    .expect("valid principal")
}

fn fact(entry_id: &str, name: &str) -> KnowledgeEntry {
    KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody::default(),
        canonical_name: KnowledgeEntryCanonicalName::try_from(name.to_owned())
            .expect("valid canonical name"),
        created_at: None,
        disclosure: None,
        entry_id: entry_id.to_owned(),
        entry_type: "character".to_owned(),
        extensions: std::collections::HashMap::new(),
        modules: std::collections::HashMap::new(),
        owner: None,
        revision: Some(1),
        schema_version: std::num::NonZeroU64::new(1).expect("nonzero"),
        source_anchor: Some(
            serde_json::from_value(json!({
                "schema_version": 1,
                "source_id": format!("docs/{entry_id}"),
                "extensions": { "mindcore": {} },
            }))
            .expect("valid source anchor"),
        ),
        status: "confirmed".to_owned(),
        updated_at: None,
    }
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
    .expect("valid record create request")
}

fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, u64> {
    let mut map = BTreeMap::new();
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, u64>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path).expect("metadata");
            if meta.is_dir() {
                walk(base, &path, out);
            } else {
                let rel = path
                    .strip_prefix(base)
                    .expect("relative path")
                    .to_path_buf();
                out.insert(rel, meta.len());
            }
        }
    }
    walk(root, root, &mut map);
    map
}

#[tokio::test]
async fn read_only_refuses_missing_empty_and_unmigrated_without_creating_files() {
    let temp = TempDir::new().expect("tempdir");

    // Missing root: creates nothing and returns NOT_INITIALIZED.
    let missing_root = temp.path().join("missing-root");
    match TenantAuthorities::open_read_only(missing_root.clone()).await {
        SpokeResult::Reject(reject) => {
            let details = reject.details.expect("details");
            assert_eq!(
                details.get("reason").and_then(|v| v.as_str()),
                Some("NOT_INITIALIZED")
            );
            assert_eq!(
                details.get("retry_class").and_then(|v| v.as_str()),
                Some("terminal")
            );
        }
        SpokeResult::Ok(_) => panic!("missing root must refuse"),
    }
    assert!(!missing_root.exists(), "must not create missing root");

    // Existing root with missing tenant: creates nothing and returns NOT_INITIALIZED.
    let root = temp.path().join("root");
    std::fs::create_dir_all(root.join("tenants")).expect("create tenants dir");
    let ro = expect_ok(
        TenantAuthorities::open_read_only(root.clone()).await,
        "open_read_only on existing root",
    );
    match ro.for_tenant("absent").await {
        SpokeResult::Reject(reject) => {
            let details = reject.details.expect("details");
            assert_eq!(
                details.get("reason").and_then(|v| v.as_str()),
                Some("NOT_INITIALIZED")
            );
        }
        SpokeResult::Ok(_) => panic!("missing tenant must refuse"),
    }
    assert!(
        !root.join("tenants").join("absent").exists(),
        "must not create missing tenant directory"
    );

    // Tenant directory with empty authority.sqlite3: NOT_INITIALIZED.
    let empty_dir = root.join("tenants").join("empty");
    std::fs::create_dir_all(&empty_dir).expect("empty tenant dir");
    std::fs::write(empty_dir.join("authority.sqlite3"), b"").expect("empty db");
    match ro.for_tenant("empty").await {
        SpokeResult::Reject(reject) => {
            let details = reject.details.expect("details");
            assert_eq!(
                details.get("reason").and_then(|v| v.as_str()),
                Some("NOT_INITIALIZED")
            );
        }
        SpokeResult::Ok(_) => panic!("empty db must refuse"),
    }

    // Tenant with initialized DB and NO knowledge.git: for_tenant_read_only returns Ok(None)
    // without creating knowledge.git.
    let rw_root = temp.path().join("rw-root");
    let rw_auth = expect_ok(TenantAuthorities::open(rw_root.clone()).await, "rw open");
    let rw_db = expect_ok(rw_auth.for_tenant(TENANT).await, "rw tenant");
    let repo_dir = rw_db.directory.join("knowledge.git");
    assert!(!repo_dir.exists());
    let repos = TenantRepos::new(Arc::new(rw_auth));
    let view = expect_ok(
        repos.for_tenant_read_only(TENANT).await,
        "read-only absent repo",
    );
    assert!(view.is_none(), "absent repo answers None");
    assert!(
        !repo_dir.exists(),
        "for_tenant_read_only must not create knowledge.git"
    );
    rw_db.connection.close().await.expect("close rw db");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_process_auto_secondary_reads_zero_git_writes_refuses_and_promotes() {
    if std::env::var("MINDCORE_MP_ROLE").ok().as_deref() == Some("secondary") {
        run_secondary_child().await;
        return;
    }

    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");

    // Process A (Writer) opens ReadWrite, seeds a Mind, memory record, knowledge entry, and bare-Git document.
    let authorities = Arc::new(expect_ok(
        TenantAuthorities::open(root.clone()).await,
        "writer open authorities",
    ));
    let db = expect_ok(authorities.for_tenant(TENANT).await, "writer tenant");
    assert_eq!(db.access_mode(), AccessMode::ReadWrite);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    let _git_store = expect_ok(repos.for_tenant(TENANT).await, "writer git store");
    expect_ok(activation::activate(&db.connection).await, "activate");

    let store = MindStore::from_tenant(&db, HostServices::single_threaded());
    let caller = CallerId::new(OWNER);
    let created = expect_ok(
        minds::create(
            &store,
            &CreateMind {
                mind_id: None,
                display_name: Some("Alpha".to_owned()),
                owner: caller.clone(),
            },
        )
        .await,
        "create mind",
    );
    let mind = expect_ok(
        Mind::open_authenticated(&store, principal(), created.id.as_str(), &repos).await,
        "open mind",
    )
    .with_journal_publisher(|_| Ok(()));

    let ensure_req: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
    }))
    .expect("ensure subject req");
    expect_ok(mind.ensure_subject(&ensure_req).await, "ensure subject");

    let created_rec = expect_ok(
        mind.create_record(&record_create(
            created.id.as_str(),
            "rec-writer-1",
            "writer committed memory",
        ))
        .await,
        "writer create record",
    );
    let created_rec_json = serde_json::to_value(&created_rec).expect("serialize create response");
    let record_id = created_rec_json["result"]["record_id"]
        .as_str()
        .expect("record_id")
        .to_owned();

    expect_ok(
        mind.knowledge_put(fact("ke.alpha", "Alpha Fact"), None, "ke-writer-1")
            .await,
        "writer knowledge_put",
    );
    let doc_bytes = "# Alpha\n\nCommitted by writer A.\n";
    expect_ok(
        mind.write_document(
            &SourceDocument {
                entry_id: DOC_A.to_owned(),
                bytes: doc_bytes.to_owned(),
            },
            None,
            "doc-writer-1",
        )
        .await,
        "writer write_document",
    );

    let repo_dir = db.directory.join("knowledge.git");
    let before_git_snapshot = snapshot_tree(&repo_dir);
    assert!(
        !before_git_snapshot.is_empty(),
        "writer populated knowledge.git"
    );

    // Spawn Process B (Secondary) while Process A holds the writer lock and writes continuously!
    let exe = std::env::current_exe().expect("current_exe");
    let mut child = Command::new(exe)
        .args([
            "--exact",
            "cross_process_auto_secondary_reads_zero_git_writes_refuses_and_promotes",
            "--nocapture",
        ])
        .env("MINDCORE_MP_ROLE", "secondary")
        .env("MINDCORE_MP_ROOT", &root)
        .env("MINDCORE_MP_MIND", created.id.as_str())
        .env(
            "MINDCORE_MP_COLLECTION",
            mind.row().knowledge.collection.as_str(),
        )
        .env("MINDCORE_MP_RECORD", &record_id)
        .env("MINDCORE_MP_DOC_BYTES", doc_bytes)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn secondary child");

    let mut child_stdout = BufReader::new(child.stdout.take().expect("child stdout"));
    let mut child_stdin = child.stdin.take().expect("child stdin");

    // Process A continuously writes SQLite captures while Process B runs 50 concurrent captures
    // under AccessMode::SharedSqlite and verifies READ_ONLY_SECONDARY refusals.
    let writer_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer_started = Arc::new(tokio::sync::Notify::new());
    let writer_done_flag = Arc::clone(&writer_done);
    let writer_started_tx = Arc::clone(&writer_started);
    let writer_mind_clone = expect_ok(
        Mind::open_authenticated(&store, principal(), created.id.as_str(), &repos).await,
        "open writer mind for continuous captures",
    );
    let writer_task = tokio::spawn(async move {
        let mut i = 0_usize;
        while !writer_done_flag.load(std::sync::atomic::Ordering::SeqCst) {
            let text = format!("writer-continuous-{i}");
            let key = format!("writer-cont-{i}");
            let ext = json!({
                "mindcore": {
                    "source_id": format!("docs/{key}"),
                    "quote_span": { "start": 0, "end": text.len() },
                }
            });
            expect_ok(
                writer_mind_clone
                    .capture(&Capture {
                        subject: SUBJECT,
                        context: None,
                        content: &json!({ "text": text }),
                        occurred_at: None,
                        kind_hint: None,
                        idempotency_key: &key,
                        extensions: Some(&ext),
                    })
                    .await,
                "writer continuous capture",
            );
            if i == 0 {
                writer_started_tx.notify_one();
            }
            i += 1;
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        i
    });
    writer_started.notified().await;

    // Wait until secondary finishes its SharedSqlite concurrent capture + refusal checks.
    let mut line = String::new();
    let read_result = tokio::task::spawn_blocking(move || {
        loop {
            line.clear();
            let n = child_stdout.read_line(&mut line).expect("read child line");
            assert!(n > 0, "child exited before READY_TO_PROMOTE");
            if line.trim() == "READY_TO_PROMOTE" {
                break;
            }
        }
        child_stdout
    })
    .await
    .expect("read child stdout task");
    let _child_stdout = read_result;
    writer_done.store(true, std::sync::atomic::Ordering::SeqCst);
    let writer_captures = writer_task.await.expect("writer continuous task");
    assert!(writer_captures > 0, "writer performed continuous captures");

    // Confirm ZERO Git writes while secondary opened and read via ReadOnlyStore::open_read_only!
    let after_ro_snapshot = snapshot_tree(&repo_dir);
    assert_eq!(
        before_git_snapshot, after_ro_snapshot,
        "secondary read-only access must produce zero Git writes in knowledge.git"
    );

    // Release Process A's writer lock by closing the connection and dropping handles.
    drop(mind);
    drop(store);
    drop(repos);
    db.connection.close().await.expect("close writer db");
    drop(authorities);

    // Tell secondary it may promote now.
    writeln!(child_stdin, "PROMOTE").expect("signal promote");
    child_stdin.flush().expect("flush stdin");
    drop(child_stdin);

    let status = child.wait().expect("wait secondary");
    assert!(
        status.success(),
        "secondary child failed with status {status}"
    );
}

#[tokio::test]
async fn cross_process_sigkill_writer_allows_secondary_promotion() {
    if let Some("writer") = std::env::var("MINDCORE_MP_KILL_ROLE").ok().as_deref() {
        let root = PathBuf::from(std::env::var("MINDCORE_MP_ROOT").expect("root env"));
        let authorities = expect_ok(TenantAuthorities::open(root).await, "writer open");
        let db = expect_ok(authorities.for_tenant(TENANT).await, "writer tenant");
        let repos = TenantRepos::new(Arc::new(authorities));
        let _store = expect_ok(repos.for_tenant(TENANT).await, "writer git");
        expect_ok(activation::activate(&db.connection).await, "activate");
        println!("WRITER_LOCKED");
        let _ = std::io::stdout().flush();
        std::thread::sleep(Duration::from_secs(60));
        return;
    }

    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    let exe = std::env::current_exe().expect("current_exe");
    let mut writer = Command::new(exe)
        .args([
            "--exact",
            "cross_process_sigkill_writer_allows_secondary_promotion",
            "--nocapture",
        ])
        .env("MINDCORE_MP_KILL_ROLE", "writer")
        .env("MINDCORE_MP_ROOT", &root)
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn writer");

    let mut out = BufReader::new(writer.stdout.take().expect("writer stdout"));
    let mut line = String::new();
    loop {
        line.clear();
        let n = out.read_line(&mut line).expect("read writer line");
        assert!(n > 0, "writer exited prematurely");
        if line.trim() == "WRITER_LOCKED" {
            break;
        }
    }

    let authorities = Arc::new(expect_ok(
        TenantAuthorities::open_with_mode(root, OpenMode::Auto).await,
        "secondary auto open",
    ));
    let db = expect_ok(authorities.for_tenant(TENANT).await, "secondary tenant");
    assert_eq!(db.access_mode(), AccessMode::SharedSqlite);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));

    // Promotion refused while writer is alive.
    match repos.try_promote_writer(TENANT).await {
        SpokeResult::Reject(reject) => {
            let details = reject.details.expect("details");
            assert_eq!(
                details.get("reason").and_then(|v| v.as_str()),
                Some("WRITER_LOCKED")
            );
            assert_eq!(
                details.get("retry_class").and_then(|v| v.as_str()),
                Some("retryable")
            );
        }
        SpokeResult::Ok(_) => panic!("promotion must fail while writer holds lock"),
    }

    // SIGKILL the writer process.
    writer.kill().expect("sigkill writer");
    let _ = writer.wait().expect("reap killed writer");

    // OS releases flock immediately; secondary promotes both SQLite and Git!
    let mode = expect_ok(
        repos.try_promote_writer(TENANT).await,
        "promote after sigkill",
    );
    assert_eq!(mode, AccessMode::ReadWrite);
    assert_eq!(db.access_mode(), AccessMode::ReadWrite);

    let store = MindStore::from_tenant(&db, HostServices::single_threaded());
    let created = expect_ok(
        minds::create(
            &store,
            &CreateMind {
                mind_id: None,
                display_name: Some("AfterKill".to_owned()),
                owner: CallerId::new(OWNER),
            },
        )
        .await,
        "create mind after promotion",
    );
    let mind = expect_ok(
        Mind::open_authenticated(&store, principal(), created.id.as_str(), &repos).await,
        "open mind after promotion",
    );
    expect_ok(
        mind.write_document(
            &SourceDocument {
                entry_id: "spec.after-kill".to_owned(),
                bytes: "# After Kill\n\nPromoted cleanly.\n".to_owned(),
            },
            None,
            "after-kill-1",
        )
        .await,
        "write document after sigkill promotion",
    );
}

async fn run_secondary_child() {
    let root = PathBuf::from(std::env::var("MINDCORE_MP_ROOT").expect("root env"));
    let mind_id_str = std::env::var("MINDCORE_MP_MIND").expect("mind env");
    let collection = std::env::var("MINDCORE_MP_COLLECTION").expect("collection env");
    let record_id = std::env::var("MINDCORE_MP_RECORD").expect("record env");
    let _expected_doc_bytes = std::env::var("MINDCORE_MP_DOC_BYTES").expect("doc bytes env");

    let authorities = Arc::new(expect_ok(
        TenantAuthorities::open_with_mode(root, OpenMode::Auto).await,
        "secondary auto open",
    ));
    let db = expect_ok(authorities.for_tenant(TENANT).await, "secondary tenant");
    assert_eq!(db.access_mode(), AccessMode::SharedSqlite);

    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    let store = MindStore::from_tenant(&db, HostServices::single_threaded());
    assert_eq!(store.access_mode(), AccessMode::SharedSqlite);

    let caller = CallerId::new(OWNER);
    let mind_id = MindId::new(&mind_id_str);

    // 1. Read paths work and observe Process A's committed writes.
    let listed = expect_ok(minds::list(&store, &caller).await, "list minds");
    assert!(listed.iter().any(|m| m.id.as_str() == mind_id_str));
    let _got_mind = expect_ok(minds::get(&store, &caller, &mind_id).await, "get mind");

    let mind = expect_ok(
        Mind::open_authenticated(&store, principal(), &mind_id_str, &repos).await,
        "open authenticated mind shared-sqlite",
    )
    .with_journal_publisher(|_| Ok(()));
    assert_eq!(mind.access_mode(), AccessMode::SharedSqlite);

    let get_rec_req: MemoryRecordsGetRequest = serde_json::from_value(json!({
        "space_id": mind_id_str,
        "record_id": record_id,
    }))
    .expect("get record req");
    let got_rec = expect_ok(mind.get_record(&get_rec_req).await, "get record");
    let got_rec_json = serde_json::to_value(&got_rec).expect("serialize get response");
    assert_eq!(
        got_rec_json["record"]["content"]["text"].as_str(),
        Some("writer committed memory")
    );

    let got_ke = expect_ok(mind.knowledge_get("ke.alpha", None).await, "knowledge_get");
    assert_eq!(got_ke.canonical_name.as_str(), "Alpha Fact");

    let view = expect_ok(
        repos.for_tenant_read_only(TENANT).await,
        "for_tenant_read_only",
    )
    .expect("knowledge.git exists");
    let doc_ref = DocumentRef {
        collection: collection.clone(),
        entry_id: DOC_A.to_owned(),
    };
    let head = view
        .head(&doc_ref)
        .expect("read-only head")
        .expect("doc exists");
    assert_eq!(head.version, 1);
    assert!(
        String::from_utf8_lossy(&head.bytes).contains("Committed by writer A."),
        "read-only bare-Git view reads committed source envelope"
    );

    let _ = expect_ok(mind.cognition_read().await, "cognition_read");

    // 2. Every write/mutation/deliberate/grant/adopt/document-put/capture/review/ingest fails fast
    //    with READ_ONLY_SECONDARY (`retry_class: "retryable"`).
    expect_ro_secondary(
        minds::create(
            &store,
            &CreateMind {
                mind_id: None,
                display_name: Some("Nope".to_owned()),
                owner: caller.clone(),
            },
        )
        .await,
        "minds::create",
    );
    expect_ro_secondary(
        minds::save_profile(
            &store,
            &caller,
            &mind_id,
            &ProfileInput {
                name: "Blocked".to_owned(),
                tags: Vec::new(),
                description: None,
                aliases: Vec::new(),
            },
        )
        .await,
        "minds::save_profile",
    );
    expect_ro_secondary(repos.for_tenant(TENANT).await, "repos.for_tenant");
    expect_ro_secondary(
        mind.knowledge_put(fact("ke.ro", "Blocked Fact"), None, "ke-ro-1")
            .await,
        "mind.knowledge_put",
    );
    expect_ro_secondary(
        mind.knowledge_supersede("ke.alpha", 1, "ke.ro", "ks-ro-1")
            .await,
        "mind.knowledge_supersede",
    );
    expect_ro_secondary(
        mind.knowledge_revoke("ke.alpha", Some(1), "kr-ro-1").await,
        "mind.knowledge_revoke",
    );
    expect_ro_secondary(
        mind.write_document(
            &SourceDocument {
                entry_id: "spec.blocked".to_owned(),
                bytes: "# Blocked\n".to_owned(),
            },
            None,
            "doc-ro-1",
        )
        .await,
        "mind.write_document",
    );
    // 2. Pure SQLite atomic writes SUCCEED under SharedSqlite:
    //    50 concurrent captures + idempotent replay consistency check!
    let mut first_candidate_ids = Vec::with_capacity(50);
    for i in 0..50_usize {
        let key = format!("cap-shared-{i}");
        let text = format!("shared capture {i}");
        let ext = json!({
            "mindcore": {
                "source_id": format!("docs/{key}"),
                "quote_span": { "start": 0, "end": text.len() },
            }
        });
        let outcome = expect_ok(
            mind.capture_with_receipt(&Capture {
                subject: SUBJECT,
                context: None,
                content: &json!({ "text": text }),
                occurred_at: None,
                kind_hint: None,
                idempotency_key: &key,
                extensions: Some(&ext),
            })
            .await,
            "shared sqlite capture",
        );
        assert!(!outcome.replayed, "fresh capture {i} must not replay");
        let resp_json = serde_json::to_value(&outcome.response).expect("serialize capture");
        first_candidate_ids.push((
            key,
            text,
            ext,
            resp_json["result"]["candidate_ids"][0].clone(),
        ));
    }
    // Replay one capture with the exact same idempotency key and assert identical candidate_id.
    let (replay_key, replay_text, replay_ext, expected_cand_id) = &first_candidate_ids[0];
    let replayed = expect_ok(
        mind.capture_with_receipt(&Capture {
            subject: SUBJECT,
            context: None,
            content: &json!({ "text": replay_text }),
            occurred_at: None,
            kind_hint: None,
            idempotency_key: replay_key,
            extensions: Some(replay_ext),
        })
        .await,
        "shared sqlite capture replay",
    );
    assert!(replayed.replayed, "duplicate idempotency key must replay");
    let replayed_json = serde_json::to_value(&replayed.response).expect("serialize replay");
    assert_eq!(
        replayed_json["result"]["candidate_ids"][0], *expected_cand_id,
        "idempotent replay must return identical candidate"
    );

    // ensure_subject, fence_subject, issue_grant, and revoke_grant succeed as pure SQLite atomic writes.
    let shared_ensure: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": mind_id_str,
        "subject_id": "subj-shared",
    }))
    .expect("shared ensure req");
    expect_ok(
        mind.ensure_subject(&shared_ensure).await,
        "shared ensure_subject",
    );
    let fence_req: MemorySubjectsFenceRequest = serde_json::from_value(json!({
        "space_id": mind_id_str,
        "subject_id": "subj-shared",
        "expected_revision": 1,
        "action": "fence",
        "target": { "type": "subject" },
        "idempotency_key": "fence-shared-1",
    }))
    .expect("fence req");
    expect_ok(mind.fence_subject(&fence_req).await, "shared fence_subject");
    let grant_req: MemoryGrantsGrantRequest = serde_json::from_value(json!({
        "space_id": mind_id_str,
        "principal_id": "caller_bob",
        "capabilities": ["knowledge_read"],
        "context_ids": [],
        "shared_access": false,
        "idempotency_key": "grant-shared-1",
    }))
    .expect("grant req");
    let granted = expect_ok(mind.issue_grant(&grant_req).await, "shared issue_grant");
    let granted_json = serde_json::to_value(&granted).expect("serialize grant");
    let grant_id = granted_json["result"]["grant_id"]
        .as_str()
        .expect("grant_id");
    let revoke_req: MemoryGrantsRevokeRequest = serde_json::from_value(json!({
        "space_id": mind_id_str,
        "grant_id": grant_id,
        "expected_revision": 1,
        "idempotency_key": "revoke-shared-1",
    }))
    .expect("revoke req");
    expect_ok(mind.revoke_grant(&revoke_req).await, "shared revoke_grant");

    // 3. Bare-Git, projection-file, and multi-step ingest operations still fail fast
    //    with READ_ONLY_SECONDARY (`retry_class: "retryable"`).
    expect_ro_secondary(
        mind.create_record(&record_create(&mind_id_str, "rec-ro-1", "blocked"))
            .await,
        "mind.create_record",
    );
    let adopt_req = serde_json::from_value(json!({
        "source_scope_id": "src",
        "source_entry_id": "ke.alpha",
        "source_revision": 1,
        "destination_scope_id": mind_id_str,
        "idempotency_key": "adopt-ro-1",
    }))
    .expect("adopt req");
    expect_ro_secondary(mind.adopt(&adopt_req).await, "mind.adopt");
    let decision: Decision =
        serde_json::from_value(json!({ "action": "promote" })).expect("promote decision");
    expect_ro_secondary(
        mind.review("cand-ro-1", &decision, "rev-ro-1").await,
        "mind.review",
    );
    let dismiss_req: MemoryCandidatesDismissRequest = serde_json::from_value(json!({
        "space_id": mind_id_str,
        "candidate_id": "cand-ro-1",
        "expected_revision": 1,
        "idempotency_key": "dismiss-ro-1",
    }))
    .expect("dismiss req");
    expect_ro_secondary(
        mind.dismiss_candidate(&dismiss_req).await,
        "mind.dismiss_candidate",
    );
    let freeze_req: MemorySpacesFreezeRequest = serde_json::from_value(json!({
        "space_id": mind_id_str,
        "expected_revision": 1,
        "idempotency_key": "freeze-ro-1",
    }))
    .expect("freeze req");
    expect_ro_secondary(mind.freeze(&freeze_req).await, "mind.freeze");
    let unfreeze_req: MemorySpacesUnfreezeRequest = serde_json::from_value(json!({
        "space_id": mind_id_str,
        "expected_revision": 1,
        "idempotency_key": "unfreeze-ro-1",
    }))
    .expect("unfreeze req");
    expect_ro_secondary(mind.unfreeze(&unfreeze_req).await, "mind.unfreeze");
    expect_ro_secondary(
        mind.import_source_documents(
            "imp-ro-1",
            &[SourceDocumentInput {
                bytes: "# Blocked Import\n".to_owned(),
                path: Some("blocked.md".to_owned()),
            }],
        )
        .await,
        "mind.import_source_documents",
    );
    expect_ro_secondary(
        mind.knowledge_delete_document(&doc_ref, "del-ro-1").await,
        "mind.knowledge_delete_document",
    );
    let target: CognitionTarget = serde_json::from_value(json!({
        "carrier": {
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": mind.carrier_entry_id(),
        },
        "target_id": "prop_ro",
        "kind": "proposition",
    }))
    .expect("cognition target");
    expect_ro_secondary(
        mind.deliberate(&Deliberation {
            target: &target,
            evidence: &[],
            timeout: Duration::from_secs(5),
            idempotency_key: None,
        })
        .await,
        "mind.deliberate",
    );
    expect_ro_secondary(
        mind.start_production(&ProductionStart {
            run_id: "run-ro-1".to_owned(),
            import: DocumentImportResult {
                request_id: "req-ro-1".to_owned(),
                request_digest: "0".repeat(64),
                receipt: BatchReceipt {
                    batch_id: "batch-ro-1".to_owned(),
                    family: Family::Documents,
                    mode: Mode::Gate,
                    n: 0,
                    item_list_digest: "0".repeat(64),
                    correction_round: 0,
                    committed: Vec::new(),
                    incomplete: Vec::new(),
                    skipped: Vec::new(),
                    state: BatchState::Committed,
                },
                documents: Vec::new(),
            },
            source_note: None,
        })
        .await,
        "mind.start_production",
    );
    expect_ro_secondary(
        mind.start_production_pins(&ProductionPinsStart {
            run_id: "run-ro-2".to_owned(),
            sources: Vec::new(),
            source_note: None,
        })
        .await,
        "mind.start_production_pins",
    );
    expect_ro_secondary(
        mind.start_production_import(&ProductionImportStart {
            run_id: "run-ro-3".to_owned(),
            request_id: "req-ro-3".to_owned(),
            request_digest: "0".repeat(64),
            sources: Vec::new(),
            source_note: None,
        })
        .await,
        "mind.start_production_import",
    );
    expect_ro_secondary(mind.ingest_step("run-ro-1").await, "mind.ingest_step");
    expect_ro_secondary(
        mind.ingest_answer("run-ro-1", "call_1", &RoleReply::Failed("ro".to_owned()))
            .await,
        "mind.ingest_answer",
    );
    expect_ro_secondary(
        activation::activate(&db.connection).await,
        "activation::activate",
    );

    // 3. Promotion fails with WRITER_LOCKED while writer A is alive.
    match repos.try_promote_writer(TENANT).await {
        SpokeResult::Reject(reject) => {
            let details = reject.details.expect("details");
            assert_eq!(
                details.get("reason").and_then(|v| v.as_str()),
                Some("WRITER_LOCKED")
            );
            assert_eq!(
                details.get("retry_class").and_then(|v| v.as_str()),
                Some("retryable")
            );
        }
        SpokeResult::Ok(_) => panic!("promotion must fail while writer A holds lock"),
    }
    assert_eq!(db.access_mode(), AccessMode::SharedSqlite);
    // Still usable in SharedSqlite mode after failed promotion.
    let after_text = "after failed promote";
    let after_ext = json!({
        "mindcore": {
            "source_id": "docs/cap-after-refused-promote",
            "quote_span": { "start": 0, "end": after_text.len() },
        }
    });
    expect_ok(
        mind.capture_with_receipt(&Capture {
            subject: SUBJECT,
            context: None,
            content: &json!({ "text": after_text }),
            occurred_at: None,
            kind_hint: None,
            idempotency_key: "cap-after-refused-promote",
            extensions: Some(&after_ext),
        })
        .await,
        "capture after refused promotion",
    );

    // Handshake with parent so parent checks zero Git writes and releases writer lock.
    println!("READY_TO_PROMOTE");
    std::io::stdout().flush().expect("flush ready");
    let mut stdin_line = String::new();
    std::io::stdin()
        .read_line(&mut stdin_line)
        .expect("read promote signal");
    assert_eq!(stdin_line.trim(), "PROMOTE");

    // 4. Promote both SQLite and Git to ReadWrite!
    let promoted = expect_ok(
        repos.try_promote_writer(TENANT).await,
        "promote after writer exit",
    );
    assert_eq!(promoted, AccessMode::ReadWrite);
    assert_eq!(db.access_mode(), AccessMode::ReadWrite);
    assert_eq!(store.access_mode(), AccessMode::ReadWrite);
    assert_eq!(mind.access_mode(), AccessMode::ReadWrite);

    // 5. Write a memory record, SQLite knowledge entry, and bare-Git document, and read them back.
    let new_rec = expect_ok(
        mind.create_record(&record_create(
            &mind_id_str,
            "rec-after-promote",
            "written after promotion",
        ))
        .await,
        "create_record after promotion",
    );
    let list_req: MemoryRecordsListRequest = serde_json::from_value(json!({
        "space_id": mind_id_str,
        "subject_id": SUBJECT,
        "selection": { "mode": "subject_all" },
        "include_tombstoned": false,
    }))
    .expect("list records req");
    let new_rec_json = serde_json::to_value(&new_rec).expect("serialize new record");
    let new_rec_id = new_rec_json["result"]["record_id"]
        .as_str()
        .expect("new record_id");
    let recs = expect_ok(mind.list_records(&list_req).await, "list records");
    let recs_json = serde_json::to_value(&recs).expect("serialize list response");
    assert!(recs_json["records"]
        .as_array()
        .expect("records array")
        .iter()
        .any(|r| r["record_id"].as_str() == Some(new_rec_id)));

    expect_ok(
        mind.knowledge_put(fact("ke.beta", "Beta Fact"), None, "ke-after-promote")
            .await,
        "knowledge_put after promotion",
    );
    assert_eq!(
        expect_ok(mind.knowledge_get("ke.beta", None).await, "read ke.beta")
            .canonical_name
            .as_str(),
        "Beta Fact"
    );

    let _beta_bytes = "# Beta\n\nWritten by promoted secondary B.\n";
    expect_ok(
        mind.write_document(
            &SourceDocument {
                entry_id: DOC_B.to_owned(),
                bytes: _beta_bytes.to_owned(),
            },
            None,
            "doc-after-promote",
        )
        .await,
        "write_document after promotion",
    );
    let beta_ref = DocumentRef {
        collection,
        entry_id: DOC_B.to_owned(),
    };
    let beta_head = view
        .head(&beta_ref)
        .expect("read beta via view")
        .expect("beta exists");
    assert_eq!(beta_head.version, 1);
    assert!(
        String::from_utf8_lossy(&beta_head.bytes).contains("Written by promoted secondary B."),
        "promoted secondary bare-Git write is readable back"
    );
}

#[derive(Clone, Copy)]
struct UnusedFrameDep;

#[async_trait::async_trait]
impl mindcore_spi::RetrievalChannel for UnusedFrameDep {
    async fn search(
        &self,
        _collection: &str,
        _input: &RetrievalInput,
    ) -> SpokeResult<mindcore_spi::RetrievalResponse> {
        unreachable!("session-backed frame assembly uses FrameComposition")
    }
}

#[async_trait::async_trait]
impl RuleReader for UnusedFrameDep {
    async fn read_rules(
        &self,
        _documents: &dyn mindcore_spi::DocumentStore,
        _collection: &str,
        _admission: &FrameAdmission,
        _freshness: &dyn mindcore_spi::RuleVersionFence,
    ) -> SpokeResult<RuleSet> {
        unreachable!("session-backed frame assembly uses FrameComposition")
    }
}

#[async_trait::async_trait]
impl mindcore_spi::RuleVersionFence for UnusedFrameDep {
    async fn head(&self, _collection: &str, _entry_id: &str) -> SpokeResult<Option<RuleHead>> {
        unreachable!("session-backed frame assembly uses FrameComposition")
    }
}

async fn assemble_frame(mind: &Mind, collection: &str) -> mindcore_spi::MindFrame {
    let admission = FrameAdmission::default();
    let documents = MemoryDocumentStore::default();
    let deps = FrameDeps {
        retrieval: &UnusedFrameDep,
        rule_reader: &UnusedFrameDep,
        admission: &admission,
        freshness: &UnusedFrameDep,
        documents: &documents,
    };
    let request = FrameRequest {
        mind_id: mind.row().id.as_str(),
        memory: serde_json::from_value(json!({
            "space_id": mind.row().id.as_str(),
            "subject_id": SUBJECT,
            "selection": { "mode": "subject_all" },
            "budget": { "max_items": 10 },
        }))
        .expect("memory request"),
        counterparty_id: "other",
        scene_ctx: "scene",
        collection,
        retrieval: RetrievalInput {
            text: "scene".to_owned(),
            query: None,
            k: 10,
            per_document_cap: 10,
            visible: VisibleSet::new(),
        },
        budget: 4096,
        min_reserve: 0,
        tokenizer: str::len,
        host_ext: Default::default(),
        watermark: None,
    };
    expect_ok(
        mind.assemble_mind_frame(&request, &deps, chrono::Utc::now(), None)
            .await,
        "assemble_mind_frame",
    )
}

#[cfg(unix)]
#[tokio::test]
async fn symlink_refused_in_read_only_and_auto_without_creating_paths() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new().expect("tempdir");

    // 1. Broken symlink at <root>/tenants.
    let broken_root = temp.path().join("broken-tenants-root");
    std::fs::create_dir_all(&broken_root).expect("create root");
    let missing_target = temp.path().join("never-create-tenants");
    symlink(&missing_target, broken_root.join("tenants")).expect("create broken symlink");
    for mode in [OpenMode::ReadOnly, OpenMode::Auto] {
        match TenantAuthorities::open_with_mode(broken_root.clone(), mode).await {
            SpokeResult::Reject(_) => {}
            SpokeResult::Ok(_) => panic!("broken tenants symlink must be refused in {mode:?}"),
        }
        assert!(
            !missing_target.exists(),
            "must not create target of broken symlink in {mode:?}"
        );
    }

    // 2. Live symlink at <root>/tenants.
    let live_root = temp.path().join("live-tenants-root");
    let live_target = temp.path().join("live-tenants-target");
    std::fs::create_dir_all(&live_root).expect("create live root");
    std::fs::create_dir_all(&live_target).expect("create live target");
    symlink(&live_target, live_root.join("tenants")).expect("create live symlink");
    for mode in [OpenMode::ReadOnly, OpenMode::Auto] {
        match TenantAuthorities::open_with_mode(live_root.clone(), mode).await {
            SpokeResult::Reject(_) => {}
            SpokeResult::Ok(_) => panic!("live tenants symlink must be refused in {mode:?}"),
        }
    }

    // 3. Broken symlink at <root>/tenants/<tenant>.
    let tenant_root = temp.path().join("tenant-link-root");
    std::fs::create_dir_all(tenant_root.join("tenants")).expect("create tenants dir");
    let missing_tenant_target = temp.path().join("never-create-tenant");
    symlink(
        &missing_tenant_target,
        tenant_root.join("tenants").join(TENANT),
    )
    .expect("create broken tenant symlink");
    for mode in [OpenMode::ReadOnly, OpenMode::Auto] {
        let auth = expect_ok(
            TenantAuthorities::open_with_mode(tenant_root.clone(), mode).await,
            "open root with broken tenant link",
        );
        match auth.for_tenant(TENANT).await {
            SpokeResult::Reject(_) => {}
            SpokeResult::Ok(_) => panic!("broken tenant symlink must be refused in {mode:?}"),
        }
        assert!(
            !missing_tenant_target.exists(),
            "must not create target of broken tenant symlink in {mode:?}"
        );
    }
}

#[tokio::test]
async fn open_secondary_observes_later_repo_and_post_promotion_frame() {
    if std::env::var("MINDCORE_MP_FRAME_ROLE").ok().as_deref() == Some("secondary") {
        let root = PathBuf::from(std::env::var("MINDCORE_MP_ROOT").expect("root env"));
        let mind_id_str = std::env::var("MINDCORE_MP_MIND").expect("mind env");
        let collection = std::env::var("MINDCORE_MP_COLLECTION").expect("collection env");

        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open_with_mode(root, OpenMode::Auto).await,
            "secondary auto open",
        ));
        let db = expect_ok(authorities.for_tenant(TENANT).await, "secondary tenant");
        assert_eq!(db.access_mode(), AccessMode::SharedSqlite);
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let store = MindStore::from_tenant(&db, HostServices::single_threaded());

        // Open Mind handle BEFORE knowledge.git exists.
        let mind = expect_ok(
            Mind::open_authenticated(&store, principal(), &mind_id_str, &repos).await,
            "open mind before knowledge.git exists",
        );
        assert!(
            expect_ok(repos.for_tenant_read_only(TENANT).await, "initial ro view").is_none(),
            "knowledge.git does not exist yet"
        );
        let _empty_frame = assemble_frame(&mind, &collection).await;

        // Ask writer to create knowledge.git and publish spec.later.
        println!("OPENED_WITHOUT_REPO");
        std::io::stdout().flush().expect("flush");
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).expect("read");
        assert_eq!(line.trim(), "REPO_CREATED");

        // Already-open handle must now observe knowledge.git and assemble frame cleanly!
        let _after_repo_frame = assemble_frame(&mind, &collection).await;
        let view = expect_ok(repos.for_tenant_read_only(TENANT).await, "later ro view")
            .expect("knowledge.git now visible");
        let head = view
            .head(&DocumentRef {
                collection: collection.clone(),
                entry_id: "spec.later".to_owned(),
            })
            .expect("read head")
            .expect("spec.later exists");
        assert_eq!(head.version, 1);

        // Now ask writer to exit, promote in place, and verify assemble_mind_frame + write work
        // through the SAME already-open Mind handle.
        println!("OBSERVED_REPO");
        std::io::stdout().flush().expect("flush");
        line.clear();
        std::io::stdin().read_line(&mut line).expect("read");
        assert_eq!(line.trim(), "PROMOTE");

        let promoted = expect_ok(
            repos.try_promote_writer(TENANT).await,
            "promote after writer exit",
        );
        assert_eq!(promoted, AccessMode::ReadWrite);
        assert_eq!(mind.access_mode(), AccessMode::ReadWrite);

        let _post_promote_frame = assemble_frame(&mind, &collection).await;
        expect_ok(
            mind.write_document(
                &SourceDocument {
                    entry_id: "spec.after-frame-promote".to_owned(),
                    bytes: "# Promoted\n\nFrame switched dynamically.\n".to_owned(),
                },
                None,
                "doc-frame-promote",
            )
            .await,
            "write_document after promotion",
        );
        return;
    }

    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    let authorities = Arc::new(expect_ok(
        TenantAuthorities::open(root.clone()).await,
        "writer open",
    ));
    let db = expect_ok(authorities.for_tenant(TENANT).await, "writer tenant");
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    let store = MindStore::from_tenant(&db, HostServices::single_threaded());
    let created = expect_ok(
        minds::create(
            &store,
            &CreateMind {
                mind_id: None,
                display_name: Some("FrameMind".to_owned()),
                owner: CallerId::new(OWNER),
            },
        )
        .await,
        "create mind",
    );
    let collection = mindcore_sqlite::minds::knowledge_collection_of(&created.id);
    assert!(
        !db.directory.join("knowledge.git").exists(),
        "writer has not created knowledge.git yet"
    );

    let exe = std::env::current_exe().expect("current_exe");
    let mut child = Command::new(exe)
        .args([
            "--exact",
            "open_secondary_observes_later_repo_and_post_promotion_frame",
            "--nocapture",
        ])
        .env("MINDCORE_MP_FRAME_ROLE", "secondary")
        .env("MINDCORE_MP_ROOT", &root)
        .env("MINDCORE_MP_MIND", created.id.as_str())
        .env("MINDCORE_MP_COLLECTION", &collection)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn secondary");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
    let mut stdin = child.stdin.take().expect("stdin");

    let mut line = String::new();
    while stdout.read_line(&mut line).expect("read") > 0 {
        if line.trim() == "OPENED_WITHOUT_REPO" {
            break;
        }
        line.clear();
    }

    // Writer now creates knowledge.git and writes spec.later while secondary is already open.
    expect_ok(activation::activate(&db.connection).await, "activate");
    let writer_mind = expect_ok(
        Mind::open_authenticated(&store, principal(), created.id.as_str(), &repos).await,
        "writer open mind",
    );
    expect_ok(
        writer_mind
            .write_document(
                &SourceDocument {
                    entry_id: "spec.later".to_owned(),
                    bytes: "# Later\n\nCreated after secondary opened.\n".to_owned(),
                },
                None,
                "doc-later-1",
            )
            .await,
        "writer write spec.later",
    );
    let before_snap = snapshot_tree(&db.directory.join("knowledge.git"));
    writeln!(stdin, "REPO_CREATED").expect("send REPO_CREATED");
    stdin.flush().expect("flush");

    line.clear();
    while stdout.read_line(&mut line).expect("read") > 0 {
        if line.trim() == "OBSERVED_REPO" {
            break;
        }
        line.clear();
    }
    assert_eq!(
        before_snap,
        snapshot_tree(&db.directory.join("knowledge.git")),
        "secondary observing newly created knowledge.git must perform zero Git writes"
    );

    // Release writer lock so secondary promotes.
    drop(writer_mind);
    drop(store);
    drop(repos);
    db.connection.close().await.expect("close writer db");
    drop(authorities);

    writeln!(stdin, "PROMOTE").expect("send PROMOTE");
    stdin.flush().expect("flush");
    drop(stdin);

    let status = child.wait().expect("wait secondary");
    assert!(status.success(), "secondary failed: {status}");
}

#[tokio::test]
async fn partial_failure_promotion_retries_git_open() {
    if std::env::var("MINDCORE_MP_PARTIAL_ROLE").ok().as_deref() == Some("writer") {
        let root = PathBuf::from(std::env::var("MINDCORE_MP_ROOT").expect("root env"));
        let auth = expect_ok(TenantAuthorities::open(root).await, "writer open");
        let db = expect_ok(auth.for_tenant(TENANT).await, "writer tenant");
        println!("WRITER_LOCKED");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).expect("read exit");
        db.connection.close().await.expect("close writer db");
        return;
    }

    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    let exe = std::env::current_exe().expect("current_exe");
    let mut writer = Command::new(exe)
        .args([
            "--exact",
            "partial_failure_promotion_retries_git_open",
            "--nocapture",
        ])
        .env("MINDCORE_MP_PARTIAL_ROLE", "writer")
        .env("MINDCORE_MP_ROOT", &root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn writer");
    let mut out = BufReader::new(writer.stdout.take().expect("stdout"));
    let mut stdin = writer.stdin.take().expect("stdin");
    let mut line = String::new();
    while out.read_line(&mut line).expect("read") > 0 {
        if line.trim() == "WRITER_LOCKED" {
            break;
        }
        line.clear();
    }

    let auth = Arc::new(expect_ok(
        TenantAuthorities::open_with_mode(root, OpenMode::Auto).await,
        "secondary auto open",
    ));
    let db = expect_ok(auth.for_tenant(TENANT).await, "secondary tenant");
    assert_eq!(db.access_mode(), AccessMode::SharedSqlite);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&auth)));

    // Release writer lock cleanly.
    writeln!(stdin, "EXIT").expect("send EXIT");
    stdin.flush().expect("flush");
    drop(stdin);
    assert!(writer.wait().expect("wait writer").success());

    // Place a blocking regular file at knowledge.git so SQLite promotes while Git open fails.
    let repo_path = db.directory.join("knowledge.git");
    std::fs::write(&repo_path, b"blocker").expect("write blocker");

    match repos.try_promote_writer(TENANT).await {
        SpokeResult::Reject(_) => {}
        SpokeResult::Ok(_) => panic!("promotion must fail when knowledge.git is blocked"),
    }
    assert_eq!(
        db.access_mode(),
        AccessMode::ReadWrite,
        "SQLite promoted before Git open failed"
    );

    // Clear blocker and retry: must NOT short-circuit and must open writable Git store.
    std::fs::remove_file(&repo_path).expect("remove blocker");
    let mode = expect_ok(
        repos.try_promote_writer(TENANT).await,
        "retry promotion after clearing blocker",
    );
    assert_eq!(mode, AccessMode::ReadWrite);
    assert!(
        expect_ok(repos.for_tenant(TENANT).await, "writable store after retry")
            .repository_path()
            .exists(),
        "writable Git repository is now initialized"
    );
}

#[tokio::test]
async fn read_only_secondary_write_receipt_semantics() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    let writer_auth = Arc::new(expect_ok(
        TenantAuthorities::open(root.clone()).await,
        "writer open",
    ));
    let writer_db = expect_ok(writer_auth.for_tenant(TENANT).await, "writer tenant");
    let writer_repos = Arc::new(TenantRepos::new(Arc::clone(&writer_auth)));
    let writer_store = MindStore::from_tenant(&writer_db, HostServices::single_threaded());

    let created = expect_ok(
        minds::create(
            &writer_store,
            &CreateMind {
                mind_id: None,
                display_name: Some("ReceiptRO".to_owned()),
                owner: CallerId::new(OWNER),
            },
        )
        .await,
        "create mind",
    );
    let collection = mindcore_sqlite::minds::knowledge_collection_of(&created.id);
    expect_ok(
        activation::activate(&writer_db.connection).await,
        "activate",
    );
    let writer_mind = expect_ok(
        Mind::open_authenticated(
            &writer_store,
            principal(),
            created.id.as_str(),
            &writer_repos,
        )
        .await,
        "writer open mind",
    );
    expect_ok(
        writer_mind
            .write_document(
                &SourceDocument {
                    entry_id: DOC_A.to_owned(),
                    bytes: "# Alpha\n\nCommitted receipt.\n".to_owned(),
                },
                None,
                "committed-doc-1",
            )
            .await,
        "writer write doc",
    );
    let expected = expect_ok(
        writer_mind
            .document_write_receipt("committed-doc-1", None)
            .await,
        "writer committed receipt",
    );
    let expected_digest = expected
        .request_digest
        .clone()
        .expect("committed receipt has digest");
    assert!(matches!(
        expected.receipt,
        mindcore_runtime::spoke::entry::receipt::Receipt::Committed(_)
    ));

    // Seed an unsettled intent row (receipt = NULL) to verify ReadOnly refuses read-repair.
    let unsettled_targets = [mindcore_sqlite::entry::AdmittedTarget {
        collection: &collection,
        entry_id: "spec.unsettled",
        operation: mindcore_sqlite::entry::TargetOperation::Create,
    }];
    expect_ok(
        mindcore_sqlite::entry::insert_intent(
            &writer_db.connection,
            &mindcore_sqlite::entry::NewIntent {
                collection: &collection,
                principal_id: OWNER,
                request_id: "unsettled-doc-1",
                session_id: "sess-ro-test",
                request_digest: &"0".repeat(64),
                tool: "knowledge.put",
                compiler: "test",
                targets: &unsettled_targets,
                dependencies: &[],
                lease_expires_at: "2026-12-25T00:00:00Z",
            },
        )
        .await,
        "insert unsettled intent",
    );

    // Also record one lineage entry so ReadOnlyStore::lineage returning Some(record) is proved.
    let lineage_record = mindcore_spi::knowledge::LineageRecord {
        operation_id: "op-ro-lineage".to_owned(),
        bindings: vec![mindcore_spi::knowledge::LineageBinding {
            document: DocumentRef {
                collection: collection.clone(),
                entry_id: DOC_A.to_owned(),
            },
            from_section: "alpha".to_owned(),
            to_section: "beta".to_owned(),
            kind: mindcore_spi::knowledge::LineageKind::Move,
            target: Some(DocumentRef {
                collection: collection.clone(),
                entry_id: DOC_B.to_owned(),
            }),
        }],
    };
    mindcore_spi::knowledge::DocumentStore::write_lineage(
        expect_ok(writer_repos.for_tenant(TENANT).await, "writer store").as_ref(),
        &lineage_record,
    )
    .await
    .expect("write lineage record");

    let git_dir = writer_db.directory.join("knowledge.git");
    let before_snap = snapshot_tree(&git_dir);

    // Close writer so a ReadOnly opener can run cleanly in-process.
    drop(writer_mind);
    drop(writer_store);
    drop(writer_repos);
    writer_db.connection.close().await.expect("close writer db");
    drop(writer_auth);

    let ro_auth = Arc::new(expect_ok(
        TenantAuthorities::open_with_mode(root, OpenMode::ReadOnly).await,
        "ro open",
    ));
    let ro_db = expect_ok(ro_auth.for_tenant(TENANT).await, "ro tenant");
    assert_eq!(ro_db.access_mode(), AccessMode::ReadOnly);
    let ro_repos = Arc::new(TenantRepos::new(Arc::clone(&ro_auth)));
    let ro_store = MindStore::from_tenant(&ro_db, HostServices::single_threaded());
    let ro_mind = expect_ok(
        Mind::open_authenticated(&ro_store, principal(), created.id.as_str(), &ro_repos).await,
        "ro open mind",
    );

    // ReadOnlyStore::lineage returns the committed lineage record without writing.
    let ro_view = expect_ok(
        ro_repos.for_tenant_read_only(TENANT).await,
        "ro view for lineage",
    )
    .expect("knowledge.git exists");
    assert_eq!(
        ro_view.lineage("op-ro-lineage").expect("read lineage"),
        Some(lineage_record)
    );

    // 0. Pure SQLite writes are also rejected on strict OpenMode::ReadOnly.
    expect_ro_secondary(
        ro_mind
            .capture(&Capture {
                subject: SUBJECT,
                context: None,
                content: &json!({ "text": "blocked on strict read_only" }),
                occurred_at: None,
                kind_hint: None,
                idempotency_key: "cap-strict-ro",
                extensions: None,
            })
            .await,
        "strict read_only capture",
    );
    expect_ro_secondary(
        ro_mind
            .knowledge_supersede("ke.alpha", 1, "ke.ro", "ks-strict-ro")
            .await,
        "strict read_only knowledge_supersede",
    );
    expect_ro_secondary(
        ro_mind
            .knowledge_revoke("ke.alpha", Some(1), "kr-strict-ro")
            .await,
        "strict read_only knowledge_revoke",
    );

    // 1. Unseen request id -> Unknown, zero writes.
    let unseen = expect_ok(
        ro_mind.document_write_receipt("never-seen", None).await,
        "ro unseen receipt",
    );
    assert_eq!(
        unseen.receipt,
        mindcore_runtime::spoke::entry::receipt::Receipt::Unknown
    );
    assert!(!unseen.written);
    assert!(unseen.request_digest.is_none());

    // 2. Persisted committed receipt -> exact receipt, written == false, zero writes.
    let got = expect_ok(
        ro_mind
            .document_write_receipt("committed-doc-1", Some(&expected_digest))
            .await,
        "ro committed receipt",
    );
    assert_eq!(got.receipt, expected.receipt);
    assert!(!got.written);
    assert_eq!(
        got.request_digest.as_deref(),
        Some(expected_digest.as_str())
    );

    // 3. Mismatched digest on persisted receipt -> digest mismatch reject (not READ_ONLY_SECONDARY).
    match ro_mind
        .document_write_receipt("committed-doc-1", Some(&"f".repeat(64)))
        .await
    {
        SpokeResult::Reject(reject) => assert!(
            !is_read_only_secondary(&reject),
            "digest mismatch must not be reported as READ_ONLY_SECONDARY: {reject:?}"
        ),
        SpokeResult::Ok(_) => panic!("mismatched digest must reject"),
    }

    // 4. Unsettled intent row -> READ_ONLY_SECONDARY (never fabricate Unknown).
    expect_ro_secondary(
        ro_mind
            .document_write_receipt("unsettled-doc-1", None)
            .await,
        "ro unsettled receipt",
    );

    assert_eq!(
        before_snap,
        snapshot_tree(&git_dir),
        "read-only write_receipt lookups must perform zero Git writes"
    );
}

fn principal_for(id: &str) -> Principal {
    serde_json::from_value(json!({
        "principal_id": id,
        "extensions": { "mindcore": { "tenant": TENANT } },
    }))
    .expect("valid principal")
}

fn capture_ext(key: &str, text: &str) -> serde_json::Value {
    json!({
        "mindcore": {
            "source_id": format!("docs/{key}"),
            "quote_span": { "start": 0, "end": text.len() },
        }
    })
}

async fn recalled_texts(mind: &Mind, subject: &str) -> Vec<String> {
    let selection = json!({ "mode": "subject_all" });
    let page = expect_ok(
        mind.recall(&Recall {
            subject,
            selection: &selection,
            max_items: 50,
            max_bytes: None,
            query: None,
            cursor: None,
        })
        .await,
        "recall",
    );
    let body = serde_json::to_value(&page).expect("serialize recall");
    body["records"]
        .as_array()
        .expect("records array")
        .iter()
        .filter_map(|r| r["content"]["text"].as_str().map(str::to_owned))
        .collect()
}

async fn recall_context_contains(mind: &Mind, subject: &str, needle: &str) -> bool {
    let selection = json!({ "mode": "subject_all" });
    let pack = expect_ok(
        mind.recall_context(
            &Recall {
                subject,
                selection: &selection,
                max_items: 50,
                max_bytes: None,
                query: None,
                cursor: None,
            },
            std::num::NonZeroUsize::new(4096).expect("nonzero budget"),
        )
        .await,
        "recall_context",
    );
    pack.records.iter().any(|record| {
        let rendered = serde_json::to_string(record).expect("serialize retained record");
        rendered.contains(needle)
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_process_option2a_pure_sqlite_review_and_dismiss() {
    match std::env::var("MINDCORE_OPT2A_ROLE").ok().as_deref() {
        Some("proc_b") => {
            run_option2a_proc_b().await;
            return;
        }
        Some("proc_c") => {
            run_option2a_proc_c().await;
            return;
        }
        _ => {}
    }

    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    let journal_root = temp.path().join("journal");
    std::fs::create_dir_all(&journal_root).expect("create journal root");

    // Process A (ReadWrite, NO journal_publisher).
    let authorities = Arc::new(expect_ok(
        TenantAuthorities::open(root.clone()).await,
        "proc A open",
    ));
    let db = expect_ok(authorities.for_tenant(TENANT).await, "proc A tenant");
    assert_eq!(db.access_mode(), AccessMode::ReadWrite);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    let store = MindStore::from_tenant(&db, HostServices::single_threaded());

    let created = expect_ok(
        minds::create(
            &store,
            &CreateMind {
                mind_id: None,
                display_name: Some("Option2a".to_owned()),
                owner: CallerId::new(OWNER),
            },
        )
        .await,
        "create mind",
    );
    let mind_id = created.id.as_str().to_owned();
    let mind_a = expect_ok(
        Mind::open_authenticated(&store, principal(), &mind_id, &repos).await,
        "open proc A mind without publisher",
    );
    let ensure_req: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": mind_id,
        "subject_id": SUBJECT,
    }))
    .expect("ensure req");
    expect_ok(mind_a.ensure_subject(&ensure_req).await, "ensure subject");

    // Grant a non-review principal (capture + recall only) to test concealment on review/dismiss.
    let grant_non_reviewer: MemoryGrantsGrantRequest = serde_json::from_value(json!({
        "space_id": mind_id,
        "principal_id": "caller_capturer",
        "capabilities": ["capture", "recall"],
        "context_ids": [],
        "shared_access": true,
        "idempotency_key": "grant-capturer-only",
    }))
    .expect("grant req");
    expect_ok(
        mind_a.issue_grant(&grant_non_reviewer).await,
        "issue non-review grant",
    );

    // Grant a separate ungranted check is done with principal "caller_outsider" (no grants at all).

    // Proc A captures two candidates (one for Proc B to promote, one for Proc B to dismiss).
    let a_promote_text = "alpha promoted by proc B";
    let a_promote_ext = capture_ext("opt2a-a-promote", a_promote_text);
    let a_promote_cap = expect_ok(
        mind_a
            .capture(&Capture {
                subject: SUBJECT,
                context: None,
                content: &json!({ "text": a_promote_text }),
                occurred_at: None,
                kind_hint: None,
                idempotency_key: "opt2a-a-promote",
                extensions: Some(&a_promote_ext),
            })
            .await,
        "proc A capture promote candidate",
    );
    let a_promote_cid = serde_json::to_value(&a_promote_cap).expect("cap json")["result"]
        ["candidate_ids"][0]
        .as_str()
        .expect("a_promote_cid")
        .to_owned();

    let a_dismiss_text = "alpha dismissed by proc B";
    let a_dismiss_ext = capture_ext("opt2a-a-dismiss", a_dismiss_text);
    let a_dismiss_cap = expect_ok(
        mind_a
            .capture(&Capture {
                subject: SUBJECT,
                context: None,
                content: &json!({ "text": a_dismiss_text }),
                occurred_at: None,
                kind_hint: None,
                idempotency_key: "opt2a-a-dismiss",
                extensions: Some(&a_dismiss_ext),
            })
            .await,
        "proc A capture dismiss candidate",
    );
    let a_dismiss_cid = serde_json::to_value(&a_dismiss_cap).expect("cap json")["result"]
        ["candidate_ids"][0]
        .as_str()
        .expect("a_dismiss_cid")
        .to_owned();

    // Pending candidates MUST be invisible to recall and recall_context before review.
    let initial_texts = recalled_texts(&mind_a, SUBJECT).await;
    assert!(
        initial_texts.is_empty(),
        "pending candidates must be invisible to recall before review: {initial_texts:?}"
    );
    assert!(
        !recall_context_contains(&mind_a, SUBJECT, a_promote_text).await,
        "pending candidate must be invisible to recall_context before review"
    );

    // Spawn Proc C (SharedSqlite WITH journal_dir) — must still refuse READ_ONLY_SECONDARY.
    let exe = std::env::current_exe().expect("current_exe");
    let proc_c = Command::new(&exe)
        .args([
            "--exact",
            "cross_process_option2a_pure_sqlite_review_and_dismiss",
            "--nocapture",
        ])
        .env("MINDCORE_OPT2A_ROLE", "proc_c")
        .env("MINDCORE_OPT2A_ROOT", &root)
        .env("MINDCORE_OPT2A_JOURNAL", &journal_root)
        .env("MINDCORE_OPT2A_MIND", &mind_id)
        .env("MINDCORE_OPT2A_CID", &a_promote_cid)
        .status()
        .expect("run proc_c");
    assert!(proc_c.success(), "proc_c failed: {proc_c}");

    // Spawn Proc B (SharedSqlite, NO journal_dir).
    let mut proc_b = Command::new(&exe)
        .args([
            "--exact",
            "cross_process_option2a_pure_sqlite_review_and_dismiss",
            "--nocapture",
        ])
        .env("MINDCORE_OPT2A_ROLE", "proc_b")
        .env("MINDCORE_OPT2A_ROOT", &root)
        .env("MINDCORE_OPT2A_MIND", &mind_id)
        .env("MINDCORE_OPT2A_PROMOTE_CID", &a_promote_cid)
        .env("MINDCORE_OPT2A_DISMISS_CID", &a_dismiss_cid)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn proc_b");

    let mut b_out = BufReader::new(proc_b.stdout.take().expect("proc_b stdout"));
    let mut b_in = proc_b.stdin.take().expect("proc_b stdin");

    let mut line = String::new();
    let mut b_promote_cid = String::new();
    let mut b_dismiss_cid = String::new();
    while b_out.read_line(&mut line).expect("read proc_b") > 0 {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("B_CIDS:") {
            let mut parts = rest.split(',');
            b_promote_cid = parts.next().expect("b_promote_cid").to_owned();
            b_dismiss_cid = parts.next().expect("b_dismiss_cid").to_owned();
            break;
        }
        line.clear();
    }
    assert!(!b_promote_cid.is_empty() && !b_dismiss_cid.is_empty());

    // Proc A sees Proc B's promoted record immediately, does NOT see dismissed or pending records.
    let texts_a = recalled_texts(&mind_a, SUBJECT).await;
    assert!(
        texts_a.iter().any(|t| t == a_promote_text),
        "proc A must see record promoted by proc B: {texts_a:?}"
    );
    assert!(
        !texts_a.iter().any(|t| t == a_dismiss_text),
        "dismissed candidate must stay invisible: {texts_a:?}"
    );
    assert!(
        !texts_a.iter().any(|t| t == "beta promoted by proc A"),
        "proc B's pending candidate must stay invisible to proc A before review: {texts_a:?}"
    );
    assert!(
        recall_context_contains(&mind_a, SUBJECT, a_promote_text).await,
        "proc A recall_context must include record promoted by proc B"
    );
    assert!(
        !recall_context_contains(&mind_a, SUBJECT, "beta promoted by proc A").await,
        "proc A recall_context must not include proc B's pending candidate"
    );

    // Proc A (ReadWrite, no journal_dir) promotes and dismisses Proc B's candidates.
    let promote: Decision = serde_json::from_value(json!({ "action": "promote" })).expect("dec");
    let rev_a = expect_ok(
        mind_a
            .review(&b_promote_cid, &promote, "opt2a-rev-b-promote")
            .await,
        "proc A pure-SQLite review(promote) of proc B candidate",
    );
    assert_eq!(
        serde_json::to_value(&rev_a).expect("rev_a json")["status"],
        "committed"
    );
    let dis_req: MemoryCandidatesDismissRequest = serde_json::from_value(json!({
        "space_id": mind_id,
        "candidate_id": b_dismiss_cid,
        "expected_revision": 1,
        "idempotency_key": "opt2a-dis-b-dismiss",
    }))
    .expect("dismiss req");
    let dis_a = expect_ok(
        mind_a.dismiss_candidate(&dis_req).await,
        "proc A pure-SQLite dismiss_candidate of proc B candidate",
    );
    assert_eq!(
        serde_json::to_value(&dis_a).expect("dis_a json")["status"],
        "committed"
    );

    // Tell Proc B to verify it recalls Proc A's promoted record immediately.
    writeln!(b_in, "VERIFY").expect("send VERIFY");
    b_in.flush().expect("flush");
    drop(b_in);
    let status = proc_b.wait().expect("wait proc_b");
    assert!(status.success(), "proc_b failed: {status}");

    // Zero pending journal intents remain in SQLite.
    let pending_intents: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_journal WHERE state = 'pending'")
            .fetch_one(&mut *db.connection.acquire().await.expect("conn"))
            .await
            .expect("count pending intents");
    assert_eq!(
        pending_intents, 0,
        "pure-SQLite review/dismiss must leave zero pending intents"
    );

    // Release writer lock and confirm OpenMode::ReadOnly (no journal_dir) still refuses.
    drop(mind_a);
    drop(store);
    drop(repos);
    db.connection.close().await.expect("close proc A db");
    drop(authorities);

    let ro_auth = Arc::new(expect_ok(
        TenantAuthorities::open_with_mode(root, OpenMode::ReadOnly).await,
        "ro open",
    ));
    let ro_db = expect_ok(ro_auth.for_tenant(TENANT).await, "ro tenant");
    assert_eq!(ro_db.access_mode(), AccessMode::ReadOnly);
    let ro_repos = Arc::new(TenantRepos::new(Arc::clone(&ro_auth)));
    let ro_store = MindStore::from_tenant(&ro_db, HostServices::single_threaded());
    let ro_mind = expect_ok(
        Mind::open_authenticated(&ro_store, principal(), &mind_id, &ro_repos).await,
        "ro open mind without publisher",
    );
    expect_ro_secondary(
        ro_mind
            .review(&a_promote_cid, &promote, "opt2a-ro-rev")
            .await,
        "ReadOnly review without publisher",
    );
    expect_ro_secondary(
        ro_mind
            .review_with_receipt(&a_promote_cid, &promote, "opt2a-ro-rev-rcpt")
            .await,
        "ReadOnly review_with_receipt without publisher",
    );
    let ro_dis_req: MemoryCandidatesDismissRequest = serde_json::from_value(json!({
        "space_id": mind_id,
        "candidate_id": a_dismiss_cid,
        "expected_revision": 1,
        "idempotency_key": "opt2a-ro-dis",
    }))
    .expect("ro dismiss req");
    expect_ro_secondary(
        ro_mind.dismiss_candidate(&ro_dis_req).await,
        "ReadOnly dismiss_candidate without publisher",
    );
}

async fn run_option2a_proc_c() {
    let root = PathBuf::from(std::env::var("MINDCORE_OPT2A_ROOT").expect("root env"));
    let journal_root = PathBuf::from(std::env::var("MINDCORE_OPT2A_JOURNAL").expect("journal env"));
    let mind_id = std::env::var("MINDCORE_OPT2A_MIND").expect("mind env");
    let cid = std::env::var("MINDCORE_OPT2A_CID").expect("cid env");

    let authorities = Arc::new(expect_ok(
        TenantAuthorities::open_with_mode(root, OpenMode::Auto).await,
        "proc C auto open",
    ));
    let db = expect_ok(authorities.for_tenant(TENANT).await, "proc C tenant");
    assert_eq!(db.access_mode(), AccessMode::SharedSqlite);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    let store = MindStore::from_tenant(&db, HostServices::single_threaded());

    let mind_c = expect_ok(
        Mind::open_authenticated(&store, principal(), &mind_id, &repos).await,
        "proc C open mind",
    )
    .with_journal_publisher(journal_dir(journal_root));
    assert_eq!(mind_c.access_mode(), AccessMode::SharedSqlite);

    let promote: Decision = serde_json::from_value(json!({ "action": "promote" })).expect("dec");
    expect_ro_secondary(
        mind_c.review(&cid, &promote, "opt2a-c-rev").await,
        "proc C SharedSqlite with journal_dir review",
    );
    expect_ro_secondary(
        mind_c
            .review_with_receipt(&cid, &promote, "opt2a-c-rev-rcpt")
            .await,
        "proc C SharedSqlite with journal_dir review_with_receipt",
    );
    let dis_req: MemoryCandidatesDismissRequest = serde_json::from_value(json!({
        "space_id": mind_id,
        "candidate_id": cid,
        "expected_revision": 1,
        "idempotency_key": "opt2a-c-dis",
    }))
    .expect("dismiss req");
    expect_ro_secondary(
        mind_c.dismiss_candidate(&dis_req).await,
        "proc C SharedSqlite with journal_dir dismiss_candidate",
    );
}

async fn run_option2a_proc_b() {
    let root = PathBuf::from(std::env::var("MINDCORE_OPT2A_ROOT").expect("root env"));
    let mind_id = std::env::var("MINDCORE_OPT2A_MIND").expect("mind env");
    let a_promote_cid = std::env::var("MINDCORE_OPT2A_PROMOTE_CID").expect("promote cid");
    let a_dismiss_cid = std::env::var("MINDCORE_OPT2A_DISMISS_CID").expect("dismiss cid");

    let authorities = Arc::new(expect_ok(
        TenantAuthorities::open_with_mode(root, OpenMode::Auto).await,
        "proc B auto open",
    ));
    let db = expect_ok(authorities.for_tenant(TENANT).await, "proc B tenant");
    assert_eq!(db.access_mode(), AccessMode::SharedSqlite);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    let store = MindStore::from_tenant(&db, HostServices::single_threaded());

    // 1. Ungranted caller cannot open Mind (NOT_FOUND) and even a raw Mind::open cannot review.
    let promote: Decision = serde_json::from_value(json!({ "action": "promote" })).expect("dec");
    let ungranted_open =
        Mind::open_authenticated(&store, principal_for("caller_outsider"), &mind_id, &repos).await;
    assert!(
        matches!(ungranted_open, SpokeResult::Reject(ref r) if r.code == SpokeRejectCode::NotFound),
        "outsider without live grant must not open mind"
    );

    // 2. Live caller with only capture+recall (NO review grant) is refused on review & dismiss.
    let capturer_mind = expect_ok(
        Mind::open_authenticated(&store, principal_for("caller_capturer"), &mind_id, &repos).await,
        "capturer open mind",
    );
    match capturer_mind
        .review(&a_promote_cid, &promote, "opt2a-capturer-rev")
        .await
    {
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                SpokeRejectCode::NotFound,
                "caller without review grant must be concealed as NotFound: {reject:?}"
            );
        }
        SpokeResult::Ok(_) => panic!("caller without review grant must not review"),
    }
    let capturer_dis: MemoryCandidatesDismissRequest = serde_json::from_value(json!({
        "space_id": mind_id,
        "candidate_id": a_dismiss_cid,
        "expected_revision": 1,
        "idempotency_key": "opt2a-capturer-dis",
    }))
    .expect("dismiss req");
    match capturer_mind.dismiss_candidate(&capturer_dis).await {
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                SpokeRejectCode::NotFound,
                "caller without review grant must be concealed as NotFound on dismiss: {reject:?}"
            );
        }
        SpokeResult::Ok(_) => panic!("caller without review grant must not dismiss"),
    }

    // 3. Authorized owner in Proc B (SharedSqlite, NO journal_dir).
    let mind_b = expect_ok(
        Mind::open_authenticated(&store, principal(), &mind_id, &repos).await,
        "proc B open mind without publisher",
    );
    assert_eq!(mind_b.access_mode(), AccessMode::SharedSqlite);

    // Pending candidates from Proc A are invisible before review.
    let before = recalled_texts(&mind_b, SUBJECT).await;
    assert!(
        before.is_empty(),
        "proc B must not recall pending candidates before review: {before:?}"
    );
    assert!(
        !recall_context_contains(&mind_b, SUBJECT, "alpha promoted by proc B").await,
        "proc B recall_context must not include pending candidate"
    );

    // Review(promote) + idempotent replay on pure SQLite under SharedSqlite.
    let outcome = expect_ok(
        mind_b
            .review_with_receipt(&a_promote_cid, &promote, "opt2a-rev-a-promote")
            .await,
        "proc B pure-SQLite review_with_receipt",
    );
    assert!(!outcome.replayed, "first review must not report replayed");
    assert_eq!(
        serde_json::to_value(&outcome.response).expect("resp")["status"],
        "committed"
    );
    let replay = expect_ok(
        mind_b
            .review_with_receipt(&a_promote_cid, &promote, "opt2a-rev-a-promote")
            .await,
        "proc B pure-SQLite review replay",
    );
    assert!(replay.replayed, "duplicate review key must replay");
    assert_eq!(
        replay.receipt.receipt_id, outcome.receipt.receipt_id,
        "replay must return identical receipt"
    );

    // Dismiss Proc A's dismiss candidate on pure SQLite under SharedSqlite.
    let dis_req: MemoryCandidatesDismissRequest = serde_json::from_value(json!({
        "space_id": mind_id,
        "candidate_id": a_dismiss_cid,
        "expected_revision": 1,
        "idempotency_key": "opt2a-dis-a-dismiss",
    }))
    .expect("dismiss req");
    let dis_resp = expect_ok(
        mind_b.dismiss_candidate(&dis_req).await,
        "proc B pure-SQLite dismiss_candidate",
    );
    assert_eq!(
        serde_json::to_value(&dis_resp).expect("dis json")["status"],
        "committed"
    );

    // Capture two candidates in Proc B for Proc A to review/dismiss.
    let b_promote_text = "beta promoted by proc A";
    let b_promote_ext = capture_ext("opt2a-b-promote", b_promote_text);
    let b_promote_cap = expect_ok(
        mind_b
            .capture(&Capture {
                subject: SUBJECT,
                context: None,
                content: &json!({ "text": b_promote_text }),
                occurred_at: None,
                kind_hint: None,
                idempotency_key: "opt2a-b-promote",
                extensions: Some(&b_promote_ext),
            })
            .await,
        "proc B capture promote candidate",
    );
    let b_promote_cid = serde_json::to_value(&b_promote_cap).expect("cap json")["result"]
        ["candidate_ids"][0]
        .as_str()
        .expect("b_promote_cid")
        .to_owned();

    let b_dismiss_text = "beta dismissed by proc A";
    let b_dismiss_ext = capture_ext("opt2a-b-dismiss", b_dismiss_text);
    let b_dismiss_cap = expect_ok(
        mind_b
            .capture(&Capture {
                subject: SUBJECT,
                context: None,
                content: &json!({ "text": b_dismiss_text }),
                occurred_at: None,
                kind_hint: None,
                idempotency_key: "opt2a-b-dismiss",
                extensions: Some(&b_dismiss_ext),
            })
            .await,
        "proc B capture dismiss candidate",
    );
    let b_dismiss_cid = serde_json::to_value(&b_dismiss_cap).expect("cap json")["result"]
        ["candidate_ids"][0]
        .as_str()
        .expect("b_dismiss_cid")
        .to_owned();

    println!("B_CIDS:{b_promote_cid},{b_dismiss_cid}");
    std::io::stdout().flush().expect("flush B_CIDS");

    let mut line = String::new();
    std::io::stdin().read_line(&mut line).expect("read VERIFY");
    assert_eq!(line.trim(), "VERIFY");

    let texts_b = recalled_texts(&mind_b, SUBJECT).await;
    assert!(
        texts_b.iter().any(|t| t == b_promote_text),
        "proc B must immediately recall record promoted by proc A: {texts_b:?}"
    );
    assert!(
        texts_b.iter().any(|t| t == "alpha promoted by proc B"),
        "proc B must recall its own promoted record: {texts_b:?}"
    );
    assert!(
        !texts_b.iter().any(|t| t == b_dismiss_text),
        "dismissed candidate must stay invisible to proc B: {texts_b:?}"
    );
    assert!(
        recall_context_contains(&mind_b, SUBJECT, b_promote_text).await,
        "proc B recall_context must include record promoted by proc A"
    );

    // 4. Revoke a dedicated reviewer's grant and verify the ALREADY-OPEN handle refuses NOT_AUTHORIZED.
    let grant_temp: MemoryGrantsGrantRequest = serde_json::from_value(json!({
        "space_id": mind_id,
        "principal_id": "caller_revoked_reviewer",
        "capabilities": ["review", "records_write"],
        "context_ids": [],
        "shared_access": true,
        "idempotency_key": "grant-temp-reviewer",
    }))
    .expect("grant temp");
    let granted = expect_ok(mind_b.issue_grant(&grant_temp).await, "issue temp grant");
    let grant_id = serde_json::to_value(&granted).expect("granted")["result"]["grant_id"]
        .as_str()
        .expect("grant_id")
        .to_owned();
    let temp_mind = expect_ok(
        Mind::open_authenticated(
            &store,
            principal_for("caller_revoked_reviewer"),
            &mind_id,
            &repos,
        )
        .await,
        "open temp reviewer handle",
    );
    let revoke_temp: MemoryGrantsRevokeRequest = serde_json::from_value(json!({
        "space_id": mind_id,
        "grant_id": grant_id,
        "expected_revision": 1,
        "idempotency_key": "revoke-temp-reviewer",
    }))
    .expect("revoke temp");
    expect_ok(mind_b.revoke_grant(&revoke_temp).await, "revoke temp grant");

    match temp_mind
        .review(&a_promote_cid, &promote, "opt2a-revoked-rev")
        .await
    {
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                SpokeRejectCode::NotAuthorized,
                "revoked reviewer handle must refuse NOT_AUTHORIZED on review: {reject:?}"
            );
        }
        SpokeResult::Ok(_) => panic!("revoked reviewer must not review"),
    }
    let revoked_dis: MemoryCandidatesDismissRequest = serde_json::from_value(json!({
        "space_id": mind_id,
        "candidate_id": a_dismiss_cid,
        "expected_revision": 1,
        "idempotency_key": "opt2a-revoked-dis",
    }))
    .expect("revoked dismiss req");
    match temp_mind.dismiss_candidate(&revoked_dis).await {
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                SpokeRejectCode::NotAuthorized,
                "revoked reviewer handle must refuse NOT_AUTHORIZED on dismiss: {reject:?}"
            );
        }
        SpokeResult::Ok(_) => panic!("revoked reviewer must not dismiss"),
    }
}
