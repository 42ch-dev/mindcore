//! F2: blank-agent MCP closure and opt-in embed loopback test.
//!
//! The blank-agent flow bootstraps an authority/Mind/grants through the real CLI, then speaks only
//! stdio JSON-RPC MCP using the advertised `tools/list` schemas: capture (typed provenance) ->
//! `mind_knowledge_put` shorthand -> `mind_cognition_append` -> `mind_recall_context`/`mind_frame`,
//! plus top-level `WRITE_LINT_FAILED` refusals, admin gating, idempotent replay, and a live-grant
//! revocation check. Under `--features embed` a deterministic loopback `127.0.0.1` embeddings
//! server drives `reindex` / `mind_reindex_vectors` and asserts the vector path serves search and
//! frame.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};
use tempfile::TempDir;

const TENANT: &str = "acme";
const OWNER: &str = "agent_pm";
const SUBJECT: &str = "subj_f2";
const DOC_ID: &str = "spec.policy";
const DOC_BYTES: &str = "# Policy\n\nConcurrent WAL reads stay lock-free.\n";

fn bin() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_mindcore"));
    cmd.env_remove("MINDCORE_EMBED_ENDPOINT");
    cmd.env_remove("MINDCORE_EMBED_MODEL");
    cmd
}

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    mind_id: String,
}

fn cli_env(root: &Path, mind_id: &str, principal: &str) -> Vec<(&'static str, String)> {
    vec![
        (
            "MINDCORE_AUTHORITY_ROOT",
            root.to_string_lossy().into_owned(),
        ),
        ("MINDCORE_TENANT", TENANT.to_owned()),
        ("MINDCORE_MIND_ID", mind_id.to_owned()),
        ("MINDCORE_PRINCIPAL_ID", principal.to_owned()),
        ("MINDCORE_MODE", "auto".to_owned()),
    ]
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

/// Bootstrap an authority, Mind, and subject through the real CLI (`init`), then issue the owner's
/// grants through `grant issue --allow-admin-writes` so the flow starts from the least-privilege
/// CLI path rather than test-only APIs.
fn bootstrap() -> Fixture {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let mind_id = "mind_f2".to_owned();
    let env = cli_env(&root, &mind_id, OWNER);

    parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args(["init", "--subject", SUBJECT, "--json"])
            .output()
            .expect("init"),
        "init",
    );

    // Seed one source document through the admin-gated CLI so captures can cite a real span.
    parse_json_stdout(
        &bin()
            .envs(env)
            .args([
                "--allow-admin-writes",
                "--json",
                "source",
                "write",
                "--entry-id",
                DOC_ID,
                "--text",
                DOC_BYTES,
                "--request-id",
                "f2-src-doc-1",
            ])
            .output()
            .expect("source write"),
        "source write",
    );

    Fixture {
        _temp: temp,
        root,
        mind_id,
    }
}

/// Issue a grant for one principal via the CLI and answer the issued grant id/revision.
fn issue_grant(fixture: &Fixture, grantee: &str, capability: &str, key: &str) -> (String, u64) {
    let env = cli_env(&fixture.root, &fixture.mind_id, OWNER);
    let issued = parse_json_stdout(
        &bin()
            .envs(env)
            .args([
                "--allow-admin-writes",
                "--json",
                "grant",
                "issue",
                "--grantee",
                grantee,
                "--capability",
                capability,
                "--idempotency-key",
                key,
            ])
            .output()
            .expect("grant issue"),
        "grant issue",
    );
    let grant_id = issued["result"]["grant_id"]
        .as_str()
        .expect("grant id")
        .to_owned();
    let revision = issued["result"]["revision"]
        .as_u64()
        .expect("grant revision");
    (grant_id, revision)
}

/// Run one stdio MCP session with the given principal and admin flag, returning every JSON-RPC
/// response line.
fn run_mcp(
    fixture: &Fixture,
    principal: &str,
    allow_admin: bool,
    extra_env: &[(&str, &str)],
    requests: &[String],
) -> Vec<Value> {
    let mut cmd = bin();
    cmd.envs(cli_env(&fixture.root, &fixture.mind_id, principal));
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    if allow_admin {
        cmd.arg("--allow-admin-writes");
    }
    cmd.arg("mcp");
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mcp");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        for request in requests {
            stdin.write_all(request.as_bytes()).expect("write request");
            stdin.write_all(b"\n").expect("write newline");
        }
        stdin.flush().expect("flush stdin");
    }
    let stdout = child.stdout.take().expect("stdout");
    let reader = BufReader::new(stdout);
    let mut responses = Vec::new();
    for line in reader.lines() {
        let line = line.expect("read stdout line");
        let parsed: Value = serde_json::from_str(&line)
            .unwrap_or_else(|err| panic!("non JSON-RPC line ({err}): {line:?}"));
        assert_eq!(
            parsed["jsonrpc"], "2.0",
            "response missing jsonrpc: {parsed}"
        );
        responses.push(parsed);
    }
    let status = child.wait().expect("wait mcp");
    assert!(status.success(), "mcp exited non-zero: {status:?}");
    responses
}

fn tool_call(id: u64, name: &str, arguments: Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments }
    })
    .to_string()
}

fn tool_payload(resp: &Value, ctx: &str) -> Value {
    assert_eq!(
        resp["result"]["isError"], false,
        "{ctx}: expected success, got {resp}"
    );
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{ctx}: missing content[0].text in {resp}"));
    serde_json::from_str(text)
        .unwrap_or_else(|err| panic!("{ctx}: invalid payload ({err}): {text}"))
}

fn tool_error_payload(resp: &Value, ctx: &str) -> Value {
    assert_eq!(
        resp["result"]["isError"], true,
        "{ctx}: expected isError true, got {resp}"
    );
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{ctx}: missing content[0].text in {resp}"));
    serde_json::from_str(text).unwrap_or_else(|err| panic!("{ctx}: invalid error ({err}): {text}"))
}

fn assert_write_lint_failed(resp: &Value, ctx: &str) -> Value {
    let payload = tool_error_payload(resp, ctx);
    assert_eq!(
        payload["code"].as_str(),
        Some("WRITE_LINT_FAILED"),
        "{ctx}: unexpected payload: {payload}"
    );
    let violations = payload["details"]["violations"]
        .as_array()
        .unwrap_or_else(|| panic!("{ctx}: missing details.violations: {payload}"));
    assert!(!violations.is_empty(), "{ctx}: empty violations");
    for violation in violations {
        for member in ["rule", "field", "message", "hint"] {
            assert!(
                violation[member]
                    .as_str()
                    .is_some_and(|value| !value.is_empty()),
                "{ctx}: violation lacks {member}: {violation}"
            );
        }
    }
    payload
}

/// Counts the blank-agent flow's scripted tool calls and every `INVALID_INPUT` envelope returned
/// by them, parsed from the JSON-RPC response before any assertion can panic.
struct BlankFlow {
    calls: usize,
    invalid_inputs: usize,
}

impl BlankFlow {
    fn new() -> Self {
        Self {
            calls: 0,
            invalid_inputs: 0,
        }
    }

    fn call(
        &mut self,
        fixture: &Fixture,
        principal: &str,
        allow_admin: bool,
        extra_env: &[(&str, &str)],
        requests: &[String],
    ) -> Vec<Value> {
        let responses = run_mcp(fixture, principal, allow_admin, extra_env, requests);
        for resp in &responses {
            let Some(content) = resp["result"]["content"].as_array() else {
                continue;
            };
            self.calls += 1;
            if resp["result"]["isError"] != json!(true) {
                continue;
            }
            let Some(text) = content.first().and_then(|item| item["text"].as_str()) else {
                continue;
            };
            if let Ok(payload) = serde_json::from_str::<Value>(text) {
                if payload["code"] == "INVALID_INPUT" {
                    self.invalid_inputs += 1;
                }
            }
        }
        responses
    }
}

fn assert_cli_error(
    output: &std::process::Output,
    expected_exit: i32,
    expected_code: &str,
    ctx: &str,
) -> Value {
    assert_eq!(
        output.status.code(),
        Some(expected_exit),
        "{ctx}: wrong exit code; stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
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
    err
}

fn listed_names(resp: &Value) -> Vec<String> {
    resp["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name").to_owned())
        .collect()
}

fn find_tool<'a>(list_resp: &'a Value, name: &str) -> &'a Value {
    list_resp["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .find(|tool| tool["name"] == name)
        .unwrap_or_else(|| panic!("tool '{name}' missing from tools/list"))
}

/// Assert a tool advertises a complete JSON schema: object root, description, properties, and the
/// expected required inputs.
fn assert_complete_schema(list_resp: &Value, name: &str, required: &[&str]) {
    let tool = find_tool(list_resp, name);
    assert!(
        tool["description"]
            .as_str()
            .is_some_and(|value| !value.trim().is_empty()),
        "{name}: missing description: {tool}"
    );
    let schema = &tool["inputSchema"];
    assert_eq!(schema["type"], "object", "{name}: schema root: {schema}");
    assert!(
        schema["additionalProperties"] != json!(false),
        "{name}: shorthand and raw forms must both be accepted: {schema}"
    );
    let properties = schema["properties"]
        .as_object()
        .unwrap_or_else(|| panic!("{name}: missing properties: {schema}"));
    assert!(!properties.is_empty(), "{name}: empty properties");
    for (property, spec) in properties {
        assert!(
            spec.get("description")
                .and_then(Value::as_str)
                .is_some_and(|value| !value.trim().is_empty()),
            "{name}: property '{property}' lacks a description: {spec}"
        );
    }
    let required_list: Vec<&str> = schema["required"]
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    for field in required {
        assert!(
            required_list.contains(field),
            "{name}: schema missing required '{field}': {schema}"
        );
    }
}

#[test]
fn f2_blank_agent_mcp_closure_flow() {
    let fixture = bootstrap();
    let env = cli_env(&fixture.root, &fixture.mind_id, OWNER);

    // A worker principal gets two separate grants: a capture grant that is later revoked, and a
    // recall grant that keeps the Mind visible so a revoked capture is refused by admission
    // rather than hidden at open.
    let (worker_grant_id, worker_grant_rev) =
        issue_grant(&fixture, "agent_worker", "capture", "f2-grant-worker-1");
    assert!(worker_grant_id.starts_with("grt_"));
    assert_eq!(worker_grant_rev, 1);
    let (worker_recall_grant, _) =
        issue_grant(&fixture, "agent_worker", "recall", "f2-grant-worker-2");
    assert!(worker_recall_grant.starts_with("grt_"));

    // --- 0. Blank agent reads the embedded skill before touching tools. ---
    let skill_out = bin().arg("--skill").output().expect("run --skill");
    assert!(
        skill_out.status.success(),
        "--skill failed: {}",
        String::from_utf8_lossy(&skill_out.stderr)
    );
    let skill = String::from_utf8(skill_out.stdout).expect("utf8 skill");
    for needle in [
        "mind_capture",
        "mind_knowledge_put",
        "mind_cognition_append",
        "mind_recall_context",
        "mind_frame",
        "WRITE_LINT_FAILED",
        "Shorthand Inputs",
    ] {
        assert!(
            skill.contains(needle),
            "--skill output must document '{needle}'"
        );
    }

    // --- 1. tools/list advertises the new tools with complete JSON Schemas. ---
    let list_resp = run_mcp(
        &fixture,
        OWNER,
        true,
        &[],
        &[r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.to_owned()],
    );
    let capture_tool = find_tool(&list_resp[0], "mind_capture");
    assert_eq!(capture_tool["inputSchema"]["type"], "object");
    let capture_required: Vec<&str> = capture_tool["inputSchema"]["required"]
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    for field in ["subject", "content", "idempotency_key"] {
        assert!(
            capture_required.contains(&field),
            "mind_capture schema missing required '{field}'"
        );
    }
    assert_complete_schema(&list_resp[0], "mind_knowledge_put", &["idempotency_key"]);
    assert_complete_schema(
        &list_resp[0],
        "mind_cognition_append",
        &["expected_carrier_revision", "idempotency_key"],
    );
    assert_complete_schema(&list_resp[0], "mind_lint_write", &["kind"]);
    assert_complete_schema(
        &list_resp[0],
        "mind_review",
        &["candidate_id", "idempotency_key"],
    );
    // Shorthand enums/defaults on the LLM-facing tools.
    let cognition_schema = &find_tool(&list_resp[0], "mind_cognition_append")["inputSchema"];
    assert_eq!(
        cognition_schema["properties"]["kind"]["enum"],
        json!(["belief"])
    );
    assert_eq!(cognition_schema["properties"]["kind"]["default"], "belief");
    assert_eq!(cognition_schema["properties"]["q_value"]["default"], 0.8);
    assert!(
        cognition_schema["properties"]["holder_id"]
            .get("default")
            .is_none(),
        "holder_id must not hardcode a carrier default; the carrier entry id comes from mind_status"
    );
    assert!(cognition_schema["properties"]["holder_id"]["description"]
        .as_str()
        .unwrap_or("")
        .contains("carrier_entry_id"));
    let knowledge_schema = &find_tool(&list_resp[0], "mind_knowledge_put")["inputSchema"];
    assert_eq!(
        knowledge_schema["properties"]["entry_type"]["default"],
        "fact"
    );
    assert_eq!(
        knowledge_schema["properties"]["status"]["default"],
        "confirmed"
    );
    let review_schema = &find_tool(&list_resp[0], "mind_review")["inputSchema"];
    assert_eq!(
        review_schema["properties"]["action"]["enum"],
        json!(["promote", "fragment", "drop"])
    );
    // The embed-gated tool is not advertised without configuration.
    assert!(!listed_names(&list_resp[0]).contains(&"mind_reindex_vectors".to_owned()));

    // --- 2. Blank-agent flow driven only through advertised tools. ---
    // A blank agent sends its first call directly; we count INVALID_INPUT refusals across every
    // scripted call in the flow via BlankFlow and make the real call count explicit.
    let mut flow = BlankFlow::new();
    let capture_req = tool_call(
        10,
        "mind_capture",
        json!({
            "subject": SUBJECT,
            "content": "Concurrent WAL reads stay lock-free on mindcore.",
            "idempotency_key": "f2-cap-1",
            "extensions": {
                "mindcore": {
                    "source_id": DOC_ID,
                    "quote_span": { "byte_start": 10, "byte_end": 40 }
                }
            }
        }),
    );

    // 2a. capture -> knowledge put shorthand -> cognition append -> recall/frame.
    let capture_resp = flow.call(
        &fixture,
        OWNER,
        true,
        &[],
        std::slice::from_ref(&capture_req),
    );
    let captured = tool_payload(&capture_resp[0], "mind_capture");
    assert_eq!(captured["replayed"], false, "capture: {captured}");
    assert!(
        captured["response"]["result"]["candidate_ids"][0].is_string(),
        "capture must report a candidate id: {captured}"
    );

    // 2b. mind_knowledge_put shorthand, no raw entry.
    let put_req = tool_call(
        11,
        "mind_knowledge_put",
        json!({
            "canonical_name": "WAL Concurrency Policy",
            "summary": "Concurrent WAL reads stay lock-free in mindcore.",
            "text": "Reads take a shared snapshot and never block writers.",
            "tags": ["policy", "wal"],
            "entry_id": "ke.wal_concurrency",
            "source_id": DOC_ID,
            "idempotency_key": "f2-kp-1"
        }),
    );
    let put_resp = flow.call(&fixture, OWNER, true, &[], std::slice::from_ref(&put_req));
    let put = tool_payload(&put_resp[0], "mind_knowledge_put");
    assert_eq!(put["entry"]["entry_id"], "ke.wal_concurrency");
    assert_eq!(put["entry"]["canonical_name"], "WAL Concurrency Policy");
    assert_eq!(put["entry"]["entry_type"], "fact");
    assert_eq!(put["entry"]["status"], "confirmed");
    assert_eq!(put["entry"]["body"]["tags"], json!(["policy", "wal"]));
    assert_eq!(put["replayed"], false);
    let evidence_id = put["entry"]["entry_id"]
        .as_str()
        .expect("knowledge entry id")
        .to_owned();

    // 2c. mind_cognition_append citing the real evidence entry.
    let append_args = json!({
        "statement": "Concurrent WAL reads stay lock-free on mindcore.",
        "evidence": [evidence_id],
        "record_id": "cog_f2_wal",
        "q_value": 0.8,
        "assessed_at": "2026-12-30T00:00:00Z",
        "effective_at": "2026-12-30T00:00:00Z",
        "expected_carrier_revision": 1,
        "idempotency_key": "f2-cog-1"
    });
    let append_req = tool_call(12, "mind_cognition_append", append_args.clone());
    let append_resp = flow.call(
        &fixture,
        OWNER,
        true,
        &[],
        std::slice::from_ref(&append_req),
    );
    let appended = tool_payload(&append_resp[0], "mind_cognition_append");
    assert_eq!(appended["record_id"], "cog_f2_wal");
    assert_eq!(appended["carrier_revision"], 2);
    assert_eq!(appended["append_seq"], 1);
    assert_eq!(appended["replayed"], false);
    assert!(appended["receipt"]["receipt_id"].is_string());

    // 2d. Idempotent replay returns the recorded outcome.
    let replay_resp = flow.call(&fixture, OWNER, true, &[], &[append_req]);
    let replayed = tool_payload(&replay_resp[0], "mind_cognition_append replay");
    assert_eq!(replayed["replayed"], true);
    assert_eq!(
        replayed["receipt"]["receipt_id"],
        appended["receipt"]["receipt_id"]
    );
    assert_eq!(replayed["carrier_revision"], 2);

    // 2e. mind_recall_context and mind_frame see the captured pending candidate, knowledge entry,
    // and appended cognition.
    let recall_req = tool_call(
        13,
        "mind_recall_context",
        json!({ "subject": SUBJECT, "max_tokens": 2048 }),
    );
    let frame_req = tool_call(
        14,
        "mind_frame",
        json!({
            "subject": SUBJECT,
            "query": "Concurrent WAL reads",
            "budget": 4096,
            "now": "2026-12-30T00:00:00Z"
        }),
    );
    let read_resps = flow.call(&fixture, OWNER, true, &[], &[recall_req, frame_req]);
    let pack = tool_payload(&read_resps[0], "mind_recall_context");
    assert!(
        pack["knowledge"]
            .as_array()
            .expect("knowledge array")
            .iter()
            .any(|entry| entry["entry_id"] == "ke.wal_concurrency"),
        "recall-context must include the written knowledge entry: {pack}"
    );
    let frame = tool_payload(&read_resps[1], "mind_frame");
    assert_eq!(frame["m0"], fixture.mind_id);
    assert!(
        frame["fact_knowledge"]
            .as_array()
            .expect("fact_knowledge array")
            .iter()
            .any(|item| item["entry_id"] == "ke.wal_concurrency"),
        "frame must surface the fact knowledge entry: {frame}"
    );
    assert!(
        frame.to_string().contains("cog_f2_wal"),
        "frame cognition must carry the appended record: {frame}"
    );
    assert_eq!(
        frame["completeness_flags"]["retrieval_readiness"]["lexical"],
        "served"
    );
    assert_eq!(
        frame["completeness_flags"]["retrieval_readiness"]["vector"], "unavailable",
        "the default binary has no embedder: {frame}"
    );

    // --- 3. Refusals: fabricated evidence and secret-bearing content. ---
    let fabricated_req = tool_call(
        20,
        "mind_cognition_append",
        json!({
            "statement": "a fabricated claim",
            "evidence": ["ke.does_not_exist"],
            "record_id": "cog_f2_fabricated",
            "expected_carrier_revision": 2,
            "idempotency_key": "f2-cog-fab"
        }),
    );
    let fabricated_resp = flow.call(&fixture, OWNER, true, &[], &[fabricated_req]);
    let fabricated_err = assert_write_lint_failed(&fabricated_resp[0], "fabricated evidence");
    assert!(
        fabricated_err["details"]["violations"]
            .as_array()
            .expect("violations")
            .iter()
            .any(|violation| violation["rule"] == "evidence_unavailable"),
        "fabricated evidence must raise evidence_unavailable: {fabricated_err}"
    );

    let secret_req = tool_call(
        21,
        "mind_knowledge_put",
        json!({
            "canonical_name": "Leaked Secret",
            "summary": "token ghp_1234567890abcdef",
            "idempotency_key": "f2-kp-secret"
        }),
    );
    let secret_resp = flow.call(&fixture, OWNER, true, &[], &[secret_req]);
    let secret_err = assert_write_lint_failed(&secret_resp[0], "secret knowledge");
    assert!(
        !secret_err.to_string().contains("1234567890"),
        "the secret must never be echoed: {secret_err}"
    );
    assert!(
        secret_err["details"]["violations"]
            .as_array()
            .expect("violations")
            .iter()
            .any(|violation| violation["rule"] == "secret_leak"),
        "secret content must raise secret_leak: {secret_err}"
    );

    let secret_capture_req = tool_call(
        22,
        "mind_capture",
        json!({
            "subject": SUBJECT,
            "content": "token ghp_1234567890abcdef",
            "idempotency_key": "f2-cap-secret",
            "extensions": {
                "mindcore": {
                    "source_id": DOC_ID,
                    "quote_span": { "byte_start": 0, "byte_end": 8 }
                }
            }
        }),
    );
    let secret_capture_resp = flow.call(&fixture, OWNER, true, &[], &[secret_capture_req]);
    assert_write_lint_failed(&secret_capture_resp[0], "secret capture");

    // Refusals wrote nothing: only the original knowledge entry and carrier exist.
    let knowledge_list = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args(["knowledge", "list", "--json"])
            .output()
            .expect("knowledge list"),
        "knowledge list after refusals",
    );
    let listed_ids: Vec<&str> = knowledge_list["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .filter_map(|entry| entry["entry_id"].as_str())
        .collect();
    assert!(listed_ids.contains(&"ke.wal_concurrency"));
    assert!(!listed_ids.contains(&"ke.leaked_secret"));
    let cognition_read = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args(["cognition", "--json"])
            .output()
            .expect("cognition read"),
        "cognition read after refusals",
    );
    assert_eq!(cognition_read["carrier_revision"], 2);
    assert_eq!(
        cognition_read["records"].as_array().expect("records").len(),
        1
    );

    // --- 4. Admin gating: mind_cognition_append hidden and refused without --allow-admin-writes. ---
    let denied_reqs = vec![
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.to_owned(),
        tool_call(
            2,
            "mind_cognition_append",
            json!({
                "statement": "denied",
                "evidence": ["ke.wal_concurrency"],
                "expected_carrier_revision": 2,
                "idempotency_key": "f2-cog-denied"
            }),
        ),
    ];
    let denied_resps = flow.call(&fixture, OWNER, false, &[], &denied_reqs);
    let default_names = listed_names(&denied_resps[0]);
    assert!(!default_names.contains(&"mind_cognition_append".to_owned()));
    assert!(default_names.contains(&"mind_capture".to_owned()));
    let denied_payload = tool_error_payload(&denied_resps[1], "mind_cognition_append denied");
    assert_eq!(denied_payload["code"], "ADMIN_WRITES_DISABLED");

    // --- 5. Live-grant refusal leaves the store unchanged. ---
    // Revoke the worker's capture grant, then have the worker attempt a capture.
    parse_json_stdout(
        &bin()
            .envs(env.clone())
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
                "f2-grant-revoke-1",
            ])
            .output()
            .expect("grant revoke"),
        "grant revoke",
    );
    let worker_attempt = tool_call(
        1,
        "mind_capture",
        json!({
            "subject": SUBJECT,
            "content": "capture after grant revocation",
            "idempotency_key": "f2-worker-cap-after",
            "extensions": {
                "mindcore": {
                    "source_id": DOC_ID,
                    "quote_span": { "byte_start": 0, "byte_end": 8 }
                }
            }
        }),
    );
    let worker_resp = flow.call(&fixture, "agent_worker", false, &[], &[worker_attempt]);
    let worker_err = tool_error_payload(&worker_resp[0], "revoked capture");
    assert_eq!(
        worker_err["code"], "NOT_AUTHORIZED",
        "revoked principal must be refused: {worker_err}"
    );
    // The worker's revoked attempt wrote nothing: the owner's knowledge/cognition counts and the
    // pending candidate count stay at the pre-attempt state.
    let candidates = parse_json_stdout(
        &bin()
            .envs(cli_env(&fixture.root, &fixture.mind_id, OWNER))
            .args(["candidates", "list", "--subject", SUBJECT, "--json"])
            .output()
            .expect("candidates list"),
        "candidates list",
    );
    let pending = candidates["candidates"]
        .as_array()
        .expect("candidates")
        .iter()
        .filter(|candidate| candidate["status"] == "pending")
        .count();
    assert_eq!(
        pending, 1,
        "only the single blank-agent capture should be pending: {candidates}"
    );

    // --- 6. mind_lint_write is read-only and reports ok/violations. ---
    let lint_ok_req = tool_call(
        30,
        "mind_lint_write",
        json!({ "kind": "document", "text": "Concurrent WAL reads stay lock-free." }),
    );
    let lint_bad_req = tool_call(
        31,
        "mind_lint_write",
        json!({ "kind": "knowledge", "canonical_name": "Lint Secret", "summary": "token ghp_1234567890abcdef" }),
    );
    let lint_resps = flow.call(&fixture, OWNER, false, &[], &[lint_ok_req, lint_bad_req]);
    let lint_ok = tool_payload(&lint_resps[0], "mind_lint_write ok");
    assert_eq!(lint_ok, json!({ "ok": true, "violations": [] }));
    assert_write_lint_failed(&lint_resps[1], "mind_lint_write secret");

    // First-call success across every scripted tool call: computed from the real call count and
    // the real number of INVALID_INPUT envelopes counted by BlankFlow (max one retry, >= 90%).
    let calls = flow.calls;
    let invalid_input_count = flow.invalid_inputs;
    assert!(
        calls >= 6,
        "blank-agent flow recorded too few calls: {calls}"
    );
    assert!(
        invalid_input_count <= 1,
        "blank-agent flow needed {invalid_input_count} INVALID_INPUT retries across {calls} calls (max 1)"
    );
    let success_rate = 100.0 * (calls - invalid_input_count) as f64 / calls as f64;
    assert!(
        success_rate >= 90.0,
        "first-call success {success_rate:.1}% must stay at or above 90%"
    );
    println!(
        "F2_BLANK_AGENT invalid_input_count={invalid_input_count} calls={calls} first_call_success={success_rate:.1}%"
    );
}

/// AC-1: revoking a caller's live `knowledge_write` grant refuses `cognition append` (CLI) and
/// `mind_cognition_append` (MCP) with `NOT_AUTHORIZED` and leaves the store unchanged.
#[test]
fn f2_cognition_append_revoked_knowledge_write_grant_is_refused() {
    let fixture = bootstrap();
    let owner_env = cli_env(&fixture.root, &fixture.mind_id, OWNER);

    // Seed one live knowledge entry so the record cites existing evidence.
    let evidence_entry = json!({
        "entry_id": "ke.cog-evidence",
        "entry_type": "fact",
        "canonical_name": "Cog Evidence",
        "status": "confirmed",
        "schema_version": 1,
        "revision": 1,
        "body": { "summary": "the gate closes at dusk" },
        "extensions": {},
        "modules": {},
        "source_anchor": {
            "schema_version": 1,
            "source_id": DOC_ID,
            "extensions": { "mindcore": {} }
        }
    })
    .to_string();
    parse_json_stdout(
        &bin()
            .envs(owner_env.clone())
            .args([
                "--allow-admin-writes",
                "--json",
                "knowledge",
                "put",
                "--entry-json",
                &evidence_entry,
                "--idempotency-key",
                "f2-cog-evidence-1",
            ])
            .output()
            .expect("seed cognition evidence"),
        "seed cognition evidence",
    );

    // Seed one owner cognition record so the carrier exists and its revision is observable.
    let seed_record = json!({
        "kind": "belief",
        "order": 1,
        "record_id": "cog_owner_seed",
        "holder": {
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": "ke_carrier"
        },
        "target": {
            "carrier": {
                "kind": "knowledge_entry",
                "namespace": "mindcore",
                "id": "ke_carrier"
            },
            "target_id": "prop_cog_owner_seed",
            "kind": "proposition",
            "text": "the gate closes at dusk"
        },
        "assessor": {
            "kind": "principal",
            "namespace": "mindcore",
            "id": OWNER
        },
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": [{
                "kind": "knowledge_entry",
                "namespace": "mindcore",
                "id": "ke.cog-evidence"
            }]
        },
        "assessment_context": { "context_id": fixture.mind_id },
        "assessed_at": "2026-12-30T00:00:00Z",
        "effective_at": "2026-12-30T00:00:00Z",
        "view": "current",
        "q": {
            "value": 0.8,
            "assertion": "belief_attribution",
            "method": "two_witness_reports",
            "calibration": "uncalibrated"
        },
        "extensions": {}
    })
    .to_string();
    parse_json_stdout(
        &bin()
            .envs(owner_env.clone())
            .args([
                "--allow-admin-writes",
                "--json",
                "cognition",
                "append",
                "--record-json",
                &seed_record,
                "--expected-carrier-revision",
                "1",
                "--idempotency-key",
                "f2-cog-owner-seed",
            ])
            .output()
            .expect("seed cognition record"),
        "seed cognition record",
    );

    // The worker keeps a live `recall` grant so the Mind stays visible after revoking its
    // `knowledge_write` grant, making the refusal an admission `NOT_AUTHORIZED`.
    let (cog_write_grant_id, cog_write_grant_rev) = issue_grant(
        &fixture,
        "agent_cog",
        "knowledge_write",
        "f2-cog-grant-write-1",
    );
    let (cog_recall_grant, _) =
        issue_grant(&fixture, "agent_cog", "recall", "f2-cog-grant-recall-1");
    assert!(cog_recall_grant.starts_with("grt_"));

    let before = parse_json_stdout(
        &bin()
            .envs(owner_env.clone())
            .args(["cognition", "--json"])
            .output()
            .expect("cognition read before revoke"),
        "cognition read before revoke",
    );
    let carrier_revision = before["carrier_revision"]
        .as_u64()
        .expect("carrier revision");
    let record_count = before["records"].as_array().expect("records").len();

    parse_json_stdout(
        &bin()
            .envs(owner_env.clone())
            .args([
                "--allow-admin-writes",
                "--json",
                "grant",
                "revoke",
                "--grant-id",
                &cog_write_grant_id,
                "--expected-revision",
                &cog_write_grant_rev.to_string(),
                "--idempotency-key",
                "f2-cog-grant-revoke-1",
            ])
            .output()
            .expect("revoke knowledge_write grant"),
        "revoke knowledge_write grant",
    );

    let worker_env = cli_env(&fixture.root, &fixture.mind_id, "agent_cog");
    let record = json!({
        "kind": "belief",
        "order": 1,
        "record_id": "cog_revoked_writer",
        "holder": {
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": "ke_carrier"
        },
        "target": {
            "carrier": {
                "kind": "knowledge_entry",
                "namespace": "mindcore",
                "id": "ke_carrier"
            },
            "target_id": "prop_cog_revoked_writer",
            "kind": "proposition",
            "text": "the gate closes at dusk"
        },
        "assessor": {
            "kind": "principal",
            "namespace": "mindcore",
            "id": "agent_cog"
        },
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": [{
                "kind": "knowledge_entry",
                "namespace": "mindcore",
                "id": "ke.cog-evidence"
            }]
        },
        "assessment_context": { "context_id": fixture.mind_id },
        "assessed_at": "2026-12-30T00:00:00Z",
        "effective_at": "2026-12-30T00:00:00Z",
        "view": "current",
        "q": {
            "value": 0.8,
            "assertion": "belief_attribution",
            "method": "two_witness_reports",
            "calibration": "uncalibrated"
        },
        "extensions": {}
    });
    let record_json = record.to_string();

    // CLI refusal.
    let cli_out = bin()
        .envs(worker_env.clone())
        .args([
            "--allow-admin-writes",
            "--json",
            "cognition",
            "append",
            "--record-json",
            &record_json,
            "--expected-carrier-revision",
            &carrier_revision.to_string(),
            "--idempotency-key",
            "f2-cog-revoked-cli",
        ])
        .output()
        .expect("revoked cognition append cli");
    assert_cli_error(
        &cli_out,
        3,
        "NOT_AUTHORIZED",
        "revoked cognition append cli",
    );

    // MCP refusal.
    let mcp_call = tool_call(
        1,
        "mind_cognition_append",
        json!({
            "record": record,
            "expected_carrier_revision": carrier_revision,
            "idempotency_key": "f2-cog-revoked-mcp"
        }),
    );
    let mcp_resps = run_mcp(
        &fixture,
        "agent_cog",
        true,
        &[],
        std::slice::from_ref(&mcp_call),
    );
    let mcp_err = tool_error_payload(&mcp_resps[0], "revoked cognition append mcp");
    assert_eq!(
        mcp_err["code"], "NOT_AUTHORIZED",
        "revoked cognition append must be NOT_AUTHORIZED: {mcp_err}"
    );

    // Store unchanged: carrier revision and record count stay at the pre-attempt state.
    let after = parse_json_stdout(
        &bin()
            .envs(owner_env)
            .args(["cognition", "--json"])
            .output()
            .expect("cognition read after revoke"),
        "cognition read after revoke",
    );
    assert_eq!(after["carrier_revision"], before["carrier_revision"]);
    assert_eq!(
        after["records"].as_array().expect("records").len(),
        record_count
    );
}

#[cfg(feature = "embed")]
mod embed_loopback {
    use super::*;
    use std::io::Read;
    use std::net::{Shutdown, TcpListener};
    use std::thread;
    use std::time::Duration;

    const MODEL: &str = "f2-loopback-embed";
    const DIM: usize = 8;

    /// Deterministic loopback OpenAI-compatible embeddings server: every WAL concept keyword
    /// (`concurrent`, `wal`, `lock-free`) maps to the same axis so a query and a document share a
    /// vector without sharing a lexical term; other text hashes to a stable non-zero vector.
    fn embed_text(text: &str) -> Vec<f32> {
        let lower = text.to_lowercase();
        let concepts = ["concurrent", "wal", "lock-free"];
        let mut vector = vec![0.0f32; DIM];
        let mut matched = false;
        if concepts.iter().any(|keyword| lower.contains(keyword)) {
            vector[0] = 1.0;
            matched = true;
        }
        if !matched {
            let mut hash = 0xcbf2_9ce4_8422_2325u64;
            for byte in lower.as_bytes() {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            for (axis, slot) in vector.iter_mut().enumerate() {
                let mut mixed = hash ^ (axis as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                mixed ^= mixed >> 33;
                mixed = mixed.wrapping_mul(0xff51_afd7_ed55_8ccd);
                mixed ^= mixed >> 33;
                let sign = if mixed & 1 == 0 { 1.0 } else { -1.0 };
                let magnitude = 0.25 + ((mixed >> 8) & 0x7f) as f32 / 256.0;
                *slot = sign * magnitude;
            }
        }
        vector
    }

    fn find_header_end(bytes: &[u8]) -> Option<usize> {
        bytes
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|p| p + 4)
    }

    fn parse_content_length(headers: &[u8]) -> usize {
        let text = String::from_utf8_lossy(headers);
        for line in text.split("\r\n") {
            if let Some((name, value)) = line.split_once(':') {
                if name.trim().eq_ignore_ascii_case("content-length") {
                    return value.trim().parse().unwrap_or(0);
                }
            }
        }
        0
    }

    fn spawn_embedding_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                let header_end = loop {
                    match stream.read(&mut buffer) {
                        Ok(0) => break None,
                        Ok(read) => {
                            request.extend_from_slice(&buffer[..read]);
                            if let Some(end) = find_header_end(&request) {
                                break Some(end);
                            }
                        }
                        Err(_) => break None,
                    }
                };
                let Some(header_end) = header_end else {
                    continue;
                };
                let content_length = parse_content_length(&request[..header_end]);
                while request.len() < header_end + content_length {
                    match stream.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(read) => request.extend_from_slice(&buffer[..read]),
                        Err(_) => break,
                    }
                }
                let body_end = request.len().min(header_end + content_length);
                let body = &request[header_end..body_end];
                let payload: Value = match serde_json::from_slice(body) {
                    Ok(payload) => payload,
                    Err(_) => continue,
                };
                let inputs = payload
                    .get("input")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let data: Vec<Value> = inputs
                    .iter()
                    .enumerate()
                    .filter_map(|(index, input)| {
                        input
                            .as_str()
                            .map(|text| json!({ "index": index, "embedding": embed_text(text) }))
                    })
                    .collect();
                let response_body =
                    serde_json::to_vec(&json!({ "data": data })).expect("encode response");
                let headers = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    response_body.len()
                );
                let _ = stream.write_all(headers.as_bytes());
                let _ = stream.write_all(&response_body);
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Write);
            }
        });
        format!("http://{addr}/v1/embeddings")
    }

    /// Seed a document, a fact knowledge entry, and a memory record so reindex has all three
    /// partitions to fill.
    fn seed_embed_corpus(fixture: &Fixture, endpoint: &str) {
        let mut env = cli_env(&fixture.root, &fixture.mind_id, OWNER);
        env.push(("MINDCORE_EMBED_ENDPOINT", endpoint.to_owned()));
        env.push(("MINDCORE_EMBED_MODEL", MODEL.to_owned()));

        // Document: written before reindex through the admin CLI. Its text contains "WAL" but not
        // "concurrent", so a "concurrent" query can only reach it through the vector channel.
        parse_json_stdout(
            &bin()
                .envs(env.clone())
                .args([
                    "--allow-admin-writes",
                    "--json",
                    "source",
                    "write",
                    "--entry-id",
                    "spec.wal",
                    "--text",
                    "# WAL\n\nWAL journal reads stay lock-free while writers append.\n",
                    "--request-id",
                    "f2-embed-doc-1",
                ])
                .output()
                .expect("embed source write"),
            "embed source write",
        );
        // Knowledge fact.
        parse_json_stdout(
            &bin()
                .envs(env.clone())
                .args([
                    "--allow-admin-writes",
                    "--json",
                    "knowledge",
                    "put",
                    "--entry-json",
                    &json!({
                        "entry_id": "ke.embed_fact",
                        "entry_type": "fact",
                        "canonical_name": "Journal safety fact",
                        "status": "confirmed",
                        "schema_version": 1,
                        "revision": 1,
                        "body": { "summary": "WAL journal reads stay lock-free." },
                        "extensions": {},
                        "modules": {},
                        "source_anchor": {
                            "schema_version": 1,
                            "source_id": "spec.wal",
                            "extensions": { "mindcore": {} }
                        }
                    })
                    .to_string(),
                    "--idempotency-key",
                    "f2-embed-fact-1",
                ])
                .output()
                .expect("embed knowledge put"),
            "embed knowledge put",
        );
        // Memory record: capture + review promote.
        let captured = parse_json_stdout(
            &bin()
                .envs(env.clone())
                .args([
                    "--json",
                    "capture",
                    "--subject",
                    SUBJECT,
                    "--content",
                    "WAL memory note stays lock-free.",
                    "--idempotency-key",
                    "f2-embed-cap-1",
                    "--source-id",
                    "spec.wal",
                    "--quote-span",
                    r#"{"byte_start":0,"byte_end":10}"#,
                ])
                .output()
                .expect("embed capture"),
            "embed capture",
        );
        let candidate_id = captured["response"]["result"]["candidate_ids"][0]
            .as_str()
            .expect("embed candidate id")
            .to_owned();
        parse_json_stdout(
            &bin()
                .envs(env)
                .args([
                    "--allow-admin-writes",
                    "--json",
                    "review",
                    "--candidate-id",
                    &candidate_id,
                    "--decision-json",
                    r#"{"action":"promote"}"#,
                    "--idempotency-key",
                    "f2-embed-review-1",
                ])
                .output()
                .expect("embed review"),
            "embed review",
        );
    }

    #[test]
    fn embed_loopback_reindex_search_frame_and_tool_advertisement() {
        let fixture = bootstrap();
        let endpoint = spawn_embedding_server();
        let mut env = cli_env(&fixture.root, &fixture.mind_id, OWNER);
        env.push(("MINDCORE_EMBED_ENDPOINT", endpoint.clone()));
        env.push(("MINDCORE_EMBED_MODEL", MODEL.to_owned()));

        seed_embed_corpus(&fixture, &endpoint);

        // 1. CLI `reindex` reports non-zero counts across all three partitions.
        let report = parse_json_stdout(
            &bin()
                .envs(env.clone())
                .args(["--allow-admin-writes", "--json", "reindex"])
                .output()
                .expect("reindex cli"),
            "reindex cli",
        );
        for key in [
            "document_sections",
            "knowledge_entries",
            "memory_records",
            "batches",
        ] {
            assert!(
                report[key].as_u64().is_some_and(|value| value >= 1),
                "reindex report '{key}' must be non-zero: {report}"
            );
        }
        println!("F2_EMBED_REINDEX {report}");

        // 2. Search runs the vector path: "concurrent" shares no lexical term with spec.wal's text
        // (which only says "WAL journal reads stay lock-free..."), so the hit can only come from
        // the stored vector under the configured identity.
        let search = parse_json_stdout(
            &bin()
                .envs(env.clone())
                .args(["search", "--query", "concurrent", "--limit", "5", "--json"])
                .output()
                .expect("embed search"),
            "embed search",
        );
        let hits = search["hits"].as_array().expect("hits");
        assert!(
            hits.iter()
                .any(|hit| hit["handle"]["document"]["entry_id"] == "spec.wal"),
            "vector-path search must return the embedded document: {search}"
        );
        println!(
            "F2_EMBED_SEARCH spec.wal hit via query=concurrent hits={}",
            hits.len()
        );

        // 3. Frame reports the vector channel served (retrieval_readiness.vector == "served").
        let frame = parse_json_stdout(
            &bin()
                .envs(env.clone())
                .args([
                    "frame",
                    "--subject",
                    SUBJECT,
                    "--query",
                    "concurrent",
                    "--budget",
                    "4096",
                    "--json",
                ])
                .output()
                .expect("embed frame"),
            "embed frame",
        );
        assert_eq!(
            frame["completeness_flags"]["retrieval_readiness"]["vector"], "served",
            "frame must report the vector channel served: {frame}"
        );
        assert_eq!(
            frame["completeness_flags"]["retrieval_readiness"]["lexical"], "served",
            "frame must report the lexical channel served: {frame}"
        );
        assert!(
            frame["m2"]
                .as_array()
                .expect("m2")
                .iter()
                .any(|item| item["source"] == "knowledge" && item["entry_id"] == "spec.wal"),
            "frame m2 must carry the embedded document section reached by the vector query: {frame}"
        );
        assert!(
            frame["watermark"]["memory_vectors"]
                .as_array()
                .expect("memory_vectors")
                .iter()
                .any(|entry| entry.get(1).is_some_and(Value::is_string)),
            "frame watermark must carry record vectors under the embedder identity: {frame}"
        );
        println!(
            "F2_EMBED_FRAME readiness={}",
            frame["completeness_flags"]["retrieval_readiness"]
        );

        // 4. MCP: mind_reindex_vectors is advertised when configured and returns the report.
        let requests = vec![
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.to_owned(),
            tool_call(2, "mind_reindex_vectors", json!({})),
        ];
        let resps = run_mcp(
            &fixture,
            OWNER,
            true,
            &[
                ("MINDCORE_EMBED_ENDPOINT", &endpoint),
                ("MINDCORE_EMBED_MODEL", MODEL),
            ],
            &requests,
        );
        let names = listed_names(&resps[0]);
        assert!(
            names.contains(&"mind_reindex_vectors".to_owned()),
            "configured tools/list must advertise mind_reindex_vectors: {names:?}"
        );
        let mcp_report = tool_payload(&resps[1], "mind_reindex_vectors");
        for key in [
            "document_sections",
            "knowledge_entries",
            "memory_records",
            "batches",
        ] {
            assert!(
                mcp_report[key].as_u64().is_some_and(|value| value >= 1),
                "mind_reindex_vectors report '{key}' must be non-zero: {mcp_report}"
            );
        }

        // 5. Without embed configuration `mind_reindex_vectors` is absent from tools/list.
        let unconfigured = run_mcp(
            &fixture,
            OWNER,
            true,
            &[],
            &[
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.to_owned(),
                tool_call(2, "mind_reindex_vectors", json!({})),
            ],
        );
        let unconfigured_names = listed_names(&unconfigured[0]);
        assert!(
            !unconfigured_names.contains(&"mind_reindex_vectors".to_owned()),
            "unconfigured tools/list must not advertise mind_reindex_vectors: {unconfigured_names:?}"
        );
        assert_eq!(
            unconfigured[1]["error"]["code"], -32602,
            "unconfigured mind_reindex_vectors must be Unknown tool: {}",
            unconfigured[1]
        );
    }

    #[test]
    fn embed_loopback_recall_context_uses_embedder() {
        let fixture = bootstrap();
        let endpoint = spawn_embedding_server();
        let mut env = cli_env(&fixture.root, &fixture.mind_id, OWNER);
        env.push(("MINDCORE_EMBED_ENDPOINT", endpoint.clone()));
        env.push(("MINDCORE_EMBED_MODEL", MODEL.to_owned()));

        // Seed two memory records: one vector-matches "concurrent", one lexical-matches it.
        seed_embed_corpus(&fixture, &endpoint);
        let extra = parse_json_stdout(
            &bin()
                .envs(env.clone())
                .args([
                    "--json",
                    "capture",
                    "--subject",
                    SUBJECT,
                    "--content",
                    "Lunch menu rotates weekly in the cafeteria.",
                    "--idempotency-key",
                    "f2-embed-cap-2",
                    "--source-id",
                    "spec.wal",
                    "--quote-span",
                    r#"{"byte_start":0,"byte_end":10}"#,
                ])
                .output()
                .expect("embed capture 2"),
            "embed capture 2",
        );
        let extra_candidate = extra["response"]["result"]["candidate_ids"][0]
            .as_str()
            .expect("extra candidate")
            .to_owned();
        parse_json_stdout(
            &bin()
                .envs(env.clone())
                .args([
                    "--allow-admin-writes",
                    "--json",
                    "review",
                    "--candidate-id",
                    &extra_candidate,
                    "--decision-json",
                    r#"{"action":"promote"}"#,
                    "--idempotency-key",
                    "f2-embed-review-2",
                ])
                .output()
                .expect("embed review 2"),
            "embed review 2",
        );
        parse_json_stdout(
            &bin()
                .envs(env.clone())
                .args(["--allow-admin-writes", "--json", "reindex"])
                .output()
                .expect("embed reindex 2"),
            "embed reindex 2",
        );

        // Recall-context with the embedder ranks the vector-matching record first: the query
        // "concurrent" has no lexical term in the WAL note's text and none in the lunch note.
        let pack = parse_json_stdout(
            &bin()
                .envs(env)
                .args([
                    "recall-context",
                    "--subject",
                    SUBJECT,
                    "--query",
                    "concurrent",
                    "--max-tokens",
                    "2048",
                    "--json",
                ])
                .output()
                .expect("embed recall-context"),
            "embed recall-context",
        );
        let records = pack["records"].as_array().expect("records");
        let first_text = records[0]["content"]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("first record missing content.text: {pack}"));
        assert!(
            first_text.contains("WAL memory note"),
            "hybrid recall-context must rank the vector-matching record first: {pack}"
        );
    }
}
