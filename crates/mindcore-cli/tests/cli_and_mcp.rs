use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use clap::CommandFactory;
use mindcore_base::boundary::CallerId;
use mindcore_cli::cli::Cli;
use mindcore_cli::mcp;
use mindcore_cli::meta::{ADMIN_MCP_TOOLS, ALL_ENV_VARS, DEFAULT_MCP_TOOLS};
use mindcore_runtime::ingest::SourceDocument;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    activation, HostServices, MemorySubjectsEnsureRequest, Mind, MindStore, Principal, SpokeResult,
    TenantAuthorities, TenantRepos,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const TENANT: &str = "acme";
const OWNER: &str = "agent_pm";
const SUBJECT: &str = "subj_project";
const DOC_ID: &str = "spec.policy";
const DOC_BYTES: &str = "# Policy\n\nConcurrent WAL reads stay lock-free.\n";

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_mindcore"))
}

fn expect_ok<T>(result: SpokeResult<T>, ctx: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{ctx}: unexpected reject: {reject:?}"),
    }
}

struct SeededAuthority {
    _temp: TempDir,
    root: PathBuf,
    mind_id: String,
    journal_dir: PathBuf,
}

fn seed_authority() -> SeededAuthority {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let journal = temp.path().join("journal");
    std::fs::create_dir_all(&journal).expect("create journal dir");

    let mind_id = futures_executor::block_on(async {
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(root.clone()).await,
            "open authorities",
        ));
        let db = expect_ok(authorities.for_tenant(TENANT).await, "open tenant");
        expect_ok(activation::activate(&db.connection).await, "activate");
        let services = HostServices::single_threaded();
        let repos = Arc::new(
            TenantRepos::new(Arc::clone(&authorities)).with_host_services(services.clone()),
        );
        let store = MindStore::from_tenant(&db, services);

        let created = expect_ok(
            minds::create(
                &store,
                &CreateMind {
                    mind_id: None,
                    display_name: Some("CLI Test Mind".to_owned()),
                    owner: CallerId::new(OWNER),
                },
            )
            .await,
            "create mind",
        );

        let principal: Principal = serde_json::from_value(json!({
            "principal_id": OWNER,
            "extensions": { "mindcore": { "tenant": TENANT } }
        }))
        .expect("principal");

        let mind = expect_ok(
            Mind::open_authenticated(&store, principal, created.id.as_str(), &repos).await,
            "open mind",
        );

        let ensure_req: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
            "space_id": created.id.as_str(),
            "subject_id": SUBJECT,
        }))
        .expect("ensure req");
        expect_ok(mind.ensure_subject(&ensure_req).await, "ensure subject");

        expect_ok(
            mind.write_document(
                &SourceDocument {
                    entry_id: DOC_ID.to_owned(),
                    bytes: DOC_BYTES.to_owned(),
                },
                None,
                "seed-doc-1",
            )
            .await,
            "write document",
        );

        let id = created.id.as_str().to_owned();
        drop(mind);
        drop(store);
        drop(repos);
        db.connection.close().await.expect("close db");
        drop(authorities);
        id
    });

    SeededAuthority {
        _temp: temp,
        root,
        mind_id,
        journal_dir: journal,
    }
}

fn collect_subcommands(cmd: &clap::Command, prefix: &str, out: &mut Vec<String>) {
    for sub in cmd.get_subcommands() {
        let name = sub.get_name();
        if name == "help" {
            continue;
        }
        let full = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix} {name}")
        };
        out.push(full.clone());
        collect_subcommands(sub, &full, out);
    }
}

fn collect_env_vars(cmd: &clap::Command, out: &mut BTreeSet<String>) {
    for arg in cmd.get_arguments() {
        if let Some(env) = arg.get_env() {
            out.insert(env.to_string_lossy().into_owned());
        }
    }
    for sub in cmd.get_subcommands() {
        collect_env_vars(sub, out);
    }
}

fn parse_json_stdout(output: &std::process::Output, ctx: &str) -> Value {
    assert!(
        output.status.success(),
        "{ctx} failed (status={:?}): stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "{ctx}: invalid JSON stdout ({err}): {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn assert_json_error(
    output: &std::process::Output,
    expected_exit: i32,
    expected_code: &str,
    ctx: &str,
) {
    assert_eq!(
        output.status.code(),
        Some(expected_exit),
        "{ctx}: wrong exit code; stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "{ctx}: stdout must be empty on error, got: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let err: Value = serde_json::from_slice(&output.stderr).unwrap_or_else(|e| {
        panic!(
            "{ctx}: stderr is not valid JSON ({e}): {}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    assert_eq!(
        err["code"].as_str(),
        Some(expected_code),
        "{ctx}: unexpected error payload: {err}"
    );
    assert!(err["message"].is_string(), "{ctx}: missing message: {err}");
    assert!(
        err.get("details").is_some(),
        "{ctx}: missing details field: {err}"
    );
}

#[test]
fn skill_flag_and_drift_guard() {
    let out = bin().arg("--skill").output().expect("run --skill");
    assert!(
        out.status.success(),
        "--skill failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let skill = String::from_utf8(out.stdout).expect("utf8 skill");
    assert!(!skill.trim().is_empty());

    // 1. Every registered CLI subcommand (including nested ones) must appear in SKILL.md.
    let cmd = Cli::command();
    let mut subcommands = Vec::new();
    collect_subcommands(&cmd, "", &mut subcommands);
    assert!(!subcommands.is_empty());
    for sub in &subcommands {
        assert!(
            skill.contains(sub),
            "SKILL.md is missing CLI subcommand '{sub}'"
        );
    }

    // 2. Every clap env var must match meta::ALL_ENV_VARS and appear in SKILL.md.
    let mut clap_envs = BTreeSet::new();
    collect_env_vars(&cmd, &mut clap_envs);
    let meta_envs: BTreeSet<String> = ALL_ENV_VARS.iter().map(|s| (*s).to_owned()).collect();
    assert_eq!(
        clap_envs, meta_envs,
        "clap env vars and meta::ALL_ENV_VARS drifted"
    );
    for env in &clap_envs {
        assert!(skill.contains(env), "SKILL.md is missing env var '{env}'");
    }

    // 3. Every MCP tool (default AND admin) from tool_registry() must match meta constants & appear in SKILL.md.
    let registry = mcp::tool_registry();
    let reg_default: Vec<&str> = registry
        .iter()
        .filter(|t| !t.admin_only)
        .map(|t| t.name)
        .collect();
    let reg_admin: Vec<&str> = registry
        .iter()
        .filter(|t| t.admin_only)
        .map(|t| t.name)
        .collect();
    assert_eq!(reg_default, DEFAULT_MCP_TOOLS);
    assert_eq!(reg_admin, ADMIN_MCP_TOOLS);
    assert_eq!(reg_default.len(), 10);
    assert_eq!(reg_admin.len(), 4);
    for spec in &registry {
        assert!(
            skill.contains(spec.name),
            "SKILL.md is missing MCP tool '{}'",
            spec.name
        );
    }
    assert!(
        !skill.contains("0.2.0-rc."),
        "SKILL.md must not contain scalar release version pins"
    );
}

#[test]
fn cli_error_codes_and_exit_codes() {
    // Missing required connection flags -> exit 2.
    let out = bin()
        .args(["status", "--json"])
        .output()
        .expect("run status");
    assert_json_error(&out, 2, "INVALID_INPUT", "missing flags");

    // Unknown flag with --json -> exit 2.
    let out = bin()
        .args(["--bogus-flag", "--json"])
        .output()
        .expect("run bogus");
    assert_json_error(&out, 2, "INVALID_INPUT", "unknown flag");

    // Missing authority root in read_only mode -> exit 4, creates nothing.
    let temp = TempDir::new().expect("tempdir");
    let missing = temp.path().join("nope");
    let out = bin()
        .args([
            "--authority-root",
            missing.to_str().unwrap(),
            "--tenant",
            TENANT,
            "--mind-id",
            "mind_missing",
            "--principal-id",
            OWNER,
            "--mode",
            "read_only",
            "--json",
            "status",
        ])
        .output()
        .expect("run missing ro");
    assert_json_error(&out, 4, "NOT_INITIALIZED", "missing root read_only");
    assert!(!missing.exists(), "read_only must not create missing root");

    // Admin subcommands without --allow-admin-writes -> exit 3.
    for args in [
        vec![
            "review",
            "--candidate-id",
            "c1",
            "--decision-json",
            r#"{"action":"promote"}"#,
            "--idempotency-key",
            "k1",
        ],
        vec![
            "knowledge",
            "put",
            "--entry-json",
            "{}",
            "--idempotency-key",
            "k1",
        ],
        vec!["adopt", "--request-json", "{}"],
        vec![
            "write-receipt",
            "--kind",
            "memory",
            "--operation",
            "memory.capture",
            "--idempotency-key",
            "k1",
        ],
    ] {
        let mut cmd = bin();
        cmd.args([
            "--authority-root",
            missing.to_str().unwrap(),
            "--tenant",
            TENANT,
            "--mind-id",
            "mind_x",
            "--principal-id",
            OWNER,
            "--json",
        ])
        .args(&args);
        let out = cmd.output().expect("run admin without flag");
        assert_json_error(
            &out,
            3,
            "ADMIN_WRITES_DISABLED",
            &format!("admin gate: {args:?}"),
        );
    }

    // Seeded authority for validation checks that happen after open.
    let seeded = seed_authority();
    let base_args = [
        "--authority-root",
        seeded.root.to_str().unwrap(),
        "--tenant",
        TENANT,
        "--mind-id",
        seeded.mind_id.as_str(),
        "--principal-id",
        OWNER,
        "--json",
    ];

    // knowledge_reserve rejected cleanly with exit 2 (not silently ignored).
    let out = bin()
        .args(base_args)
        .args([
            "recall-context",
            "--subject",
            SUBJECT,
            "--knowledge-reserve",
            "256",
        ])
        .output()
        .expect("run recall-context reserve");
    assert_json_error(&out, 2, "INVALID_INPUT", "knowledge_reserve pre-rebase");

    // capture missing source_id / quote_span -> exit 2.
    let out = bin()
        .args(base_args)
        .args([
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "hello",
            "--idempotency-key",
            "cap-no-anchor",
        ])
        .output()
        .expect("run capture missing anchor");
    assert_json_error(
        &out,
        2,
        "INVALID_INPUT",
        "capture missing source_id/quote_span",
    );

    // capture empty idempotency key -> exit 2.
    let out = bin()
        .args(base_args)
        .args([
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "hello",
            "--idempotency-key",
            "",
            "--source-id",
            "docs/a",
            "--quote-span",
            r#"{"byte_start":0,"byte_end":5}"#,
        ])
        .output()
        .expect("run capture empty key");
    assert_json_error(&out, 2, "INVALID_INPUT", "capture empty idempotency_key");
}

#[test]
fn cli_end_to_end_roundtrip() {
    let seeded = seed_authority();
    let base_env = [
        ("MINDCORE_AUTHORITY_ROOT", seeded.root.to_str().unwrap()),
        ("MINDCORE_JOURNAL_DIR", seeded.journal_dir.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_MIND_ID", seeded.mind_id.as_str()),
        ("MINDCORE_PRINCIPAL_ID", OWNER),
        ("MINDCORE_MODE", "auto"),
    ];

    // 1. status
    let out = bin()
        .envs(base_env)
        .args(["status", "--json"])
        .output()
        .expect("status");
    let st = parse_json_stdout(&out, "status");
    assert_eq!(st["tenant"], TENANT);
    assert_eq!(st["mind_id"], seeded.mind_id);
    assert_eq!(st["access_mode"], "read_write");
    assert_eq!(st["mind_status"], "active");

    // 2. capture + idempotent replay + conflict
    let cap_args = [
        "capture",
        "--subject",
        SUBJECT,
        "--content",
        "Concurrent WAL reads stay lock-free.",
        "--idempotency-key",
        "cap-e2e-1",
        "--source-id",
        DOC_ID,
        "--quote-span",
        r#"{"byte_start":10,"byte_end":48}"#,
        "--json",
    ];
    let first = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args(cap_args)
            .output()
            .expect("capture 1"),
        "capture 1",
    );
    assert_eq!(first["replayed"], false);
    assert!(first["receipt"]["receipt_id"].is_string());

    let replay = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args(cap_args)
            .output()
            .expect("capture replay"),
        "capture replay",
    );
    assert_eq!(replay["replayed"], true);
    assert_eq!(
        replay["receipt"]["receipt_id"],
        first["receipt"]["receipt_id"]
    );

    let conflict = bin()
        .envs(base_env)
        .args([
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "Different content under same key.",
            "--idempotency-key",
            "cap-e2e-1",
            "--source-id",
            DOC_ID,
            "--quote-span",
            r#"{"byte_start":10,"byte_end":48}"#,
            "--json",
        ])
        .output()
        .expect("capture conflict");
    assert_json_error(&conflict, 5, "IDEMPOTENCY_CONFLICT", "capture conflict");

    // 3. recall & recall-context
    let rec = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args(["recall", "--subject", SUBJECT, "--json"])
            .output()
            .expect("recall"),
        "recall",
    );
    assert!(rec.is_object());

    let pack = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "recall-context",
                "--subject",
                SUBJECT,
                "--query",
                "WAL",
                "--max-tokens",
                "1024",
                "--json",
            ])
            .output()
            .expect("recall-context"),
        "recall-context",
    );
    assert!(pack["records"].is_array());
    assert!(pack["knowledge"].is_array());
    assert!(pack["tokens_used"].is_u64());

    // 4. knowledge put (denied without flag, allowed with flag) -> list -> get
    let entry_json = json!({
        "entry_id": "ke.wal",
        "entry_type": "character",
        "canonical_name": "WAL Fact",
        "status": "confirmed",
        "schema_version": 1,
        "revision": 1,
        "body": {},
        "extensions": {},
        "modules": {},
        "source_anchor": {
            "schema_version": 1,
            "source_id": DOC_ID,
            "extensions": { "mindcore": {} }
        }
    })
    .to_string();

    let denied = bin()
        .envs(base_env)
        .args([
            "knowledge",
            "put",
            "--entry-json",
            &entry_json,
            "--idempotency-key",
            "ke-put-1",
            "--json",
        ])
        .output()
        .expect("knowledge put denied");
    assert_json_error(&denied, 3, "ADMIN_WRITES_DISABLED", "knowledge put denied");

    let put = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "knowledge",
                "put",
                "--entry-json",
                &entry_json,
                "--idempotency-key",
                "ke-put-1",
            ])
            .output()
            .expect("knowledge put ok"),
        "knowledge put ok",
    );
    assert_eq!(put["replayed"], false);
    assert_eq!(put["entry"]["entry_id"], "ke.wal");

    let list = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args(["knowledge", "list", "--json"])
            .output()
            .expect("knowledge list"),
        "knowledge list",
    );
    assert!(list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["entry_id"] == "ke.wal"));

    let page = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args(["knowledge", "list", "--limit", "10", "--json"])
            .output()
            .expect("knowledge list page"),
        "knowledge list page",
    );
    assert!(page["entries"].is_array());

    let got = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args(["knowledge", "get", "--entry-id", "ke.wal", "--json"])
            .output()
            .expect("knowledge get"),
        "knowledge get",
    );
    assert_eq!(got["canonical_name"], "WAL Fact");

    // 5. cognition
    let cog = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args(["cognition", "--json"])
            .output()
            .expect("cognition"),
        "cognition",
    );
    assert!(cog.is_null() || cog.is_object());

    // 6. source read & passage
    let src = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args(["source", "read", "--entry-id", DOC_ID, "--json"])
            .output()
            .expect("source read"),
        "source read",
    );
    assert_eq!(src["entry_id"], DOC_ID);
    assert_eq!(src["bytes"], DOC_BYTES);

    let passage = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "source",
                "passage",
                "--entry-id",
                DOC_ID,
                "--version",
                "1",
                "--byte-start",
                "0",
                "--byte-end",
                "8",
                "--json",
            ])
            .output()
            .expect("source passage"),
        "source passage",
    );
    assert_eq!(passage["text"], "# Policy");

    // 7. search
    let srch = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args(["search", "--query", "Concurrent", "--limit", "5", "--json"])
            .output()
            .expect("search"),
        "search",
    );
    assert!(srch["hits"].is_array());

    // 8. write-receipt with --allow-admin-writes
    let rct = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "write-receipt",
                "--kind",
                "memory",
                "--operation",
                "knowledge.put",
                "--idempotency-key",
                "ke-put-1",
            ])
            .output()
            .expect("write-receipt"),
        "write-receipt",
    );
    assert_eq!(rct["receipt"]["receipt_id"], put["receipt"]["receipt_id"]);

    // 9. adopt with --allow-admin-writes fails cleanly via runtime (no route configured)
    let adopt_req = json!({
        "source_scope_id": "src",
        "source_entry_id": "ke.wal",
        "source_revision": 1,
        "destination_scope_id": seeded.mind_id,
        "idempotency_key": "adopt-1"
    })
    .to_string();
    let adopt_out = bin()
        .envs(base_env)
        .args([
            "--allow-admin-writes",
            "--json",
            "adopt",
            "--request-json",
            &adopt_req,
        ])
        .output()
        .expect("adopt");
    assert_json_error(&adopt_out, 3, "NOT_AUTHORIZED", "adopt without route");
}

fn run_mcp_session(root: &Path, mind_id: &str, allow_admin: bool, lines: &[&str]) -> Vec<Value> {
    let mut cmd = bin();
    cmd.env("MINDCORE_AUTHORITY_ROOT", root)
        .env("MINDCORE_TENANT", TENANT)
        .env("MINDCORE_MIND_ID", mind_id)
        .env("MINDCORE_PRINCIPAL_ID", OWNER)
        .env("MINDCORE_MODE", "auto")
        .arg("mcp");
    if allow_admin {
        cmd.arg("--allow-admin-writes");
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mcp");

    {
        let mut stdin = child.stdin.take().expect("stdin");
        for line in lines {
            // Use Windows CRLF framing intentionally to verify cross-platform stdio handling.
            stdin.write_all(line.as_bytes()).expect("write line");
            stdin.write_all(b"\r\n").expect("write crlf");
        }
        stdin.flush().expect("flush stdin");
    }

    let stdout = child.stdout.take().expect("stdout");
    let reader = BufReader::new(stdout);
    let mut responses = Vec::new();
    for line in reader.lines() {
        let line = line.expect("read stdout line");
        let parsed: Value = serde_json::from_str(&line)
            .unwrap_or_else(|err| panic!("non-JSON-RPC line on stdout ({err}): {line:?}"));
        assert_eq!(parsed["jsonrpc"], "2.0", "missing jsonrpc 2.0: {parsed}");
        responses.push(parsed);
    }

    let status = child.wait().expect("wait mcp");
    assert!(status.success(), "mcp exited non-zero: {status:?}");
    responses
}

#[test]
fn mcp_stdio_crlf_least_privilege_and_admin_gate() {
    let seeded = seed_authority();

    let requests = [
        // 0: malformed JSON -> -32700
        "{not json",
        // 1: initialize -> id 1
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#,
        // notification -> NO response
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        // 2: ping -> id 2
        r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
        // 3: tools/list -> id 3
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
        // 4..7: direct admin tool calls MUST be refused
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"mind_review","arguments":{"candidate_id":"c1","decision":{"action":"promote"},"idempotency_key":"r1"}}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"mind_knowledge_put","arguments":{"entry":{},"idempotency_key":"k1"}}}"#,
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"mind_adopt","arguments":{"request":{}}}}"#,
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"mind_write_receipt","arguments":{"kind":"memory"}}}"#,
        // 8: mind_status -> ok
        r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"mind_status","arguments":{}}}"#,
        // 9: mind_capture missing provenance -> isError: true INVALID_INPUT
        r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"mind_capture","arguments":{"subject":"subj_project","content":"hi","idempotency_key":"m1","extensions":{}}}}"#,
        // 10: mind_capture valid -> ok
        r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"mind_capture","arguments":{"subject":"subj_project","content":"MCP captured fact","idempotency_key":"mcp-cap-1","extensions":{"mindcore":{"source_id":"spec.policy","quote_span":{"byte_start":0,"byte_end":8}}}}}}"#,
        // 11: mind_recall_context -> ok
        r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"mind_recall_context","arguments":{"subject":"subj_project","max_tokens":512}}}"#,
        // 12: mind_source_passage -> ok
        r#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"mind_source_passage","arguments":{"entry_id":"spec.policy","version":1,"byte_start":0,"byte_end":8}}}"#,
        // 13: unknown method -> -32601
        r#"{"jsonrpc":"2.0","id":13,"method":"does/not/exist"}"#,
        // 14: unknown tool -> -32602
        r#"{"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"mind_unknown","arguments":{}}}"#,
    ];

    let responses = run_mcp_session(&seeded.root, &seeded.mind_id, false, &requests);
    // 16 lines minus 1 notification = 15 responses.
    assert_eq!(responses.len(), 15, "responses: {responses:#?}");

    assert_eq!(responses[0]["error"]["code"], -32700);
    assert_eq!(responses[1]["id"], 1);
    assert_eq!(responses[1]["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(responses[1]["result"]["serverInfo"]["name"], "mindcore");
    assert_eq!(responses[2]["id"], 2);
    assert_eq!(responses[2]["result"], json!({}));

    let listed: Vec<&str> = responses[3]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(listed, DEFAULT_MCP_TOOLS);
    for admin in ADMIN_MCP_TOOLS {
        assert!(!listed.contains(admin), "default tools/list leaked {admin}");
    }

    // All 4 admin calls rejected with ADMIN_WRITES_DISABLED.
    for resp in &responses[4..=7] {
        assert_eq!(resp["result"]["isError"], true);
        let payload: Value =
            serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["code"], "ADMIN_WRITES_DISABLED");
    }

    // mind_status
    assert_eq!(responses[8]["result"]["isError"], false);
    let st: Value = serde_json::from_str(
        responses[8]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(st["mind_id"], seeded.mind_id);

    // mind_capture missing provenance
    assert_eq!(responses[9]["result"]["isError"], true);
    let cap_err: Value = serde_json::from_str(
        responses[9]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(cap_err["code"], "INVALID_INPUT");

    // mind_capture valid
    assert_eq!(responses[10]["result"]["isError"], false);
    let cap_ok: Value = serde_json::from_str(
        responses[10]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(cap_ok["replayed"], false);

    // mind_recall_context
    assert_eq!(responses[11]["result"]["isError"], false);

    // mind_source_passage
    assert_eq!(responses[12]["result"]["isError"], false);
    let pass: Value = serde_json::from_str(
        responses[12]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(pass["text"], "# Policy");

    // unknown method & tool
    assert_eq!(responses[13]["error"]["code"], -32601);
    assert_eq!(responses[14]["error"]["code"], -32602);

    // With --allow-admin-writes: all 14 tools exposed and mind_knowledge_put works.
    let admin_requests = [
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"mind_knowledge_put","arguments":{"idempotency_key":"mcp-ke-1","entry":{"entry_id":"ke.mcp","entry_type":"character","canonical_name":"MCP Fact","status":"confirmed","schema_version":1,"revision":1,"body":{},"extensions":{},"modules":{},"source_anchor":{"schema_version":1,"source_id":"spec.policy","extensions":{"mindcore":{}}}}}}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"mind_write_receipt","arguments":{"kind":"knowledge","idempotency_key":"mcp-ke-1"}}}"#,
    ];
    let admin_resps = run_mcp_session(&seeded.root, &seeded.mind_id, true, &admin_requests);
    assert_eq!(admin_resps.len(), 3);
    let admin_listed: Vec<&str> = admin_resps[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        admin_listed.len(),
        DEFAULT_MCP_TOOLS.len() + ADMIN_MCP_TOOLS.len()
    );
    for tool in DEFAULT_MCP_TOOLS.iter().chain(ADMIN_MCP_TOOLS.iter()) {
        assert!(
            admin_listed.contains(tool),
            "missing {tool} in admin tools/list"
        );
    }
    assert_eq!(
        admin_resps[1]["result"]["isError"], false,
        "resp: {}",
        admin_resps[1]
    );
    assert_eq!(
        admin_resps[2]["result"]["isError"], false,
        "resp: {}",
        admin_resps[2]
    );
}
