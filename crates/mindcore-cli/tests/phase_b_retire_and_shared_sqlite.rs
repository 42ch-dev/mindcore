use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;

use mindcore_cli::meta::{
    ADMIN_MCP_TOOLS, DEFAULT_MCP_TOOLS, TOOL_KNOWLEDGE_REVOKE, TOOL_KNOWLEDGE_SUPERSEDE,
};
use mindcore_runtime::{OpenMode, SpokeResult, TenantAuthorities};
use serde_json::{json, Value};
use tempfile::TempDir;

const TENANT: &str = "acme";
const OWNER: &str = "agent_pm";
const WORKER_A: &str = "agent_worker_a";
const WORKER_B: &str = "agent_worker_b";
const LIMITED: &str = "agent_limited";
const SUBJECT: &str = "subj_phase_b";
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
    allow_admin: bool,
    lines: &[String],
) -> Vec<Value> {
    let mut cmd = bin();
    cmd.env("MINDCORE_AUTHORITY_ROOT", root)
        .env("MINDCORE_TENANT", TENANT)
        .env("MINDCORE_MIND_ID", mind_id)
        .env("MINDCORE_PRINCIPAL_ID", principal)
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

fn knowledge_entry_json(entry_id: &str, canonical_name: &str, summary: &str) -> String {
    json!({
        "entry_id": entry_id,
        "entry_type": "character",
        "canonical_name": canonical_name,
        "status": "confirmed",
        "schema_version": 1,
        "revision": 1,
        "body": { "summary": summary },
        "extensions": {},
        "modules": {},
        "source_anchor": {
            "schema_version": 1,
            "source_id": "notes/phase-b",
            "extensions": { "mindcore": {} }
        }
    })
    .to_string()
}

fn knowledge_ids_in_pack(pack: &Value) -> Vec<String> {
    pack["knowledge"]
        .as_array()
        .expect("knowledge array in recall-context")
        .iter()
        .filter_map(|e| e["entry_id"].as_str().map(str::to_owned))
        .collect()
}

fn frame_active_sections_contain(frame: &Value, entry_id: &str) -> bool {
    let active = json!({
        "m1": frame["m1"],
        "m1_proc": frame["m1_proc"],
        "m2": frame["m2"],
        "watermark": frame["watermark"],
    });
    serde_json::to_string(&active)
        .expect("serialize active frame sections")
        .contains(entry_id)
}

#[test]
fn zero_glue_en_zh_recall_and_knowledge_retire_closed_loop() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");

    let tenant_env = [
        ("MINDCORE_AUTHORITY_ROOT", root.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_PRINCIPAL_ID", OWNER),
        ("MINDCORE_MODE", "auto"),
    ];

    // 1. mind create
    let created = parse_json_stdout(
        &bin()
            .envs(tenant_env)
            .args([
                "mind",
                "create",
                "--display-name",
                "Phase B EN+ZH Mind",
                "--json",
            ])
            .output()
            .expect("mind create"),
        "mind create",
    );
    let mind_id = created["mind_id"].as_str().expect("mind_id").to_owned();

    let mind_env = [
        ("MINDCORE_AUTHORITY_ROOT", root.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_MIND_ID", mind_id.as_str()),
        ("MINDCORE_PRINCIPAL_ID", OWNER),
        ("MINDCORE_MODE", "auto"),
    ];

    let status = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args(["status", "--json"])
            .output()
            .expect("status"),
        "status",
    );
    let carrier_id = status["carrier_entry_id"]
        .as_str()
        .expect("carrier_entry_id")
        .to_owned();

    // 2. subject ensure
    parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args(["subject", "ensure", "--subject", SUBJECT, "--json"])
            .output()
            .expect("subject ensure"),
        "subject ensure",
    );

    // 3. capture --auto-promote (EN + ZH) + regular capture + review
    let ap_en = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "Release gate requires green clippy and deterministic frames.",
                "--idempotency-key",
                "cap-en-1",
                "--source-id",
                "notes/en",
                "--quote-span",
                r#"{"byte_start":0,"byte_end":30}"#,
                "--auto-promote",
            ])
            .output()
            .expect("capture auto-promote EN"),
        "capture auto-promote EN",
    );
    assert_eq!(ap_en["auto_promote"], true);
    assert_eq!(ap_en["promotions"].as_array().unwrap().len(), 1);

    let pending_zh = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "发布门禁要求零胶水启动并支持中文检索与撤回。",
                "--idempotency-key",
                "cap-zh-1",
                "--source-id",
                "notes/zh",
                "--quote-span",
                r#"{"byte_start":0,"byte_end":24}"#,
                "--json",
            ])
            .output()
            .expect("capture pending ZH"),
        "capture pending ZH",
    );
    let zh_candidate_id = pending_zh["response"]["result"]["candidate_ids"][0]
        .as_str()
        .expect("zh candidate_id")
        .to_owned();

    parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "review",
                "--candidate-id",
                &zh_candidate_id,
                "--decision-json",
                r#"{"action":"promote"}"#,
                "--idempotency-key",
                "rev-zh-1",
            ])
            .output()
            .expect("review promote ZH"),
        "review promote ZH",
    );

    // 4. knowledge put: original, superseding replacement, revoke target, MCP supersede/revoke targets
    let entries = [
        (
            "ke.old",
            "Old Policy",
            "Legacy single-process release rule",
            "ke-put-old",
        ),
        (
            "ke.new",
            "New Policy",
            "Updated multi-process release rule 发布门禁",
            "ke-put-new",
        ),
        (
            "ke.revoked",
            "Revoked Note 废弃规则",
            "Temporary note scheduled for revocation 撤回测试",
            "ke-put-revoked",
        ),
        (
            "ke.mcp.old",
            "MCP Old",
            "Superseded through MCP admin tool",
            "ke-put-mcp-old",
        ),
        (
            "ke.mcp.new",
            "MCP New",
            "Replacement through MCP admin tool",
            "ke-put-mcp-new",
        ),
        (
            "ke.mcp.rev",
            "MCP Revoked",
            "Revoked through MCP admin tool",
            "ke-put-mcp-rev",
        ),
    ];
    for (id, name, summary, key) in entries {
        parse_json_stdout(
            &bin()
                .envs(mind_env)
                .args([
                    "--allow-admin-writes",
                    "--json",
                    "knowledge",
                    "put",
                    "--entry-json",
                    &knowledge_entry_json(id, name, summary),
                    "--idempotency-key",
                    key,
                ])
                .output()
                .expect("knowledge put"),
            &format!("knowledge put {id}"),
        );
    }

    // 5. recall-context with BOTH English AND Chinese (CJK) queries
    let recall_en = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "recall-context",
                "--subject",
                SUBJECT,
                "--query",
                "release",
                "--max-tokens",
                "4096",
                "--json",
            ])
            .output()
            .expect("recall-context EN"),
        "recall-context EN",
    );
    let en_records = recall_en["records"].as_array().expect("EN records");
    assert!(
        en_records.iter().any(|r| {
            r["content"]["text"]
                .as_str()
                .is_some_and(|t| t.contains("Release gate"))
        }),
        "EN recall-context missing EN record: {recall_en}"
    );
    let en_ke_before = knowledge_ids_in_pack(&recall_en);
    assert!(en_ke_before.contains(&"ke.old".to_owned()));
    assert!(en_ke_before.contains(&"ke.new".to_owned()));
    assert!(en_ke_before.contains(&"ke.revoked".to_owned()));

    let recall_zh = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "recall-context",
                "--subject",
                SUBJECT,
                "--query",
                "发布门禁",
                "--max-tokens",
                "4096",
                "--json",
            ])
            .output()
            .expect("recall-context ZH"),
        "recall-context ZH",
    );
    let zh_records = recall_zh["records"].as_array().expect("ZH records");
    assert!(
        zh_records.iter().any(|r| {
            r["content"]["text"]
                .as_str()
                .is_some_and(|t| t.contains("发布门禁"))
        }),
        "ZH recall-context missing ZH record: {recall_zh}"
    );
    let zh_ke_before = knowledge_ids_in_pack(&recall_zh);
    assert!(
        zh_ke_before.contains(&"ke.new".to_owned()),
        "ZH recall-context missing ke.new: {recall_zh}"
    );

    // 6. Admin-gate refusals (without --allow-admin-writes)
    let sup_denied = bin()
        .envs(mind_env)
        .args([
            "knowledge",
            "supersede",
            "--entry-id",
            "ke.old",
            "--expected-base-revision",
            "1",
            "--superseding-entry-id",
            "ke.new",
            "--idempotency-key",
            "sup-denied",
            "--json",
        ])
        .output()
        .expect("supersede denied");
    assert_json_error(
        &sup_denied,
        3,
        "ADMIN_WRITES_DISABLED",
        "knowledge supersede without admin flag",
    );

    let rev_denied = bin()
        .envs(mind_env)
        .args([
            "knowledge",
            "revoke",
            "--entry-id",
            "ke.revoked",
            "--idempotency-key",
            "rev-denied",
            "--json",
        ])
        .output()
        .expect("revoke denied");
    assert_json_error(
        &rev_denied,
        3,
        "ADMIN_WRITES_DISABLED",
        "knowledge revoke without admin flag",
    );

    // 7. Carrier refusal -> INVALID_INPUT (exit 2)
    let sup_carrier = bin()
        .envs(mind_env)
        .args([
            "--allow-admin-writes",
            "--json",
            "knowledge",
            "supersede",
            "--entry-id",
            &carrier_id,
            "--expected-base-revision",
            "1",
            "--superseding-entry-id",
            "ke.new",
            "--idempotency-key",
            "sup-carrier",
        ])
        .output()
        .expect("supersede carrier");
    assert_json_error(
        &sup_carrier,
        2,
        "INVALID_INPUT",
        "knowledge supersede on carrier",
    );

    let rev_carrier = bin()
        .envs(mind_env)
        .args([
            "--allow-admin-writes",
            "--json",
            "knowledge",
            "revoke",
            "--entry-id",
            &carrier_id,
            "--idempotency-key",
            "rev-carrier",
        ])
        .output()
        .expect("revoke carrier");
    assert_json_error(
        &rev_carrier,
        2,
        "INVALID_INPUT",
        "knowledge revoke on carrier",
    );

    // 8. CAS mismatch -> STORED_REVISION_STALE (exit 5)
    let sup_stale = bin()
        .envs(mind_env)
        .args([
            "--allow-admin-writes",
            "--json",
            "knowledge",
            "supersede",
            "--entry-id",
            "ke.old",
            "--expected-base-revision",
            "99",
            "--superseding-entry-id",
            "ke.new",
            "--idempotency-key",
            "sup-stale",
        ])
        .output()
        .expect("supersede stale");
    assert_json_error(
        &sup_stale,
        5,
        "STORED_REVISION_STALE",
        "knowledge supersede stale revision",
    );

    let rev_stale = bin()
        .envs(mind_env)
        .args([
            "--allow-admin-writes",
            "--json",
            "knowledge",
            "revoke",
            "--entry-id",
            "ke.revoked",
            "--expected-base-revision",
            "99",
            "--idempotency-key",
            "rev-stale",
        ])
        .output()
        .expect("revoke stale");
    assert_json_error(
        &rev_stale,
        5,
        "STORED_REVISION_STALE",
        "knowledge revoke stale revision",
    );

    // 9. Valid knowledge supersede + idempotent replay
    let sup_ok = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "knowledge",
                "supersede",
                "--entry-id",
                "ke.old",
                "--expected-base-revision",
                "1",
                "--superseding-entry-id",
                "ke.new",
                "--idempotency-key",
                "sup-old-1",
            ])
            .output()
            .expect("knowledge supersede ok"),
        "knowledge supersede ok",
    );
    assert_eq!(sup_ok["entry_id"], "ke.old");
    assert_eq!(sup_ok["superseded_by"], "ke.new");
    assert_eq!(sup_ok["replayed"], false);
    assert!(sup_ok["revision"].as_u64().unwrap() > 1);
    assert_eq!(sup_ok["receipt"]["state"]["status"], "committed");

    let sup_replay = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "knowledge",
                "supersede",
                "--entry-id",
                "ke.old",
                "--expected-base-revision",
                "1",
                "--superseding-entry-id",
                "ke.new",
                "--idempotency-key",
                "sup-old-1",
            ])
            .output()
            .expect("knowledge supersede replay"),
        "knowledge supersede replay",
    );
    assert_eq!(sup_replay["replayed"], true);
    assert_eq!(sup_replay["revision"], sup_ok["revision"]);
    assert_eq!(sup_replay["superseded_by"], "ke.new");

    // 10. Valid knowledge revoke (omitting optional --expected-base-revision) + idempotent replay
    let rev_ok = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "knowledge",
                "revoke",
                "--entry-id",
                "ke.revoked",
                "--idempotency-key",
                "rev-ke-1",
            ])
            .output()
            .expect("knowledge revoke ok"),
        "knowledge revoke ok",
    );
    assert_eq!(rev_ok["entry_id"], "ke.revoked");
    assert!(rev_ok["superseded_by"].is_null());
    assert_eq!(rev_ok["replayed"], false);
    assert!(rev_ok["revision"].as_u64().unwrap() > 1);
    assert_eq!(rev_ok["receipt"]["state"]["status"], "committed");

    let rev_replay = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "knowledge",
                "revoke",
                "--entry-id",
                "ke.revoked",
                "--idempotency-key",
                "rev-ke-1",
            ])
            .output()
            .expect("knowledge revoke replay"),
        "knowledge revoke replay",
    );
    assert_eq!(rev_replay["replayed"], true);
    assert_eq!(rev_replay["revision"], rev_ok["revision"]);
    assert!(rev_replay["superseded_by"].is_null());

    // 11. Verify write-receipt resolves both retire operations
    let sup_rcpt = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "write-receipt",
                "--kind",
                "knowledge",
                "--operation",
                "knowledge.supersede",
                "--idempotency-key",
                "sup-old-1",
            ])
            .output()
            .expect("supersede write-receipt"),
        "supersede write-receipt",
    );
    assert_eq!(sup_rcpt["receipt"]["state"]["status"], "committed");

    let rev_rcpt = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "write-receipt",
                "--kind",
                "knowledge",
                "--operation",
                "knowledge.revoke",
                "--idempotency-key",
                "rev-ke-1",
            ])
            .output()
            .expect("revoke write-receipt"),
        "revoke write-receipt",
    );
    assert_eq!(rev_rcpt["receipt"]["state"]["status"], "committed");

    // 12. Verify retired entries are gone from recall-context (EN + ZH), knowledge list, and frame
    let recall_en_after = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "recall-context",
                "--subject",
                SUBJECT,
                "--query",
                "release",
                "--max-tokens",
                "4096",
                "--json",
            ])
            .output()
            .expect("recall-context EN after retire"),
        "recall-context EN after retire",
    );
    let en_ke_after = knowledge_ids_in_pack(&recall_en_after);
    assert!(
        !en_ke_after.contains(&"ke.old".to_owned()),
        "{en_ke_after:?}"
    );
    assert!(
        !en_ke_after.contains(&"ke.revoked".to_owned()),
        "{en_ke_after:?}"
    );
    assert!(
        en_ke_after.contains(&"ke.new".to_owned()),
        "{en_ke_after:?}"
    );

    let recall_zh_after = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args([
                "recall-context",
                "--subject",
                SUBJECT,
                "--query",
                "发布门禁",
                "--max-tokens",
                "4096",
                "--json",
            ])
            .output()
            .expect("recall-context ZH after retire"),
        "recall-context ZH after retire",
    );
    let zh_ke_after = knowledge_ids_in_pack(&recall_zh_after);
    assert!(
        !zh_ke_after.contains(&"ke.old".to_owned()),
        "{zh_ke_after:?}"
    );
    assert!(
        !zh_ke_after.contains(&"ke.revoked".to_owned()),
        "{zh_ke_after:?}"
    );
    assert!(
        zh_ke_after.contains(&"ke.new".to_owned()),
        "{zh_ke_after:?}"
    );

    let listed = parse_json_stdout(
        &bin()
            .envs(mind_env)
            .args(["knowledge", "list", "--json"])
            .output()
            .expect("knowledge list"),
        "knowledge list",
    );
    let listed_ids: Vec<&str> = listed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["entry_id"].as_str())
        .collect();
    assert!(!listed_ids.contains(&"ke.old"));
    assert!(!listed_ids.contains(&"ke.revoked"));
    assert!(listed_ids.contains(&"ke.new"));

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
                "phase-b",
                "--query",
                "release",
                "--budget",
                "4096",
                "--now",
                FIXED_NOW,
                "--json",
            ])
            .output()
            .expect("frame after retire"),
        "frame after retire",
    );
    assert!(
        !frame_active_sections_contain(&frame, "ke.old"),
        "retired ke.old leaked into active frame sections: {frame}"
    );
    assert!(
        !frame_active_sections_contain(&frame, "ke.revoked"),
        "revoked ke.revoked leaked into active frame sections: {frame}"
    );
    assert_eq!(
        frame["completeness_flags"]["suppressed_reasons"]["ke.old"], "superseded",
        "frame must record superseded reason for ke.old: {frame}"
    );
    assert_eq!(
        frame["completeness_flags"]["suppressed_reasons"]["ke.revoked"], "revoked",
        "frame must record revoked reason for ke.revoked: {frame}"
    );

    // 13. MCP mind_knowledge_supersede & mind_knowledge_revoke (without vs with --allow-admin-writes)
    let unprivileged_reqs = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string(),
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {
                "name": TOOL_KNOWLEDGE_SUPERSEDE,
                "arguments": {
                    "entry_id": "ke.mcp.old",
                    "expected_base_revision": 1,
                    "superseding_entry_id": "ke.mcp.new",
                    "idempotency_key": "mcp-sup-denied"
                }
            }
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {
                "name": TOOL_KNOWLEDGE_REVOKE,
                "arguments": {
                    "entry_id": "ke.mcp.rev",
                    "idempotency_key": "mcp-rev-denied"
                }
            }
        })
        .to_string(),
    ];
    let unpriv_resps = run_mcp_session(&root, &mind_id, OWNER, false, &unprivileged_reqs);
    let default_listed: Vec<&str> = unpriv_resps[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(default_listed, DEFAULT_MCP_TOOLS);
    assert!(!default_listed.contains(&TOOL_KNOWLEDGE_SUPERSEDE));
    assert!(!default_listed.contains(&TOOL_KNOWLEDGE_REVOKE));
    assert_eq!(unpriv_resps[1]["result"]["isError"], true);
    assert_eq!(
        parse_tool_payload(&unpriv_resps[1], "mcp supersede denied")["code"],
        "ADMIN_WRITES_DISABLED"
    );
    assert_eq!(unpriv_resps[2]["result"]["isError"], true);
    assert_eq!(
        parse_tool_payload(&unpriv_resps[2], "mcp revoke denied")["code"],
        "ADMIN_WRITES_DISABLED"
    );

    let admin_reqs = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string(),
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {
                "name": TOOL_KNOWLEDGE_SUPERSEDE,
                "arguments": {
                    "entry_id": "ke.mcp.old",
                    "expected_base_revision": 1,
                    "superseding_entry_id": "ke.mcp.new",
                    "idempotency_key": "mcp-sup-ok"
                }
            }
        })
        .to_string(),
        json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {
                "name": TOOL_KNOWLEDGE_REVOKE,
                "arguments": {
                    "entry_id": "ke.mcp.rev",
                    "expected_base_revision": 1,
                    "idempotency_key": "mcp-rev-ok"
                }
            }
        })
        .to_string(),
    ];
    let admin_resps = run_mcp_session(&root, &mind_id, OWNER, true, &admin_reqs);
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
    assert!(admin_listed.contains(&TOOL_KNOWLEDGE_SUPERSEDE));
    assert!(admin_listed.contains(&TOOL_KNOWLEDGE_REVOKE));

    assert_eq!(
        admin_resps[1]["result"]["isError"], false,
        "{}",
        admin_resps[1]
    );
    let mcp_sup = parse_tool_payload(&admin_resps[1], "mcp supersede ok");
    assert_eq!(mcp_sup["entry_id"], "ke.mcp.old");
    assert_eq!(mcp_sup["superseded_by"], "ke.mcp.new");
    assert_eq!(mcp_sup["replayed"], false);

    assert_eq!(
        admin_resps[2]["result"]["isError"], false,
        "{}",
        admin_resps[2]
    );
    let mcp_rev = parse_tool_payload(&admin_resps[2], "mcp revoke ok");
    assert_eq!(mcp_rev["entry_id"], "ke.mcp.rev");
    assert!(mcp_rev["superseded_by"].is_null());
    assert_eq!(mcp_rev["replayed"], false);
}

#[test]
fn three_process_concurrent_shared_sqlite_review_and_auto_promote() {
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

    // Bootstrap Mind, subject, and worker grants before holding the writer lock.
    let created = parse_json_stdout(
        &bin()
            .envs(tenant_env)
            .args([
                "mind",
                "create",
                "--display-name",
                "3-Proc SharedSqlite Mind",
                "--json",
            ])
            .output()
            .expect("mind create"),
        "mind create",
    );
    let mind_id = created["mind_id"].as_str().expect("mind_id").to_owned();

    let owner_env = [
        ("MINDCORE_AUTHORITY_ROOT", root.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_MIND_ID", mind_id.as_str()),
        ("MINDCORE_PRINCIPAL_ID", OWNER),
        ("MINDCORE_MODE", "auto"),
    ];

    parse_json_stdout(
        &bin()
            .envs(owner_env)
            .args(["subject", "ensure", "--subject", SUBJECT, "--json"])
            .output()
            .expect("subject ensure"),
        "subject ensure",
    );

    for (grantee, caps, key) in [
        (WORKER_A, "capture,recall,review,records_write", "grt-wa"),
        (WORKER_B, "capture,recall,review,records_write", "grt-wb"),
        (LIMITED, "capture,recall", "grt-lim"),
    ] {
        parse_json_stdout(
            &bin()
                .envs(owner_env)
                .args([
                    "--allow-admin-writes",
                    "--json",
                    "grant",
                    "issue",
                    "--grantee",
                    grantee,
                    "--capability",
                    caps,
                    "--subject",
                    SUBJECT,
                    "--idempotency-key",
                    key,
                ])
                .output()
                .expect("grant issue"),
            &format!("grant issue {grantee}"),
        );
    }

    // Seed one pending candidate to test review with vs without --journal-dir under SharedSqlite.
    let seeded_pending = parse_json_stdout(
        &bin()
            .envs(owner_env)
            .args([
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "Pending candidate tested with and without journal-dir.",
                "--idempotency-key",
                "cap-journal-gate",
                "--source-id",
                "notes/gate",
                "--quote-span",
                r#"{"byte_start":0,"byte_end":18}"#,
                "--json",
            ])
            .output()
            .expect("seed pending"),
        "seed pending",
    );
    let gate_candidate_id = seeded_pending["response"]["result"]["candidate_ids"][0]
        .as_str()
        .expect("gate candidate_id")
        .to_owned();

    // Process 1 (parent test process): hold the active ReadWrite companion lock open.
    let holder = futures_executor::block_on(async {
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

    // Confirm child sees shared_sqlite mode.
    let child_status = parse_json_stdout(
        &bin()
            .envs(owner_env)
            .args(["status", "--json"])
            .output()
            .expect("child status"),
        "child status",
    );
    assert_eq!(child_status["access_mode"], "shared_sqlite");

    // Processes 2 and 3 run concurrently WITHOUT --journal-dir.
    let root_a = root.clone();
    let mind_a = mind_id.clone();
    let handle_a = thread::spawn(move || {
        let out = bin()
            .env("MINDCORE_AUTHORITY_ROOT", &root_a)
            .env("MINDCORE_TENANT", TENANT)
            .env("MINDCORE_MIND_ID", &mind_a)
            .env("MINDCORE_PRINCIPAL_ID", WORKER_A)
            .env("MINDCORE_MODE", "auto")
            .args([
                "--allow-admin-writes",
                "--json",
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "Concurrent auto-promote from worker A.",
                "--idempotency-key",
                "cap-proc-a",
                "--source-id",
                "notes/proc-a",
                "--quote-span",
                r#"{"byte_start":0,"byte_end":16}"#,
                "--auto-promote",
            ])
            .output()
            .expect("spawn worker A");
        let parsed = parse_json_stdout(&out, "worker A capture --auto-promote");
        assert_eq!(parsed["auto_promote"], true);
        assert_eq!(parsed["replayed"], false);
        assert_eq!(parsed["promotions"][0]["replayed"], false);
        parsed
    });

    let root_b = root.clone();
    let mind_b = mind_id.clone();
    let handle_b = thread::spawn(move || {
        let cap = parse_json_stdout(
            &bin()
                .env("MINDCORE_AUTHORITY_ROOT", &root_b)
                .env("MINDCORE_TENANT", TENANT)
                .env("MINDCORE_MIND_ID", &mind_b)
                .env("MINDCORE_PRINCIPAL_ID", WORKER_B)
                .env("MINDCORE_MODE", "auto")
                .args([
                    "capture",
                    "--subject",
                    SUBJECT,
                    "--content",
                    "Concurrent capture+review from worker B.",
                    "--idempotency-key",
                    "cap-proc-b",
                    "--source-id",
                    "notes/proc-b",
                    "--quote-span",
                    r#"{"byte_start":0,"byte_end":16}"#,
                    "--json",
                ])
                .output()
                .expect("spawn worker B capture"),
            "worker B capture",
        );
        let cand_id = cap["response"]["result"]["candidate_ids"][0]
            .as_str()
            .expect("worker B candidate_id")
            .to_owned();
        let rev = parse_json_stdout(
            &bin()
                .env("MINDCORE_AUTHORITY_ROOT", &root_b)
                .env("MINDCORE_TENANT", TENANT)
                .env("MINDCORE_MIND_ID", &mind_b)
                .env("MINDCORE_PRINCIPAL_ID", WORKER_B)
                .env("MINDCORE_MODE", "auto")
                .args([
                    "--allow-admin-writes",
                    "--json",
                    "review",
                    "--candidate-id",
                    &cand_id,
                    "--decision-json",
                    r#"{"action":"promote"}"#,
                    "--idempotency-key",
                    "rev-proc-b",
                ])
                .output()
                .expect("spawn worker B review"),
            "worker B review",
        );
        assert_eq!(rev["replayed"], false);
    });

    let out_a = handle_a.join().expect("worker A thread panicked");
    handle_b.join().expect("worker B thread panicked");

    // Limited principal (no `review` grant) without --journal-dir -> NOT_AUTHORIZED (exit 3).
    let limited_out = bin()
        .env("MINDCORE_AUTHORITY_ROOT", &root)
        .env("MINDCORE_TENANT", TENANT)
        .env("MINDCORE_MIND_ID", &mind_id)
        .env("MINDCORE_PRINCIPAL_ID", LIMITED)
        .env("MINDCORE_MODE", "auto")
        .args([
            "--allow-admin-writes",
            "--json",
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "Should refuse without review grant.",
            "--idempotency-key",
            "cap-limited",
            "--source-id",
            "notes/lim",
            "--quote-span",
            r#"{"byte_start":0,"byte_end":10}"#,
            "--auto-promote",
        ])
        .output()
        .expect("limited auto-promote");
    assert_json_error(
        &limited_out,
        3,
        "NOT_AUTHORIZED",
        "limited principal auto-promote in shared_sqlite",
    );

    // WITH --journal-dir in shared_sqlite -> both review and capture --auto-promote refuse READ_ONLY_SECONDARY.
    let ap_with_journal = bin()
        .envs(owner_env)
        .env("MINDCORE_JOURNAL_DIR", &journal)
        .args([
            "--allow-admin-writes",
            "--json",
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "Should refuse with journal-dir.",
            "--idempotency-key",
            "cap-with-journal",
            "--source-id",
            "notes/j",
            "--quote-span",
            r#"{"byte_start":0,"byte_end":10}"#,
            "--auto-promote",
        ])
        .output()
        .expect("auto-promote with journal");
    assert_json_error(
        &ap_with_journal,
        3,
        "READ_ONLY_SECONDARY",
        "capture --auto-promote with --journal-dir in shared_sqlite",
    );

    let review_with_journal = bin()
        .envs(owner_env)
        .env("MINDCORE_JOURNAL_DIR", &journal)
        .args([
            "--allow-admin-writes",
            "--json",
            "review",
            "--candidate-id",
            &gate_candidate_id,
            "--decision-json",
            r#"{"action":"promote"}"#,
            "--idempotency-key",
            "rev-with-journal",
        ])
        .output()
        .expect("review with journal");
    assert_json_error(
        &review_with_journal,
        3,
        "READ_ONLY_SECONDARY",
        "review with --journal-dir in shared_sqlite",
    );

    // WITHOUT --journal-dir in shared_sqlite -> review on that same pending candidate succeeds.
    let review_no_journal = parse_json_stdout(
        &bin()
            .envs(owner_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "review",
                "--candidate-id",
                &gate_candidate_id,
                "--decision-json",
                r#"{"action":"promote"}"#,
                "--idempotency-key",
                "rev-no-journal",
            ])
            .output()
            .expect("review without journal"),
        "review without journal in shared_sqlite",
    );
    assert_eq!(review_no_journal["replayed"], false);

    // Close the parent writer handle cleanly.
    let (auth, db) = holder;
    futures_executor::block_on(async {
        db.connection.close().await.expect("close parent db");
    });
    drop(db);
    drop(auth);

    // Verify all 3 promoted records persisted and are recallable.
    let recalled = parse_json_stdout(
        &bin()
            .envs(owner_env)
            .args([
                "recall-context",
                "--subject",
                SUBJECT,
                "--max-tokens",
                "4096",
                "--json",
            ])
            .output()
            .expect("recall-context after 3-proc"),
        "recall-context after 3-proc",
    );
    let records = recalled["records"].as_array().expect("records array");
    let texts: Vec<&str> = records
        .iter()
        .filter_map(|r| r["content"]["text"].as_str())
        .collect();
    let rec_ids: Vec<&str> = records
        .iter()
        .filter_map(|r| r["record_id"].as_str())
        .collect();
    let worker_a_rec_id = out_a["promotions"][0]["response"]["result"]["record_ids"][0]
        .as_str()
        .expect("worker A record_id");
    assert_eq!(records.len(), 3, "expected 3 persisted records: {texts:?}");
    assert!(
        rec_ids.contains(&worker_a_rec_id),
        "missing worker A record_id {worker_a_rec_id} in {rec_ids:?}"
    );
    assert!(texts.iter().any(|t| t.contains("worker A")));
    assert!(texts.iter().any(|t| t.contains("worker B")));
    assert!(texts.iter().any(|t| t.contains("Pending candidate")));
}
