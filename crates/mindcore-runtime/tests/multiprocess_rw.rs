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
use mindcore_runtime::ingest::{SourceDocument, SourceDocumentInput};
use mindcore_runtime::minds::{self, CreateMind, ProfileInput};
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_runtime::{
    activation, is_read_only_secondary, AccessMode, Capture, Deliberation, DocumentRef,
    HostServices, KnowledgeEntry, Mind, MindStore, OpenMode, Principal, SpokeReject, SpokeResult,
    TenantAuthorities, READ_ONLY_SECONDARY,
};
use mindcore_runtime::{
    MemoryCandidatesDismissRequest, MemoryGrantsGrantRequest, MemoryRecordsCreateRequest,
    MemoryRecordsGetRequest, MemoryRecordsListRequest, MemorySpacesFreezeRequest,
    MemorySpacesUnfreezeRequest, MemorySubjectsEnsureRequest,
};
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

#[tokio::test]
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

    // Spawn Process B (Secondary) while Process A holds the writer lock!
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

    // Wait until secondary finishes its read-only phase + READ_ONLY_SECONDARY refusal checks.
    let mut line = String::new();
    loop {
        line.clear();
        let n = child_stdout.read_line(&mut line).expect("read child line");
        assert!(n > 0, "child exited before READY_TO_PROMOTE");
        if line.trim() == "READY_TO_PROMOTE" {
            break;
        }
    }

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
    match std::env::var("MINDCORE_MP_KILL_ROLE").ok().as_deref() {
        Some("writer") => {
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
        _ => {}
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
    assert_eq!(db.access_mode(), AccessMode::ReadOnly);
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
    assert_eq!(db.access_mode(), AccessMode::ReadOnly);

    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    let store = MindStore::from_tenant(&db, HostServices::single_threaded());
    assert_eq!(store.access_mode(), AccessMode::ReadOnly);

    let caller = CallerId::new(OWNER);
    let mind_id = MindId::new(&mind_id_str);

    // 1. Read paths work and observe Process A's committed writes.
    let listed = expect_ok(minds::list(&store, &caller).await, "list minds");
    assert!(listed.iter().any(|m| m.id.as_str() == mind_id_str));
    let _got_mind = expect_ok(minds::get(&store, &caller, &mind_id).await, "get mind");

    let mind = expect_ok(
        Mind::open_authenticated(&store, principal(), &mind_id_str, &repos).await,
        "open authenticated mind read-only",
    )
    .with_journal_publisher(|_| Ok(()));
    assert_eq!(mind.access_mode(), AccessMode::ReadOnly);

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
    expect_ro_secondary(
        mind.capture(&Capture {
            subject: SUBJECT,
            context: None,
            content: &json!({ "text": "blocked capture" }),
            occurred_at: None,
            kind_hint: None,
            idempotency_key: "cap-ro-1",
            extensions: None,
        })
        .await,
        "mind.capture",
    );
    expect_ro_secondary(
        mind.create_record(&record_create(&mind_id_str, "rec-ro-1", "blocked"))
            .await,
        "mind.create_record",
    );
    let grant_req: MemoryGrantsGrantRequest = serde_json::from_value(json!({
        "space_id": mind_id_str,
        "principal_id": "caller_bob",
        "capabilities": ["knowledge_read"],
        "context_ids": [],
        "shared_access": false,
        "idempotency_key": "grant-ro-1",
    }))
    .expect("grant req");
    expect_ro_secondary(mind.issue_grant(&grant_req).await, "mind.issue_grant");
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
        })
        .await,
        "mind.deliberate",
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
    assert_eq!(db.access_mode(), AccessMode::ReadOnly);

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
