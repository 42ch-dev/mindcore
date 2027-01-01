//! Track 3A CP-2: CLI/MCP parity for escalations, retention, workflow flags and receipts (AC-4).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use clap::Parser as _;
use mindcore_cli::cli::{Cli, ConnectionArgs, ModeArg};
use mindcore_cli::context::RuntimeComposition;
use mindcore_cli::error::CliError;
use mindcore_cli::meta::{
    ADMIN_MCP_TOOLS, DEFAULT_MCP_TOOLS, SKILL_MD, TOOL_ESCALATIONS_LIST, TOOL_ESCALATION_DISMISS,
    TOOL_RETENTION_COMPACT, TOOL_RETENTION_STATS,
};
use mindcore_cli::ops::{self, InitParams};
use mindcore_cli::{MindcoreApp, MindcoreCliBuilder};
use mindcore_runtime::{
    CognitiveTaskKind, PolicyDecision, PolicyHook, Reasoner, SettlementDraft, SpiError,
    StructuredReasonRequest,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const TENANT: &str = "acme";
const OWNER: &str = "agent_parity";
const AGENT: &str = "agent_parity_delegate";
const SUBJECT: &str = "subj_parity";
const MIND_ID: &str = "mind_v070_parity";
const DOC_ID: &str = "docs/parity.md";
const COMPACT_NOW: &str = "2027-01-01T00:00:00Z";

fn conn_args(root: &std::path::Path, allow_admin: bool) -> ConnectionArgs {
    let journal = root.join("journal");
    let _ = std::fs::create_dir_all(&journal);
    ConnectionArgs {
        authority_root: Some(root.to_path_buf()),
        journal_dir: Some(journal),
        tenant: Some(TENANT.to_owned()),
        mind_id: Some(MIND_ID.to_owned()),
        principal_id: Some(OWNER.to_owned()),
        mode: ModeArg::Auto,
        json: true,
        allow_admin_writes: allow_admin,
        #[cfg(feature = "embed")]
        embed_endpoint: None,
        #[cfg(feature = "embed")]
        embed_model: None,
    }
}

fn seed_fixture() -> (TempDir, ConnectionArgs) {
    let dir = TempDir::new().expect("temp dir");
    let conn = conn_args(dir.path(), false);
    let created = futures_executor::block_on(ops::init(
        &conn,
        &RuntimeComposition::default(),
        InitParams {
            display_name: Some("v070 Parity Mind"),
            subject: SUBJECT,
            mode: "auto",
            server_name: "mindcore",
            command: "mindcore",
        },
    ))
    .expect("init");
    assert_eq!(created["mind_created"], true);
    (dir, conn)
}

fn admin_conn(conn: &ConnectionArgs) -> ConnectionArgs {
    let mut admin = conn.clone();
    admin.allow_admin_writes = true;
    admin
}

struct ScriptedReasoner {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl Reasoner for ScriptedReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let payload: Value = serde_json::from_str(request.user_payload)
            .map_err(|error| SpiError::InvalidReasonerOutput(error.to_string()))?;
        match request.task_kind {
            CognitiveTaskKind::Absorb => {
                if let Some(text) = payload["candidate"]["text"].as_str() {
                    if text.contains("ESCALATE") {
                        return Ok(json!({
                            "action": "escalate",
                            "rationale": "the candidate needs human review",
                            "evidence_ids": [],
                        }));
                    }
                    return Ok(json!({ "action": "promote", "evidence_ids": [] }));
                }
                let record_id = payload
                    .pointer("/records/0/record_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        SpiError::InvalidReasonerOutput("absorb page had no record".to_owned())
                    })?;
                Ok(json!({ "action": "promote", "evidence_ids": [record_id] }))
            }
            CognitiveTaskKind::Consolidate => {
                if payload["target"].as_str() == Some("cognition") {
                    return Ok(json!({ "items": [{ "action": "no_change" }] }));
                }
                let record_id = payload
                    .pointer("/clusters/0/record_ids/0")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        payload
                            .pointer("/clusters/0/records/0/record_id")
                            .and_then(Value::as_str)
                    })
                    .ok_or_else(|| {
                        SpiError::InvalidReasonerOutput("consolidate page had no record".to_owned())
                    })?;
                Ok(json!({
                    "items": [{
                        "action": "distill_knowledge",
                        "canonical_name": format!("Distilled {record_id}"),
                        "summary": "Stable distilled summary citing one record.",
                        "entry_type": "fact",
                        "cited_record_ids": [record_id],
                    }]
                }))
            }
            CognitiveTaskKind::Deliberate => Ok(json!({
                "recommendation": { "kind": "promote", "target_kind": "belief" },
                "rationale": "the supplied evidence carries the gate state",
                "evidence_ids": ["ev_gate"],
                "record_ids": [],
                "record": {
                    "kind": "belief",
                    "order": 1,
                    "q": {
                        "value": 0.8,
                        "assertion": "belief_attribution",
                        "method": "two_witness_reports",
                        "calibration": "uncalibrated"
                    },
                    "assessor_role": "holder_self_report",
                    "basis": {
                        "kind": "prior",
                        "description": "every dusk patrol reported the gate closed"
                    }
                }
            })),
            other => Err(SpiError::ReasonerFailed(format!(
                "no scripted reply for {other:?}"
            ))),
        }
    }
}

struct AutoPolicy;

#[async_trait]
impl PolicyHook for AutoPolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        Ok(PolicyDecision::AutoSettle)
    }
}

fn composed_app(calls: Arc<AtomicUsize>) -> MindcoreApp {
    MindcoreCliBuilder::new()
        .reasoner(Arc::new(ScriptedReasoner { calls }))
        .policy_hook(Arc::new(AutoPolicy))
        .build()
}

fn parse_command(args: &[&str]) -> mindcore_cli::cli::Command {
    let mut argv = vec!["mindcore"];
    argv.extend_from_slice(args);
    let cli = Cli::try_parse_from(argv)
        .unwrap_or_else(|error| panic!("CLI args {args:?} must parse: {error}"));
    cli.command.expect("a subcommand")
}

fn run(app: &MindcoreApp, conn: &ConnectionArgs, args: &[&str]) -> Result<Value, CliError> {
    app.execute(conn, parse_command(args))
}

fn run_ok(app: &MindcoreApp, conn: &ConnectionArgs, args: &[&str]) -> Value {
    run(app, conn, args).unwrap_or_else(|error| panic!("CLI {args:?} failed: {error:?}"))
}

fn run_err(app: &MindcoreApp, conn: &ConnectionArgs, args: &[&str]) -> CliError {
    match run(app, conn, args) {
        Err(error) => error,
        Ok(value) => panic!("CLI {args:?} must fail, got {value}"),
    }
}

fn initialize_request(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}
    })
}

fn tools_list_request(id: u64) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/list"})
}

fn tools_call_request(id: u64, name: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {"name": name, "arguments": arguments}
    })
}

fn mcp_session_app(app: &MindcoreApp, conn: &ConnectionArgs, requests: &[Value]) -> Vec<Value> {
    let mut input = Vec::new();
    for request in requests {
        input.extend_from_slice(serde_json::to_string(request).expect("encode").as_bytes());
        input.push(b'\n');
    }
    let mut reader = std::io::Cursor::new(input);
    let mut out = Vec::new();
    app.serve_stdio(&mut reader, &mut out, conn)
        .expect("serve_stdio");
    String::from_utf8(out)
        .expect("utf8 stdout")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("json-rpc line"))
        .collect()
}

fn tool_payload(response: &Value) -> Value {
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("missing tool payload: {response}"));
    serde_json::from_str(text).unwrap_or_else(|error| panic!("bad tool payload ({error}): {text}"))
}

fn tool_ok(response: &Value) -> Value {
    assert_eq!(
        response["result"]["isError"], false,
        "tool call failed: {response}"
    );
    tool_payload(response)
}

fn tool_error_code(response: &Value) -> String {
    assert_eq!(
        response["result"]["isError"], true,
        "expected a tool error: {response}"
    );
    tool_payload(response)["code"]
        .as_str()
        .unwrap_or_else(|| panic!("missing error code: {response}"))
        .to_owned()
}

fn listed_tool_names(response: &Value) -> Vec<String> {
    response["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name").to_owned())
        .collect()
}

fn capture_pending(app: &MindcoreApp, conn: &ConnectionArgs, text: &str, key: &str) -> String {
    let captured = run_ok(
        app,
        conn,
        &[
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            text,
            "--idempotency-key",
            key,
            "--source-id",
            DOC_ID,
            "--quote-span",
            r#"{"byte_start":0,"byte_end":8}"#,
        ],
    );
    captured["response"]["result"]["candidate_ids"][0]
        .as_str()
        .expect("capture returned a candidate id")
        .to_owned()
}

fn promote_candidate(
    app: &MindcoreApp,
    admin: &ConnectionArgs,
    candidate_id: &str,
    key: &str,
) -> String {
    let reviewed = run_ok(
        app,
        admin,
        &[
            "review",
            "--candidate-id",
            candidate_id,
            "--decision-json",
            r#"{"action":"promote"}"#,
            "--idempotency-key",
            key,
        ],
    );
    reviewed["response"]["result"]["record_ids"][0]
        .as_str()
        .expect("review promoted a record")
        .to_owned()
}

fn seed_live_record(app: &MindcoreApp, admin: &ConnectionArgs, text: &str, key: &str) {
    let candidate = capture_pending(app, admin, text, &format!("cap-{key}"));
    promote_candidate(app, admin, &candidate, &format!("rev-{key}"));
}

fn create_escalation(app: &MindcoreApp, conn: &ConnectionArgs, key: &str) -> String {
    let text = format!("ESCALATE {key} requires human review");
    let candidate_id = capture_pending(app, conn, &text, &format!("cap-{key}"));
    let report = run_ok(
        app,
        conn,
        &[
            "absorb-pending",
            "--subject",
            SUBJECT,
            "--idempotency-key",
            &format!("sweep-{key}"),
            "--max-candidates",
            "32",
        ],
    );
    let item = report["items"]
        .as_array()
        .expect("items array")
        .iter()
        .find(|item| item["candidate_id"] == candidate_id.as_str())
        .unwrap_or_else(|| panic!("candidate {candidate_id} missing from {report}"));
    assert!(
        item["escalation"].is_object(),
        "the scripted reasoner must escalate the candidate: {item}"
    );
    let listed = run_ok(app, conn, &["escalations", "list"]);
    listed["escalations"]
        .as_array()
        .expect("escalations array")
        .iter()
        .find(|escalation| escalation["candidate_id"] == candidate_id.as_str())
        .and_then(|escalation| escalation["escalation_id"].as_str())
        .expect("listed escalation carries an id")
        .to_owned()
}

fn issue_grant(
    app: &MindcoreApp,
    admin: &ConnectionArgs,
    grantee: &str,
    capabilities: &[&str],
    key: &str,
) -> (String, u64) {
    let mut args: Vec<String> = vec![
        "grant".to_owned(),
        "issue".to_owned(),
        "--grantee".to_owned(),
        grantee.to_owned(),
    ];
    for capability in capabilities {
        args.push("--capability".to_owned());
        args.push((*capability).to_owned());
    }
    args.push("--idempotency-key".to_owned());
    args.push(key.to_owned());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let issued = run_ok(app, admin, &refs);
    (
        issued["result"]["grant_id"]
            .as_str()
            .expect("grant id")
            .to_owned(),
        issued["result"]["revision"]
            .as_u64()
            .expect("grant revision"),
    )
}

fn issue_grant_with_contexts(
    app: &MindcoreApp,
    admin: &ConnectionArgs,
    grantee: &str,
    capabilities: &[&str],
    context_ids: &[&str],
    key: &str,
) -> (String, u64) {
    let mut args: Vec<String> = vec![
        "grant".to_owned(),
        "issue".to_owned(),
        "--grantee".to_owned(),
        grantee.to_owned(),
    ];
    for capability in capabilities {
        args.push("--capability".to_owned());
        args.push((*capability).to_owned());
    }
    for context_id in context_ids {
        args.push("--context-id".to_owned());
        args.push((*context_id).to_owned());
    }
    args.push("--idempotency-key".to_owned());
    args.push(key.to_owned());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let issued = run_ok(app, admin, &refs);
    (
        issued["result"]["grant_id"]
            .as_str()
            .expect("grant id")
            .to_owned(),
        issued["result"]["revision"]
            .as_u64()
            .expect("grant revision"),
    )
}

fn revoke_grant(
    app: &MindcoreApp,
    admin: &ConnectionArgs,
    grant_id: &str,
    revision: u64,
    key: &str,
) {
    let revision = revision.to_string();
    run_ok(
        app,
        admin,
        &[
            "grant",
            "revoke",
            "--grant-id",
            grant_id,
            "--expected-revision",
            &revision,
            "--idempotency-key",
            key,
        ],
    );
}

#[test]
fn mcp_tool_tiers_and_default_binary_skill() {
    assert_eq!(TOOL_ESCALATIONS_LIST, "mind_escalations_list");
    assert_eq!(TOOL_ESCALATION_DISMISS, "mind_escalation_dismiss");
    assert_eq!(TOOL_RETENTION_STATS, "mind_retention_stats");
    assert_eq!(TOOL_RETENTION_COMPACT, "mind_retention_compact");
    assert!(DEFAULT_MCP_TOOLS.contains(&TOOL_ESCALATIONS_LIST));
    assert!(!ADMIN_MCP_TOOLS.contains(&TOOL_ESCALATIONS_LIST));
    for tool in [
        TOOL_ESCALATION_DISMISS,
        TOOL_RETENTION_STATS,
        TOOL_RETENTION_COMPACT,
    ] {
        assert!(ADMIN_MCP_TOOLS.contains(&tool), "{tool} is admin tier");
        assert!(
            !DEFAULT_MCP_TOOLS.contains(&tool),
            "{tool} is not default tier"
        );
    }

    let (_dir, conn) = seed_fixture();
    let bare = MindcoreCliBuilder::new().build();
    let skill = bare.skill_text();
    assert_eq!(skill, SKILL_MD);
    for gated in [
        "mind_absorb",
        "mind_absorb_pending",
        "mind_consolidate",
        "mind_deliberate",
    ] {
        assert!(
            !skill.contains(gated),
            "default skill must not name capability-gated {gated}"
        );
    }
    for tool in [
        TOOL_ESCALATIONS_LIST,
        TOOL_ESCALATION_DISMISS,
        TOOL_RETENTION_STATS,
        TOOL_RETENTION_COMPACT,
    ] {
        assert!(skill.contains(tool), "default skill documents {tool}");
    }

    let bare_list = mcp_session_app(
        &bare,
        &conn,
        &[initialize_request(1), tools_list_request(2)],
    );
    let names = listed_tool_names(&bare_list[1]);
    assert!(names.contains(&TOOL_ESCALATIONS_LIST.to_owned()));
    for tool in [
        TOOL_ESCALATION_DISMISS,
        TOOL_RETENTION_STATS,
        TOOL_RETENTION_COMPACT,
    ] {
        assert!(
            !names.contains(&tool.to_owned()),
            "a default binary must not advertise admin tool {tool}"
        );
    }

    let admin = admin_conn(&conn);
    let admin_list = mcp_session_app(
        &bare,
        &admin,
        &[initialize_request(1), tools_list_request(2)],
    );
    let admin_names = listed_tool_names(&admin_list[1]);
    for tool in [
        TOOL_ESCALATIONS_LIST,
        TOOL_ESCALATION_DISMISS,
        TOOL_RETENTION_STATS,
        TOOL_RETENTION_COMPACT,
    ] {
        assert!(
            admin_names.contains(&tool.to_owned()),
            "--allow-admin-writes advertises {tool}"
        );
    }
}

#[test]
fn escalations_list_default_tier_cli_and_mcp() {
    let (_dir, conn) = seed_fixture();
    let app = composed_app(Arc::new(AtomicUsize::new(0)));
    let escalation_id = create_escalation(&app, &conn, "list-1");

    let listed = run_ok(&app, &conn, &["escalations", "list"]);
    let escalations = listed["escalations"].as_array().expect("escalations array");
    assert_eq!(escalations.len(), 1, "{listed}");
    assert_eq!(escalations[0]["escalation_id"], escalation_id.as_str());
    assert_eq!(escalations[0]["kind"], "absorb");
    assert_eq!(escalations[0]["subject_id"], SUBJECT);

    let mcp = mcp_session_app(
        &app,
        &conn,
        &[tools_call_request(1, TOOL_ESCALATIONS_LIST, json!({}))],
    );
    assert_eq!(tool_ok(&mcp[0]), listed);
}

#[test]
fn admin_tier_gates_retention_and_escalation_dismissal() {
    let (_dir, conn) = seed_fixture();
    let admin = admin_conn(&conn);
    let app = composed_app(Arc::new(AtomicUsize::new(0)));

    for args in [
        vec!["escalations", "dismiss", "--escalation-id", "esc_missing"],
        vec!["retention", "stats"],
        vec!["retention", "compact", "--now", COMPACT_NOW],
    ] {
        assert_eq!(
            run_err(&app, &conn, &args).code,
            "ADMIN_WRITES_DISABLED",
            "CLI {args:?} requires --allow-admin-writes"
        );
    }
    let denied_mcp = mcp_session_app(
        &app,
        &conn,
        &[
            tools_call_request(
                1,
                TOOL_ESCALATION_DISMISS,
                json!({"escalation_id": "esc_missing"}),
            ),
            tools_call_request(2, TOOL_RETENTION_STATS, json!({})),
            tools_call_request(3, TOOL_RETENTION_COMPACT, json!({"now": COMPACT_NOW})),
        ],
    );
    for response in &denied_mcp {
        assert_eq!(tool_error_code(response), "ADMIN_WRITES_DISABLED");
    }

    let stats = run_ok(&app, &admin, &["retention", "stats"]);
    assert_eq!(
        stats.as_object().map(|object| object.len()),
        Some(8),
        "retention stats exposes 8 fields: {stats}"
    );
    for field in [
        "pending_receipts",
        "settled_receipts",
        "settled_receipts_with_payload",
        "applied_journal_rows",
        "unsettled_journal_rows",
        "escalation_markers",
        "pending_candidates",
        "consumed_candidates",
    ] {
        assert!(
            stats[field].as_u64().is_some(),
            "stats field {field}: {stats}"
        );
    }
    let compact = run_ok(
        &app,
        &admin,
        &["retention", "compact", "--now", COMPACT_NOW],
    );
    assert_eq!(
        compact.as_object().map(|object| object.len()),
        Some(3),
        "retention compact exposes 3 fields: {compact}"
    );
    for field in [
        "settled_receipts_compacted",
        "applied_journal_rows_pruned",
        "expired_candidates_swept",
    ] {
        assert!(
            compact[field].as_u64().is_some(),
            "compact field {field}: {compact}"
        );
    }
    let mcp_admin = mcp_session_app(
        &app,
        &admin,
        &[
            tools_call_request(1, TOOL_RETENTION_STATS, json!({})),
            tools_call_request(2, TOOL_RETENTION_COMPACT, json!({"now": COMPACT_NOW})),
        ],
    );
    assert_eq!(tool_ok(&mcp_admin[0]), stats);
    let mcp_compact = tool_ok(&mcp_admin[1]);
    assert_eq!(mcp_compact.as_object().map(|object| object.len()), Some(3));
    for field in [
        "settled_receipts_compacted",
        "applied_journal_rows_pruned",
        "expired_candidates_swept",
    ] {
        assert!(
            mcp_compact[field].as_u64().is_some(),
            "MCP compact field {field}: {mcp_compact}"
        );
    }

    let first_id = create_escalation(&app, &conn, "dismiss-cli");
    let dismissed = run_ok(
        &app,
        &admin,
        &["escalations", "dismiss", "--escalation-id", &first_id],
    );
    assert_eq!(dismissed["escalation_id"], first_id.as_str());
    let after = run_ok(&app, &conn, &["escalations", "list"]);
    assert!(
        after["escalations"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|escalation| escalation["escalation_id"] != first_id.as_str()),
        "a dismissed escalation leaves the list: {after}"
    );

    let second_id = create_escalation(&app, &conn, "dismiss-mcp");
    let mcp_dismiss = mcp_session_app(
        &app,
        &admin,
        &[tools_call_request(
            1,
            TOOL_ESCALATION_DISMISS,
            json!({"escalation_id": second_id}),
        )],
    );
    let dismissed_mcp = tool_ok(&mcp_dismiss[0]);
    assert_eq!(dismissed_mcp["escalation_id"], second_id.as_str());
    let after_mcp = run_ok(&app, &conn, &["escalations", "list"]);
    assert!(
        after_mcp["escalations"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|escalation| escalation["escalation_id"] != second_id.as_str()),
        "a dismissed escalation leaves the list: {after_mcp}"
    );
}

#[test]
fn dismiss_and_retention_check_live_grants() {
    let (_dir, conn) = seed_fixture();
    let admin = admin_conn(&conn);
    let app = composed_app(Arc::new(AtomicUsize::new(0)));

    // A live admin capability alone (no explicit `review` capability) satisfies dismiss.
    let (grant_id, revision) =
        issue_grant(&app, &admin, AGENT, &["recall", "admin"], "grant-admin-1");
    let mut agent = admin.clone();
    agent.principal_id = Some(AGENT.to_owned());

    let first_id = create_escalation(&app, &conn, "admin-only");
    let dismissed = run_ok(
        &app,
        &agent,
        &["escalations", "dismiss", "--escalation-id", &first_id],
    );
    assert_eq!(
        dismissed["escalation_id"],
        first_id.as_str(),
        "a live admin capability satisfies the dismiss check"
    );

    // Revoke the grant carrying admin; keep the caller admitted with recall only.
    revoke_grant(&app, &admin, &grant_id, revision, "grant-revoke-1");
    issue_grant(&app, &admin, AGENT, &["recall"], "grant-recall-2");

    let second_id = create_escalation(&app, &conn, "capability-less");
    assert_eq!(
        run_err(
            &app,
            &agent,
            &["escalations", "dismiss", "--escalation-id", &second_id],
        )
        .code,
        "NOT_AUTHORIZED"
    );
    assert_eq!(
        run_err(&app, &agent, &["retention", "stats"]).code,
        "NOT_AUTHORIZED"
    );
    assert_eq!(
        run_err(
            &app,
            &agent,
            &["retention", "compact", "--now", COMPACT_NOW],
        )
        .code,
        "NOT_AUTHORIZED"
    );

    let mcp = mcp_session_app(
        &app,
        &agent,
        &[
            tools_call_request(
                1,
                TOOL_ESCALATION_DISMISS,
                json!({"escalation_id": second_id}),
            ),
            tools_call_request(2, TOOL_RETENTION_STATS, json!({})),
            tools_call_request(3, TOOL_RETENTION_COMPACT, json!({"now": COMPACT_NOW})),
        ],
    );
    for response in &mcp {
        assert_eq!(tool_error_code(response), "NOT_AUTHORIZED");
    }
}

#[test]
fn escalation_dismiss_requires_unrestricted_review_and_writable_handle() {
    let (_dir, conn) = seed_fixture();
    let admin = admin_conn(&conn);
    let app = composed_app(Arc::new(AtomicUsize::new(0)));
    let mut agent = admin.clone();
    agent.principal_id = Some(AGENT.to_owned());

    // Recall-only is refused and leaves the marker in place.
    let (recall_grant, recall_revision) =
        issue_grant(&app, &admin, AGENT, &["recall"], "reg5-recall");
    let recall_escalation = create_escalation(&app, &conn, "reg5-recall");
    assert_eq!(
        run_err(
            &app,
            &agent,
            &[
                "escalations",
                "dismiss",
                "--escalation-id",
                &recall_escalation,
            ],
        )
        .code,
        "NOT_AUTHORIZED"
    );
    revoke_grant(
        &app,
        &admin,
        &recall_grant,
        recall_revision,
        "reg5-revoke-recall",
    );

    // Context-restricted review is refused as well.
    let (context_grant, context_revision) = issue_grant_with_contexts(
        &app,
        &admin,
        AGENT,
        &["recall", "review"],
        &["ctx-a"],
        "reg5-context-review",
    );
    let context_escalation = create_escalation(&app, &conn, "reg5-context");
    assert_eq!(
        run_err(
            &app,
            &agent,
            &[
                "escalations",
                "dismiss",
                "--escalation-id",
                &context_escalation,
            ],
        )
        .code,
        "NOT_AUTHORIZED"
    );
    revoke_grant(
        &app,
        &admin,
        &context_grant,
        context_revision,
        "reg5-revoke-context",
    );

    // Unrestricted review alone succeeds.
    let (review_grant, review_revision) =
        issue_grant(&app, &admin, AGENT, &["review"], "reg5-review");
    let review_escalation = create_escalation(&app, &conn, "reg5-review");
    let dismissed = run_ok(
        &app,
        &agent,
        &[
            "escalations",
            "dismiss",
            "--escalation-id",
            &review_escalation,
        ],
    );
    assert_eq!(dismissed["escalation_id"], review_escalation.as_str());
    revoke_grant(
        &app,
        &admin,
        &review_grant,
        review_revision,
        "reg5-revoke-review",
    );

    // Unrestricted admin alone succeeds.
    let (admin_grant, admin_revision) = issue_grant(&app, &admin, AGENT, &["admin"], "reg5-admin");
    let admin_escalation = create_escalation(&app, &conn, "reg5-admin");
    let dismissed = run_ok(
        &app,
        &agent,
        &[
            "escalations",
            "dismiss",
            "--escalation-id",
            &admin_escalation,
        ],
    );
    assert_eq!(dismissed["escalation_id"], admin_escalation.as_str());
    revoke_grant(
        &app,
        &admin,
        &admin_grant,
        admin_revision,
        "reg5-revoke-admin",
    );

    // `--allow-admin-writes` remains required.
    let plain_escalation = create_escalation(&app, &conn, "reg5-no-admin");
    assert_eq!(
        run_err(
            &app,
            &conn,
            &[
                "escalations",
                "dismiss",
                "--escalation-id",
                &plain_escalation,
            ],
        )
        .code,
        "ADMIN_WRITES_DISABLED"
    );

    // A read-only handle refuses READ_ONLY_SECONDARY.
    let mut read_only = admin.clone();
    read_only.mode = ModeArg::ReadOnly;
    let error = run_err(
        &app,
        &read_only,
        &[
            "escalations",
            "dismiss",
            "--escalation-id",
            &plain_escalation,
        ],
    );
    assert_eq!(error.code, "READ_ONLY_SECONDARY");
}

#[test]
fn workflow_flags_pass_through_cli_and_mcp() {
    let (_dir, conn) = seed_fixture();
    let admin = admin_conn(&conn);
    let calls = Arc::new(AtomicUsize::new(0));
    let app = composed_app(Arc::clone(&calls));

    for (index, tag) in ["ESCALATE", "SETTLE", "ESCALATE", "SETTLE"]
        .into_iter()
        .enumerate()
    {
        capture_pending(
            &app,
            &conn,
            &format!("{tag} parity candidate {index}"),
            &format!("pending-{index}"),
        );
        std::thread::sleep(Duration::from_millis(15));
    }

    let first = run_ok(
        &app,
        &conn,
        &[
            "absorb-pending",
            "--subject",
            SUBJECT,
            "--idempotency-key",
            "ap-cli-1",
            "--max-candidates",
            "1",
        ],
    );
    assert_eq!(first["has_more"], true, "{first}");
    assert!(first["items"][0]["escalation"].is_object(), "{first}");
    let cursor1 = first["next_cursor"]
        .as_str()
        .expect("has_more returns next_cursor")
        .to_owned();

    let second = run_ok(
        &app,
        &conn,
        &[
            "absorb-pending",
            "--subject",
            SUBJECT,
            "--idempotency-key",
            "ap-cli-2",
            "--max-candidates",
            "1",
            "--cursor",
            &cursor1,
            "--skip-escalated",
        ],
    );
    assert_eq!(second["items"][0]["status"], "settled", "{second}");
    assert_eq!(second["has_more"], true, "{second}");
    let cursor2 = second["next_cursor"]
        .as_str()
        .expect("has_more returns next_cursor")
        .to_owned();

    let mcp_absorb = mcp_session_app(
        &app,
        &conn,
        &[tools_call_request(
            1,
            "mind_absorb_pending",
            json!({
                "subject": SUBJECT,
                "idempotency_key": "ap-mcp-1",
                "max_candidates": 1,
                "cursor": cursor2,
                "skip_escalated": true,
            }),
        )],
    );
    let mcp_escalation = tool_ok(&mcp_absorb[0]);
    assert_eq!(
        mcp_escalation["items"][0]["status"], "pending",
        "{mcp_escalation}"
    );
    assert!(mcp_escalation["items"][0]["escalation"].is_object());
    assert_eq!(mcp_escalation["has_more"], true, "{mcp_escalation}");
    let cursor3 = mcp_escalation["next_cursor"]
        .as_str()
        .expect("has_more returns next_cursor")
        .to_owned();

    let mcp_absorb_tail = mcp_session_app(
        &app,
        &conn,
        &[tools_call_request(
            1,
            "mind_absorb_pending",
            json!({
                "subject": SUBJECT,
                "idempotency_key": "ap-mcp-2",
                "max_candidates": 5,
                "cursor": cursor3,
                "skip_escalated": true,
            }),
        )],
    );
    let tail = tool_ok(&mcp_absorb_tail[0]);
    assert_eq!(tail["items"][0]["status"], "settled", "{tail}");
    assert_eq!(tail["has_more"], false, "{tail}");
    assert!(tail["next_cursor"].is_null(), "{tail}");

    let calls_before_skip = calls.load(Ordering::SeqCst);
    let skipped = mcp_session_app(
        &app,
        &conn,
        &[tools_call_request(
            1,
            "mind_absorb_pending",
            json!({
                "subject": SUBJECT,
                "idempotency_key": "ap-mcp-3",
                "max_candidates": 10,
                "skip_escalated": true,
            }),
        )],
    );
    let skipped_report = tool_ok(&skipped[0]);
    assert_eq!(
        skipped_report["items"].as_array().map(Vec::len),
        Some(0),
        "skip_escalated skips the durable escalation markers: {skipped_report}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), calls_before_skip);

    seed_live_record(
        &app,
        &admin,
        "Shared fact for CLI consolidate one.",
        "cli-cons-1",
    );
    seed_live_record(
        &app,
        &admin,
        "Shared fact for CLI consolidate two.",
        "cli-cons-2",
    );

    let cons_first = run_ok(
        &app,
        &conn,
        &[
            "consolidate",
            "--subject",
            SUBJECT,
            "--idempotency-key",
            "con-cli-1",
            "--max-records",
            "1",
            "--target",
            "knowledge",
        ],
    );
    assert_eq!(cons_first["has_more"], true, "{cons_first}");
    let cons_cursor = cons_first["next_cursor"]
        .as_str()
        .expect("has_more returns next_cursor")
        .to_owned();
    let cons_second = run_ok(
        &app,
        &conn,
        &[
            "consolidate",
            "--subject",
            SUBJECT,
            "--idempotency-key",
            "con-cli-2",
            "--max-records",
            "1",
            "--target",
            "knowledge",
            "--cursor",
            &cons_cursor,
        ],
    );
    assert_eq!(cons_second["replayed"], false, "{cons_second}");
    assert_eq!(cons_second["items"][0]["kind"], "knowledge_distilled");
    assert_eq!(cons_second["has_more"], true, "{cons_second}");
    assert!(
        cons_second["next_cursor"]
            .as_str()
            .is_some_and(|cursor| !cursor.is_empty()),
        "pagination continues past the second record: {cons_second}"
    );

    let cons_mcp_args = json!({
        "subject": SUBJECT,
        "idempotency_key": "con-mcp-1",
        "max_records": 32,
        "target": "knowledge",
        "cursor": cons_cursor,
    });
    let calls_before = calls.load(Ordering::SeqCst);
    let mcp_cons = mcp_session_app(
        &app,
        &conn,
        &[tools_call_request(
            1,
            "mind_consolidate",
            cons_mcp_args.clone(),
        )],
    );
    let report = tool_ok(&mcp_cons[0]);
    assert_eq!(report["replayed"], false, "{report}");
    for field in [
        "items",
        "settled_knowledge_ids",
        "superseded_knowledge_ids",
        "settled_cognition_ids",
        "escalations",
        "has_more",
        "replayed",
        "next_cursor",
    ] {
        assert!(
            report.get(field).is_some(),
            "report carries {field}: {report}"
        );
    }
    let calls_after_first = calls.load(Ordering::SeqCst);
    assert!(
        calls_after_first > calls_before,
        "a fresh MCP consolidate invokes the reasoner"
    );
    let mcp_replay = mcp_session_app(
        &app,
        &conn,
        &[tools_call_request(1, "mind_consolidate", cons_mcp_args)],
    );
    let replay_report = tool_ok(&mcp_replay[0]);
    assert_eq!(replay_report["replayed"], true, "{replay_report}");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        calls_after_first,
        "same-key replay invokes no extra reasoner"
    );
}

#[cfg(feature = "deliberation")]
#[test]
fn deliberate_idempotency_key_and_receipt_cli_and_mcp() {
    let (_dir, conn) = seed_fixture();
    let admin = admin_conn(&conn);
    let calls = Arc::new(AtomicUsize::new(0));
    let app = composed_app(Arc::clone(&calls));
    let carrier = run_ok(&app, &conn, &["status"])["carrier_entry_id"]
        .as_str()
        .expect("carrier entry id")
        .to_owned();
    let target = json!({
        "carrier": {"kind": "knowledge_entry", "namespace": "mindcore", "id": carrier},
        "target_id": "prop_parity",
        "kind": "proposition",
    });
    let evidence = json!([{"id": "ev_gate", "text": "the north gate is closed at dusk"}]);
    let target_str = target.to_string();
    let evidence_str = evidence.to_string();

    let before = calls.load(Ordering::SeqCst);
    let first = run_ok(
        &app,
        &conn,
        &[
            "deliberate",
            "--target-json",
            &target_str,
            "--evidence-json",
            &evidence_str,
            "--timeout-ms",
            "5000",
            "--idempotency-key",
            "del-cli-1",
        ],
    );
    assert_eq!(first["status"], "settled", "{first}");
    let after_first = calls.load(Ordering::SeqCst);
    assert!(after_first > before);
    let replay = run_ok(
        &app,
        &conn,
        &[
            "deliberate",
            "--target-json",
            &target_str,
            "--evidence-json",
            &evidence_str,
            "--timeout-ms",
            "5000",
            "--idempotency-key",
            "del-cli-1",
        ],
    );
    assert_eq!(replay["status"], first["status"]);
    assert_eq!(replay["record"]["record_id"], first["record"]["record_id"]);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        after_first,
        "same-key deliberate replay invokes no reasoner"
    );

    let mcp_args = json!({
        "target": target,
        "evidence": evidence,
        "timeout_ms": 5000,
        "idempotency_key": "del-mcp-1",
    });
    let mcp_first = mcp_session_app(
        &app,
        &conn,
        &[tools_call_request(1, "mind_deliberate", mcp_args.clone())],
    );
    let outcome = tool_ok(&mcp_first[0]);
    assert_eq!(outcome["status"], "settled", "{outcome}");
    let after_mcp = calls.load(Ordering::SeqCst);
    let mcp_replay = mcp_session_app(
        &app,
        &conn,
        &[tools_call_request(1, "mind_deliberate", mcp_args)],
    );
    let replayed = tool_ok(&mcp_replay[0]);
    assert_eq!(replayed["status"], outcome["status"]);
    assert_eq!(
        replayed["record"]["record_id"],
        outcome["record"]["record_id"]
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        after_mcp,
        "same-key MCP deliberate replay invokes no reasoner"
    );

    for key in ["del-cli-1", "del-mcp-1"] {
        let cli_receipt = run_ok(
            &app,
            &admin,
            &[
                "write-receipt",
                "--kind",
                "memory",
                "--operation",
                "mindcore.deliberate",
                "--idempotency-key",
                key,
            ],
        );
        assert_eq!(
            cli_receipt["receipt"]["state"]["status"], "committed",
            "{cli_receipt}"
        );
        let mcp_receipt = mcp_session_app(
            &app,
            &admin,
            &[tools_call_request(
                1,
                "mind_write_receipt",
                json!({
                    "kind": "memory",
                    "operation": "mindcore.deliberate",
                    "idempotency_key": key,
                }),
            )],
        );
        assert_eq!(
            tool_ok(&mcp_receipt[0])["receipt"]["state"]["status"],
            "committed"
        );
    }
}

#[test]
fn write_receipt_resolves_consolidate_receipt() {
    let (_dir, conn) = seed_fixture();
    let admin = admin_conn(&conn);
    let app = composed_app(Arc::new(AtomicUsize::new(0)));
    seed_live_record(
        &app,
        &admin,
        "Shared fact for the consolidate receipt lookup.",
        "receipt-cons",
    );
    let report = run_ok(
        &app,
        &conn,
        &[
            "consolidate",
            "--subject",
            SUBJECT,
            "--idempotency-key",
            "c-key",
        ],
    );
    assert_eq!(report["replayed"], false, "{report}");

    let cli_receipt = run_ok(
        &app,
        &admin,
        &[
            "write-receipt",
            "--kind",
            "memory",
            "--operation",
            "mindcore.consolidate",
            "--idempotency-key",
            "c-key",
        ],
    );
    assert_eq!(
        cli_receipt["receipt"]["state"]["status"], "committed",
        "{cli_receipt}"
    );
    let mcp_receipt = mcp_session_app(
        &app,
        &admin,
        &[tools_call_request(
            1,
            "mind_write_receipt",
            json!({
                "kind": "memory",
                "operation": "mindcore.consolidate",
                "idempotency_key": "c-key",
            }),
        )],
    );
    assert_eq!(
        tool_ok(&mcp_receipt[0])["receipt"]["state"]["status"],
        "committed"
    );
}
