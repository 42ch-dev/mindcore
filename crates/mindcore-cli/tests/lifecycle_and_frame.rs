use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use mindcore_cli::meta::{ADMIN_MCP_TOOLS, DEFAULT_MCP_TOOLS};
use mindcore_cli::ops::derive_auto_promote_key;
use mindcore_runtime::{OpenMode, SpokeResult, TenantAuthorities};
use serde_json::Value;
use tempfile::TempDir;

const TENANT: &str = "acme";
const OWNER: &str = "agent_pm";
const WORKER: &str = "agent_worker";
const SUBJECT: &str = "subj_bootstrap";
const FIXED_NOW: &str = "2026-12-26T12:00:00Z";

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_mindcore"))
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

fn run_mcp_session(
    root: &Path,
    mind_id: &str,
    principal: &str,
    journal_dir: Option<&Path>,
    allow_admin: bool,
    lines: &[&str],
) -> Vec<Value> {
    let mut cmd = bin();
    cmd.env("MINDCORE_AUTHORITY_ROOT", root)
        .env("MINDCORE_TENANT", TENANT)
        .env("MINDCORE_MIND_ID", mind_id)
        .env("MINDCORE_PRINCIPAL_ID", principal)
        .env("MINDCORE_MODE", "auto")
        .arg("mcp");
    if let Some(dir) = journal_dir {
        cmd.env("MINDCORE_JOURNAL_DIR", dir);
    }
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
        assert_eq!(parsed["jsonrpc"], "2.0");
        responses.push(parsed);
    }

    let status = child.wait().expect("wait mcp");
    assert!(status.success(), "mcp exited non-zero: {status:?}");
    responses
}

fn parse_tool_payload(resp: &Value, ctx: &str) -> Value {
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{ctx}: missing content[0].text in {resp}"));
    serde_json::from_str(text)
        .unwrap_or_else(|err| panic!("{ctx}: invalid JSON payload ({err}): {text}"))
}

#[test]
fn zero_glue_bootstrap_lifecycle_loop() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let journal = temp.path().join("journal");
    std::fs::create_dir_all(&journal).expect("create journal dir");

    let tenant_env = [
        ("MINDCORE_AUTHORITY_ROOT", root.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_PRINCIPAL_ID", OWNER),
        ("MINDCORE_MODE", "auto"),
    ];

    // 1. mind create without pre-existing SQLite or --mind-id
    let created = parse_json_stdout(
        &bin()
            .envs(tenant_env)
            .args([
                "mind",
                "create",
                "--display-name",
                "Bootstrap Mind",
                "--json",
            ])
            .output()
            .expect("mind create auto id"),
        "mind create auto id",
    );
    let mind_id = created["mind_id"]
        .as_str()
        .expect("created mind_id")
        .to_owned();
    assert_eq!(created["display_name"], "Bootstrap Mind");
    assert_eq!(created["status"], "active");
    assert!(created["collection"].as_str().unwrap().contains(&mind_id));

    // 2. mind create with explicit --mind-id
    let created_explicit = parse_json_stdout(
        &bin()
            .envs(tenant_env)
            .args([
                "mind",
                "create",
                "--mind-id",
                "mind_explicit_1",
                "--display-name",
                "Explicit Mind",
                "--json",
            ])
            .output()
            .expect("mind create explicit id"),
        "mind create explicit id",
    );
    assert_eq!(created_explicit["mind_id"], "mind_explicit_1");

    // 3. mind list without --mind-id
    let listed = parse_json_stdout(
        &bin()
            .envs(tenant_env)
            .args(["mind", "list", "--json"])
            .output()
            .expect("mind list"),
        "mind list",
    );
    let ids: Vec<&str> = listed["minds"]
        .as_array()
        .expect("minds array")
        .iter()
        .map(|m| m["mind_id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&mind_id.as_str()), "ids: {ids:?}");
    assert!(ids.contains(&"mind_explicit_1"), "ids: {ids:?}");

    // 4. mind get requires --mind-id
    let missing_id = bin()
        .envs(tenant_env)
        .args(["mind", "get", "--json"])
        .output()
        .expect("mind get missing id");
    assert_json_error(
        &missing_id,
        2,
        "INVALID_INPUT",
        "mind get missing --mind-id",
    );

    let got = parse_json_stdout(
        &bin()
            .envs(tenant_env)
            .args(["mind", "get", "--mind-id", &mind_id, "--json"])
            .output()
            .expect("mind get"),
        "mind get",
    );
    assert_eq!(got["mind_id"], mind_id);
    assert_eq!(got["display_name"], "Bootstrap Mind");

    let mind_env = [
        ("MINDCORE_AUTHORITY_ROOT", root.to_str().unwrap()),
        ("MINDCORE_JOURNAL_DIR", journal.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_MIND_ID", mind_id.as_str()),
        ("MINDCORE_PRINCIPAL_ID", OWNER),
        ("MINDCORE_MODE", "auto"),
    ];

    // 5. grant issue / grant revoke strictly gated by --allow-admin-writes
    let denied_issue = bin()
        .envs(mind_env)
        .args([
            "grant",
            "issue",
            "--grantee",
            WORKER,
            "--capability",
            "capture",
            "--capability",
            "recall",
            "--idempotency-key",
            "grt-deny-1",
            "--json",
        ])
        .output()
        .expect("grant issue denied");
    assert_json_error(
        &denied_issue,
        3,
        "ADMIN_WRITES_DISABLED",
        "grant issue without admin flag",
    );

    let denied_revoke = bin()
        .envs(mind_env)
        .args([
            "grant",
            "revoke",
            "--grant-id",
            "grt_missing",
            "--expected-revision",
            "1",
            "--idempotency-key",
            "rev-deny-1",
            "--json",
        ])
        .output()
        .expect("grant revoke denied");
    assert_json_error(
        &denied_revoke,
        3,
        "ADMIN_WRITES_DISABLED",
        "grant revoke without admin flag",
    );

    // 6. grant issue -> grant list -> grant revoke
    let issued = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "grant",
                "issue",
                "--grantee",
                WORKER,
                "--capability",
                "capture,recall",
                "--subject",
                SUBJECT,
                "--idempotency-key",
                "grt-worker-1",
            ])
            .output()
            .expect("grant issue ok"),
        "grant issue ok",
    );
    let worker_grant_id = issued["result"]["grant_id"]
        .as_str()
        .expect("grant_id")
        .to_owned();
    let worker_grant_rev = issued["result"]["revision"]
        .as_u64()
        .expect("grant revision");

    let all_grants = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args(["grant", "list", "--json"])
            .output()
            .expect("grant list owner"),
        "grant list owner",
    );
    assert!(all_grants["grants"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g["grant_id"] == worker_grant_id));

    let worker_env = [
        ("MINDCORE_AUTHORITY_ROOT", root.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_MIND_ID", mind_id.as_str()),
        ("MINDCORE_PRINCIPAL_ID", WORKER),
        ("MINDCORE_MODE", "auto"),
    ];
    let worker_grants = parse_json_stdout(
        &bin()
            .envs(worker_env)
            .args(["grant", "list", "--json"])
            .output()
            .expect("grant list worker"),
        "grant list worker",
    );
    assert_eq!(worker_grants["grants"].as_array().unwrap().len(), 1);
    assert_eq!(worker_grants["grants"][0]["grant_id"], worker_grant_id);

    // 7. subject ensure works for capture grantee (idempotent)
    let ensured_1 = parse_json_stdout(
        &bin()
            .envs(worker_env)
            .args(["subject", "ensure", "--subject", SUBJECT, "--json"])
            .output()
            .expect("subject ensure 1"),
        "subject ensure 1",
    );
    assert_eq!(ensured_1["result"]["created"], true);

    let ensured_2 = parse_json_stdout(
        &bin()
            .envs(worker_env)
            .args(["subject", "ensure", "--subject", SUBJECT, "--json"])
            .output()
            .expect("subject ensure 2"),
        "subject ensure 2",
    );
    assert_eq!(ensured_2["result"]["created"], false);

    // 8. capture (default stays pending) -> visible in candidates list -> invisible in recall-context
    let cap = parse_json_stdout(
        &bin()
            .envs(worker_env)
            .args([
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "Zero-glue bootstrap fact stays pending until reviewed.",
                "--idempotency-key",
                "cap-boot-1",
                "--source-id",
                "bootstrap/notes",
                "--quote-span",
                r#"{"byte_start":0,"byte_end":24}"#,
                "--json",
            ])
            .output()
            .expect("capture pending"),
        "capture pending",
    );
    let candidate_id = cap["response"]["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate_id")
        .to_owned();

    let pending_cands = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "candidates",
                "list",
                "--subject",
                SUBJECT,
                "--status",
                "pending",
                "--limit",
                "10",
                "--json",
            ])
            .output()
            .expect("candidates list pending"),
        "candidates list pending",
    );
    assert!(pending_cands["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["candidate_id"] == candidate_id));

    let pre_recall = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args(["recall-context", "--subject", SUBJECT, "--json"])
            .output()
            .expect("recall-context pre-review"),
        "recall-context pre-review",
    );
    assert!(
        pre_recall["records"].as_array().unwrap().is_empty(),
        "pending candidate must not appear in recall-context: {pre_recall}"
    );

    // 9. review promotes candidate -> visible in recall-context and frame, moves to consumed
    let reviewed = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "review",
                "--candidate-id",
                &candidate_id,
                "--decision-json",
                r#"{"action":"promote"}"#,
                "--idempotency-key",
                "rev-boot-1",
            ])
            .output()
            .expect("review promote"),
        "review promote",
    );
    assert_eq!(reviewed["replayed"], false);

    let post_pending = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "candidates",
                "list",
                "--subject",
                SUBJECT,
                "--status",
                "pending",
                "--json",
            ])
            .output()
            .expect("candidates list pending after review"),
        "candidates list pending after review",
    );
    assert!(post_pending["candidates"].as_array().unwrap().is_empty());

    let post_recall = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args(["recall-context", "--subject", SUBJECT, "--json"])
            .output()
            .expect("recall-context post-review"),
        "recall-context post-review",
    );
    let recalled_records = post_recall["records"].as_array().unwrap();
    assert_eq!(recalled_records.len(), 1);
    assert!(recalled_records[0]["content"]["text"]
        .as_str()
        .unwrap()
        .contains("Zero-glue bootstrap fact"));

    let frame = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "frame",
                "--subject",
                SUBJECT,
                "--counterparty-id",
                "peer",
                "--scene-ctx",
                "bootstrap",
                "--query",
                "bootstrap",
                "--budget",
                "1024",
                "--now",
                FIXED_NOW,
                "--json",
            ])
            .output()
            .expect("frame"),
        "frame",
    );
    assert_eq!(
        frame["watermark"]["memory_snapshot"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 10. Revoke worker grant and verify worker can no longer capture.
    let revoked = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "grant",
                "revoke",
                "--grant-id",
                &worker_grant_id,
                "--expected-revision",
                &worker_grant_rev.to_string(),
                "--idempotency-key",
                "rev-grt-worker-1",
            ])
            .output()
            .expect("grant revoke ok"),
        "grant revoke ok",
    );
    assert_eq!(revoked["result"]["revoked"], true);

    // After revoking the worker's only live grant, the Mind is no longer visible (NOT_FOUND, exit 4).
    let after_revoke = bin()
        .envs(worker_env)
        .args([
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "Should be rejected after revoke",
            "--idempotency-key",
            "cap-after-revoke",
            "--source-id",
            "bootstrap/notes",
            "--quote-span",
            r#"{"byte_start":0,"byte_end":5}"#,
            "--json",
        ])
        .output()
        .expect("capture after revoke");
    assert_json_error(&after_revoke, 4, "NOT_FOUND", "capture after revoke");
}

#[test]
fn capture_auto_promote_guards_and_mcp_frame() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let journal = temp.path().join("journal");
    std::fs::create_dir_all(&journal).expect("create journal dir");

    let owner_env = [
        ("MINDCORE_AUTHORITY_ROOT", root.to_str().unwrap()),
        ("MINDCORE_JOURNAL_DIR", journal.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_PRINCIPAL_ID", OWNER),
        ("MINDCORE_MODE", "auto"),
    ];

    let created = parse_json_stdout(
        &bin()
            .envs(owner_env)
            .args([
                "mind",
                "create",
                "--display-name",
                "AutoPromote Mind",
                "--json",
            ])
            .output()
            .expect("mind create"),
        "mind create",
    );
    let mind_id = created["mind_id"].as_str().unwrap().to_owned();

    let mind_env = [
        ("MINDCORE_AUTHORITY_ROOT", root.to_str().unwrap()),
        ("MINDCORE_JOURNAL_DIR", journal.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_MIND_ID", mind_id.as_str()),
        ("MINDCORE_PRINCIPAL_ID", OWNER),
        ("MINDCORE_MODE", "auto"),
    ];

    parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args(["subject", "ensure", "--subject", SUBJECT, "--json"])
            .output()
            .expect("subject ensure"),
        "subject ensure",
    );

    // Grant worker ONLY `capture` + `recall` (NO `review` / `records_write`).
    parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "grant",
                "issue",
                "--grantee",
                WORKER,
                "--capability",
                "capture,recall",
                "--subject",
                SUBJECT,
                "--idempotency-key",
                "grt-cap-only",
            ])
            .output()
            .expect("grant worker capture"),
        "grant worker capture",
    );

    let worker_env = [
        ("MINDCORE_AUTHORITY_ROOT", root.to_str().unwrap()),
        ("MINDCORE_JOURNAL_DIR", journal.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_MIND_ID", mind_id.as_str()),
        ("MINDCORE_PRINCIPAL_ID", WORKER),
        ("MINDCORE_MODE", "auto"),
    ];

    // 1. CLI --auto-promote without --allow-admin-writes -> exit 3 ADMIN_WRITES_DISABLED
    let no_admin = bin()
        .envs(mind_env)
        .args([
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "Should refuse without admin flag",
            "--idempotency-key",
            "ap-no-admin",
            "--source-id",
            "src/ap",
            "--quote-span",
            r#"{"byte_start":0,"byte_end":5}"#,
            "--auto-promote",
            "--json",
        ])
        .output()
        .expect("auto promote no admin");
    assert_json_error(
        &no_admin,
        3,
        "ADMIN_WRITES_DISABLED",
        "capture --auto-promote without --allow-admin-writes",
    );

    // 2. CLI --auto-promote with --allow-admin-writes but missing review grant -> exit 3 NOT_AUTHORIZED
    //    AND zero dangling pending candidate!
    let no_review = bin()
        .envs(worker_env)
        .args([
            "--allow-admin-writes",
            "--json",
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "Should not leave dangling candidate",
            "--idempotency-key",
            "ap-no-review",
            "--source-id",
            "src/ap",
            "--quote-span",
            r#"{"byte_start":0,"byte_end":5}"#,
            "--auto-promote",
        ])
        .output()
        .expect("auto promote no review grant");
    assert_json_error(
        &no_review,
        3,
        "NOT_AUTHORIZED",
        "capture --auto-promote missing review grant",
    );

    let pending_after_refusal = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "candidates",
                "list",
                "--subject",
                SUBJECT,
                "--status",
                "pending",
                "--json",
            ])
            .output()
            .expect("candidates list after refusal"),
        "candidates list after refusal",
    );
    assert!(
        pending_after_refusal["candidates"]
            .as_array()
            .unwrap()
            .is_empty(),
        "pre-check must prevent dangling pending candidate: {pending_after_refusal}"
    );

    // 3. CLI --auto-promote with --allow-admin-writes + live owner grants -> immediately recallable + idempotent replay
    let ap_ok = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "Immediately recallable auto-promoted fact.",
                "--idempotency-key",
                "ap-ok-1",
                "--source-id",
                "src/ap",
                "--quote-span",
                r#"{"byte_start":0,"byte_end":20}"#,
                "--auto-promote",
            ])
            .output()
            .expect("auto promote ok"),
        "auto promote ok",
    );
    assert_eq!(ap_ok["auto_promote"], true);
    assert_eq!(ap_ok["replayed"], false);
    assert_eq!(ap_ok["promotions"].as_array().unwrap().len(), 1);
    assert_eq!(ap_ok["promotions"][0]["replayed"], false);

    let ap_replay = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "Immediately recallable auto-promoted fact.",
                "--idempotency-key",
                "ap-ok-1",
                "--source-id",
                "src/ap",
                "--quote-span",
                r#"{"byte_start":0,"byte_end":20}"#,
                "--auto-promote",
            ])
            .output()
            .expect("auto promote replay"),
        "auto promote replay",
    );
    assert_eq!(ap_replay["replayed"], true);
    assert_eq!(ap_replay["promotions"][0]["replayed"], true);

    let recalled = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args(["recall-context", "--subject", SUBJECT, "--json"])
            .output()
            .expect("recall-context"),
        "recall-context",
    );
    assert_eq!(recalled["records"].as_array().unwrap().len(), 1);

    // 4. SharedSqlite refusal when writer lock is held (with and without --journal-dir)
    let _holder = futures_executor::block_on(async {
        let auth = Arc::new(
            match TenantAuthorities::open_with_mode(root.clone(), OpenMode::ReadWrite).await {
                SpokeResult::Ok(a) => a,
                SpokeResult::Reject(r) => panic!("open holder: {r:?}"),
            },
        );
        let db = match auth.for_tenant(TENANT).await {
            SpokeResult::Ok(d) => d,
            SpokeResult::Reject(r) => panic!("holder tenant: {r:?}"),
        };
        (auth, db)
    });

    let shared_with_journal = bin()
        .envs(mind_env)
        .args([
            "--allow-admin-writes",
            "--json",
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "Should refuse in shared_sqlite",
            "--idempotency-key",
            "ap-shared-1",
            "--source-id",
            "src/ap",
            "--quote-span",
            r#"{"byte_start":0,"byte_end":5}"#,
            "--auto-promote",
        ])
        .output()
        .expect("auto promote shared sqlite with journal");
    assert_json_error(
        &shared_with_journal,
        3,
        "READ_ONLY_SECONDARY",
        "auto_promote in shared_sqlite with journal_dir",
    );
    drop(_holder);

    // 5. MCP default tools/list includes mind_frame; mind_capture default stays pending; auto_promote gated
    let default_reqs = [
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"mind_capture","arguments":{"subject":"subj_bootstrap","content":"MCP default pending","idempotency_key":"mcp-pend-1","extensions":{"mindcore":{"source_id":"src/mcp","quote_span":{"byte_start":0,"byte_end":5}}}}}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"mind_capture","arguments":{"subject":"subj_bootstrap","content":"MCP denied auto","idempotency_key":"mcp-ap-deny","auto_promote":true,"extensions":{"mindcore":{"source_id":"src/mcp","quote_span":{"byte_start":0,"byte_end":5}}}}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"mind_frame","arguments":{"subject":"subj_bootstrap","counterparty_id":"peer","scene_ctx":"test","query":"auto","budget":1024,"now":"2026-12-26T12:00:00Z"}}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"mind_frame","arguments":{"subject":"subj_bootstrap","counterparty_id":"peer","scene_ctx":"test","query":"auto","budget":1024,"now":"2026-12-26T12:00:00Z"}}}"#,
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"mind_frame","arguments":{"subject":"subj_bootstrap","budget":1024,"now":"2026-12-26T12:00:00Z","host_ext":{"forbidden_key":1}}}}"#,
    ];
    let resps = run_mcp_session(&root, &mind_id, OWNER, Some(&journal), false, &default_reqs);
    assert_eq!(resps.len(), 6);

    let listed: Vec<&str> = resps[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(listed, DEFAULT_MCP_TOOLS);
    assert!(listed.contains(&"mind_frame"));
    for admin in ADMIN_MCP_TOOLS {
        assert!(!listed.contains(admin));
    }

    assert_eq!(resps[1]["result"]["isError"], false);
    assert_eq!(resps[2]["result"]["isError"], true);
    assert_eq!(
        parse_tool_payload(&resps[2], "mcp auto_promote denied")["code"],
        "ADMIN_WRITES_DISABLED"
    );

    assert_eq!(resps[3]["result"]["isError"], false);
    assert_eq!(resps[4]["result"]["isError"], false);
    let frame_1 = parse_tool_payload(&resps[3], "mind_frame 1");
    let frame_2 = parse_tool_payload(&resps[4], "mind_frame 2");
    assert_eq!(
        frame_1, frame_2,
        "mind_frame must be deterministic for fixed now"
    );
    assert_eq!(
        frame_1["watermark"]["memory_snapshot"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    assert_eq!(resps[5]["result"]["isError"], true);

    // 6. MCP mind_capture with auto_promote: true under --allow-admin-writes promotes immediately
    let admin_reqs = [
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mind_capture","arguments":{"subject":"subj_bootstrap","content":"MCP auto-promoted fact","idempotency_key":"mcp-ap-ok-1","auto_promote":true,"extensions":{"mindcore":{"source_id":"src/mcp","quote_span":{"byte_start":0,"byte_end":10}}}}}}"#,
    ];
    let admin_resps = run_mcp_session(&root, &mind_id, OWNER, Some(&journal), true, &admin_reqs);
    assert_eq!(
        admin_resps[0]["result"]["isError"], false,
        "{}",
        admin_resps[0]
    );
    let mcp_ap = parse_tool_payload(&admin_resps[0], "mcp auto_promote ok");
    assert_eq!(mcp_ap["auto_promote"], true);
    assert_eq!(mcp_ap["promotions"].as_array().unwrap().len(), 1);

    let after_mcp = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args(["recall-context", "--subject", SUBJECT, "--json"])
            .output()
            .expect("recall-context after mcp"),
        "recall-context after mcp",
    );
    assert_eq!(after_mcp["records"].as_array().unwrap().len(), 2);
}

#[test]
fn derive_auto_promote_key_is_deterministic_and_bounded() {
    let normal = derive_auto_promote_key("cap-123", 0, 1);
    assert_eq!(normal, "cap-123:auto-promote");
    assert!(normal.len() <= 128);

    let multi = derive_auto_promote_key("cap-123", 1, 2);
    assert_eq!(multi, "cap-123:auto-promote:1");
    assert!(multi.len() <= 128);

    let long_key = "k".repeat(128);
    let derived_a = derive_auto_promote_key(&long_key, 0, 1);
    let derived_b = derive_auto_promote_key(&long_key, 0, 1);
    let derived_other = derive_auto_promote_key(&format!("{}x", "k".repeat(127)), 0, 1);
    assert_eq!(derived_a, derived_b);
    assert_ne!(derived_a, derived_other);
    assert!(derived_a.starts_with("ap1:"));
    assert!(derived_a.len() <= 128);
    assert!(!derived_a.chars().any(char::is_control));

    let prefixed = derive_auto_promote_key("ap1:custom", 0, 1);
    assert!(prefixed.starts_with("ap1:"));
    assert_ne!(prefixed, "ap1:custom");
    assert!(prefixed.len() <= 128);
}

#[test]
fn capture_auto_promote_rejects_split_grants_and_read_only_mode() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let journal = temp.path().join("journal");
    std::fs::create_dir_all(&journal).expect("create journal dir");

    let owner_env = [
        ("MINDCORE_AUTHORITY_ROOT", root.to_str().unwrap()),
        ("MINDCORE_JOURNAL_DIR", journal.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_PRINCIPAL_ID", OWNER),
        ("MINDCORE_MODE", "auto"),
    ];

    let created = parse_json_stdout(
        &bin()
            .envs(owner_env)
            .args(["mind", "create", "--display-name", "SplitGrant", "--json"])
            .output()
            .expect("mind create"),
        "mind create",
    );
    let mind_id = created["mind_id"].as_str().unwrap().to_owned();

    let mind_env = [
        ("MINDCORE_AUTHORITY_ROOT", root.to_str().unwrap()),
        ("MINDCORE_JOURNAL_DIR", journal.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_MIND_ID", mind_id.as_str()),
        ("MINDCORE_PRINCIPAL_ID", OWNER),
        ("MINDCORE_MODE", "auto"),
    ];

    parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args(["subject", "ensure", "--subject", SUBJECT, "--json"])
            .output()
            .expect("subject ensure"),
        "subject ensure",
    );

    // Issue separate grants: `capture`, `review`, and `records_write` — no single grant has both
    // `review` and `records_write`.
    for (cap, key) in [
        ("capture", "grt-split-cap"),
        ("review", "grt-split-rev"),
        ("records_write", "grt-split-rw"),
    ] {
        parse_json_stdout(
            &bin()
                .envs(mind_env)
                .args([
                    "--allow-admin-writes",
                    "--json",
                    "grant",
                    "issue",
                    "--grantee",
                    WORKER,
                    "--capability",
                    cap,
                    "--subject",
                    SUBJECT,
                    "--idempotency-key",
                    key,
                ])
                .output()
                .expect("grant issue split"),
            key,
        );
    }

    let worker_env = [
        ("MINDCORE_AUTHORITY_ROOT", root.to_str().unwrap()),
        ("MINDCORE_JOURNAL_DIR", journal.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_MIND_ID", mind_id.as_str()),
        ("MINDCORE_PRINCIPAL_ID", WORKER),
        ("MINDCORE_MODE", "auto"),
    ];

    let split_refusal = bin()
        .envs(worker_env)
        .args([
            "--allow-admin-writes",
            "--json",
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "Split grants must not auto-promote or capture.",
            "--idempotency-key",
            "ap-split-1",
            "--source-id",
            "src/split",
            "--quote-span",
            r#"{"byte_start":0,"byte_end":5}"#,
            "--auto-promote",
        ])
        .output()
        .expect("capture auto-promote split grants");
    assert_json_error(
        &split_refusal,
        3,
        "NOT_AUTHORIZED",
        "capture --auto-promote with split review/records_write grants",
    );
    let split_err: Value = serde_json::from_slice(&split_refusal.stderr).unwrap();
    assert_eq!(split_err["details"]["split_across_grants"], true);

    let pending_after_split = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "candidates",
                "list",
                "--subject",
                SUBJECT,
                "--status",
                "pending",
                "--json",
            ])
            .output()
            .expect("candidates list after split refusal"),
        "candidates list after split refusal",
    );
    assert!(
        pending_after_split["candidates"]
            .as_array()
            .unwrap()
            .is_empty(),
        "split-grant refusal must leave zero pending candidates: {pending_after_split}"
    );

    // CLI --mode read_only + --allow-admin-writes must refuse READ_ONLY_SECONDARY (exit 3).
    let read_only_refusal = bin()
        .envs(mind_env)
        .args([
            "--mode",
            "read_only",
            "--allow-admin-writes",
            "--json",
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "Read-only must refuse auto-promote.",
            "--idempotency-key",
            "ap-ro-1",
            "--source-id",
            "src/ro",
            "--quote-span",
            r#"{"byte_start":0,"byte_end":5}"#,
            "--auto-promote",
        ])
        .output()
        .expect("capture auto-promote read_only");
    assert_json_error(
        &read_only_refusal,
        3,
        "READ_ONLY_SECONDARY",
        "capture --auto-promote in read_only mode",
    );

    // MCP mind_frame null-as-omitted and request+ergonomic conflict checks.
    let mcp_reqs = [
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mind_frame","arguments":{"request":null,"subject":"subj_bootstrap","selection":null,"host_ext":null,"watermark":null,"budget":1024,"now":"2026-12-26T12:00:00Z"}}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"mind_frame","arguments":{"request":{"mind_id":"x"},"subject":"subj_bootstrap"}}}"#,
    ];
    let resps = run_mcp_session(&root, &mind_id, OWNER, Some(&journal), false, &mcp_reqs);
    assert_eq!(resps.len(), 2);
    assert_eq!(resps[0]["result"]["isError"], false, "{}", resps[0]);
    assert_eq!(resps[1]["result"]["isError"], true, "{}", resps[1]);
    assert_eq!(
        parse_tool_payload(&resps[1], "mind_frame request conflict")["code"],
        "INVALID_INPUT"
    );
}
