//! Library-first composition, truthful capability advertisement, and standalone CLI/MCP gap
//! closure (`init`, `source write`/`source import`, `mind_source_write`, `mind_candidates_list`).

use std::any::Any;
use std::future::Future;
use std::num::NonZeroUsize;
use std::path::Path;
use std::pin::Pin;
use std::process::{Command as ProcessCommand, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use clap::Parser as _;
use mindcore_cli::cli::{
    Cli as MindcoreCli, Command as CliCommand, ConnectionArgs, ConsolidateTargetArg, ModeArg,
    SourceKindArg,
};
use mindcore_cli::context::{open_mind_with, MindConfig, RuntimeComposition};
use mindcore_cli::meta::{ADMIN_MCP_TOOLS, DEFAULT_MCP_TOOLS, SKILL_REASONER_MD};
use mindcore_cli::ops::{self, InitParams};
use mindcore_cli::{CustomTool, MindcoreApp, MindcoreCliBuilder};
use mindcore_runtime::ingest::{
    IngestProviders, PolicyBinding, PolicyDescriptor, ProviderBinding, RoleBindingDescriptor,
};
use mindcore_runtime::{
    AdoptionRoute, BlockingJoin, Capture, CognitiveTaskKind, Completion, ConsolidateTarget,
    ContextPack, Embedder, EmbeddingIdentity, HostServices, KnowledgeEntry, KnowledgeScope,
    MemoryCandidatesReviewDecision, MindProviders, MindStore, OpenMode, PolicyDecision, PolicyHook,
    PromptModule, Reasoner, Recall, RetainedRecord, SettlementDraft, SpiError, SpokeResult,
    StructuredReasonRequest, TenantAuthorities,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const TENANT: &str = "acme";
const OWNER: &str = "agent_pm";
const SUBJECT: &str = "subj_project";
const DOC_ID: &str = "spec.policy";
const DOC_TEXT: &str = "# Policy\n\nConcurrent WAL reads stay lock-free.\n";
const SHARED_SCOPE: &str = "spc_shared";
const SHARED_COLLECTION: &str = "shared";
const SHARED_ENTRY: &str = "ke_shared";

fn bin() -> ProcessCommand {
    ProcessCommand::new(env!("CARGO_BIN_EXE_mindcore"))
}

fn cli(root: &Path, mind_id: &str, allow_admin: bool, args: &[&str]) -> Output {
    let mut cmd = bin();
    cmd.env("MINDCORE_AUTHORITY_ROOT", root)
        .env("MINDCORE_TENANT", TENANT)
        .env("MINDCORE_MIND_ID", mind_id)
        .env("MINDCORE_PRINCIPAL_ID", OWNER)
        .env("MINDCORE_MODE", "auto");
    if allow_admin {
        cmd.arg("--allow-admin-writes");
    }
    cmd.args(args).output().expect("run mindcore")
}

fn parse_ok(out: &Output, ctx: &str) -> Value {
    assert!(
        out.status.success(),
        "{ctx}: command failed with {:?}: stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|err| panic!("{ctx}: stdout is not JSON ({err})"))
}

fn conn_args(root: &Path, allow_admin: bool) -> ConnectionArgs {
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

const MIND_ID: &str = "mind_composed";

fn seed(root: &Path) -> ConnectionArgs {
    let conn = conn_args(root, false);
    let created = futures_executor::block_on(ops::init(
        &conn,
        &RuntimeComposition::default(),
        InitParams {
            display_name: Some("Composed Mind"),
            subject: SUBJECT,
            mode: "auto",
            server_name: "mindcore",
            command: "mindcore",
        },
    ))
    .expect("init");
    assert_eq!(created["mind_created"], true);
    conn
}

fn mcp_session_binary(
    root: &Path,
    mind_id: &str,
    allow_admin: bool,
    requests: &[Value],
) -> Vec<Value> {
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
        use std::io::Write;
        let mut stdin = child.stdin.take().expect("stdin");
        for req in requests {
            stdin
                .write_all(serde_json::to_string(req).expect("encode").as_bytes())
                .expect("write request");
            stdin.write_all(b"\n").expect("write newline");
        }
    }
    let out = child.wait_with_output().expect("wait mcp");
    assert!(
        out.status.success(),
        "mcp failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .expect("utf8 stdout")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("json-rpc line"))
        .collect()
}

fn mcp_session_app(app: &MindcoreApp, conn: &ConnectionArgs, requests: &[Value]) -> Vec<Value> {
    let mut input = Vec::new();
    for req in requests {
        input.extend_from_slice(serde_json::to_string(req).expect("encode").as_bytes());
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

fn tool_payload(resp: &Value) -> Value {
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("missing tool payload: {resp}"));
    serde_json::from_str(text).unwrap_or_else(|err| panic!("bad tool payload ({err}): {text}"))
}

fn listed_tool_names(resp: &Value) -> Vec<String> {
    resp["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name").to_owned())
        .collect()
}

fn conn_without_journal(root: &Path, allow_admin: bool, mode: ModeArg) -> ConnectionArgs {
    let mut conn = conn_args(root, allow_admin);
    conn.journal_dir = None;
    conn.mode = mode;
    conn
}

fn absorb_command(key: &str, content: &str) -> CliCommand {
    CliCommand::Absorb {
        subject: SUBJECT.to_owned(),
        content: Some(content.to_owned()),
        content_json: None,
        context: None,
        kind_hint: None,
        occurred_at: None,
        idempotency_key: key.to_owned(),
        source_id: Some(DOC_ID.to_owned()),
        quote_span: Some(r#"{"byte_start":0,"byte_end":12}"#.to_owned()),
        source_kind: SourceKindArg::DocumentSpan,
        source_ref: None,
        extensions_json: None,
    }
}

fn absorb_pending_command(max_candidates: usize, key: &str) -> CliCommand {
    CliCommand::AbsorbPending {
        subject: SUBJECT.to_owned(),
        context: None,
        max_candidates,
        idempotency_key: key.to_owned(),
        cursor: None,
        skip_escalated: false,
    }
}

fn consolidate_command(max_records: usize, target: ConsolidateTarget, key: &str) -> CliCommand {
    CliCommand::Consolidate {
        subject: SUBJECT.to_owned(),
        context: None,
        max_records,
        target: match target {
            ConsolidateTarget::Knowledge => ConsolidateTargetArg::Knowledge,
            ConsolidateTarget::Cognition => ConsolidateTargetArg::Cognition,
            ConsolidateTarget::Both => ConsolidateTargetArg::Both,
        },
        idempotency_key: key.to_owned(),
        cursor: None,
    }
}

fn seed_pending(
    config: &MindConfig,
    runtime: &RuntimeComposition,
    text: &str,
    key: &str,
) -> String {
    futures_executor::block_on(async {
        let opened = open_mind_with(config, runtime).await.expect("open mind");
        let content = json!({"text": text});
        let extensions = json!({
            "mindcore": {
                "source_id": "docs/test",
                "quote_span": {"byte_start": 0, "byte_end": 4}
            }
        });
        let capture = Capture {
            subject: SUBJECT,
            context: None,
            content: &content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: key,
            extensions: Some(&extensions),
        };
        let outcome = match opened.mind.capture_with_receipt(&capture).await {
            SpokeResult::Ok(outcome) => outcome,
            SpokeResult::Reject(reject) => panic!("capture reject: {reject:?}"),
        };
        let response = serde_json::to_value(&outcome.response).expect("capture response");
        let candidate = response["result"]["candidate_ids"][0]
            .as_str()
            .expect("candidate id")
            .to_owned();
        opened.close().await;
        candidate
    })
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
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": arguments}})
}

/// Deterministic two-axis embedder: `harbor`/`access`/`gate` -> [1,0], `lunch` -> [0,1].
struct AxisEmbedder {
    identity: EmbeddingIdentity,
    calls: Arc<AtomicUsize>,
}

impl AxisEmbedder {
    fn new() -> (Arc<Self>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        (
            Arc::new(Self {
                identity: EmbeddingIdentity {
                    provider_id: "test".to_owned(),
                    model_id: "axis".to_owned(),
                    model_version: "1".to_owned(),
                    dim: 2,
                },
                calls: Arc::clone(&calls),
            }),
            calls,
        )
    }
}

#[async_trait]
impl Embedder for AxisEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(texts
            .iter()
            .map(|text| {
                let lower = text.to_lowercase();
                if lower.contains("harbor") || lower.contains("access") || lower.contains("gate") {
                    vec![1.0, 0.0]
                } else if lower.contains("lunch") {
                    vec![0.0, 1.0]
                } else {
                    vec![0.5, 0.5]
                }
            })
            .collect())
    }
}

struct TestReasoner;

#[async_trait]
impl Reasoner for TestReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        let payload: Value = serde_json::from_str(request.user_payload)
            .map_err(|error| SpiError::InvalidReasonerOutput(error.to_string()))?;
        match request.task_kind {
            CognitiveTaskKind::Absorb => {
                let record_id = payload
                    .pointer("/records/0/record_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        SpiError::InvalidReasonerOutput("absorb page had no record".to_owned())
                    })?;
                Ok(json!({"action": "promote", "evidence_ids": [record_id]}))
            }
            CognitiveTaskKind::Consolidate => {
                let target = payload
                    .get("target")
                    .and_then(Value::as_str)
                    .unwrap_or("both");
                if target == "cognition" {
                    return Ok(json!({"items": [{"action": "no_change"}]}));
                }
                let record_id = payload
                    .pointer("/clusters/0/records/0/record_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        SpiError::InvalidReasonerOutput("consolidate page had no record".to_owned())
                    })?;
                Ok(json!({"items": [{
                    "action": "distill_knowledge",
                    "canonical_name": "consolidated_gate_policy",
                    "summary": "the north gate is closed at dusk",
                    "entry_type": "fact",
                    "cited_record_ids": [record_id]
                }]}))
            }
            CognitiveTaskKind::Deliberate => Ok(json!({
                "recommendation": {"kind": "promote", "target_kind": "belief"},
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
                "no test answer for {other:?}"
            ))),
        }
    }
}

struct RecordingReasoner {
    prompts: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl Reasoner for RecordingReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.prompts
            .lock()
            .expect("prompt log lock")
            .push(request.system_prompt.to_owned());
        TestReasoner.reason_structured(request).await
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

fn seed_anchored_record(config: &MindConfig, runtime: &RuntimeComposition, text: &str, key: &str) {
    futures_executor::block_on(async {
        let opened = open_mind_with(config, runtime).await.expect("open mind");
        let content = json!({"text": text});
        let extensions = json!({
            "mindcore": {
                "source_id": "docs/test",
                "quote_span": {"byte_start": 0, "byte_end": 4}
            }
        });
        let capture = Capture {
            subject: SUBJECT,
            context: None,
            content: &content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: key,
            extensions: Some(&extensions),
        };
        let outcome = match opened.mind.capture_with_receipt(&capture).await {
            SpokeResult::Ok(outcome) => outcome,
            SpokeResult::Reject(reject) => panic!("capture reject: {reject:?}"),
        };
        let response = serde_json::to_value(&outcome.response).expect("capture response");
        let candidate = response["result"]["candidate_ids"][0]
            .as_str()
            .expect("candidate id")
            .to_owned();
        let decision: MemoryCandidatesReviewDecision =
            serde_json::from_value(json!({"action": "promote"})).expect("decision");
        match opened
            .mind
            .review_with_receipt(&candidate, &decision, &format!("{key}-review"))
            .await
        {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("review reject: {reject:?}"),
        }
        opened.close().await;
    });
}

fn typed_recall_texts(
    config: &MindConfig,
    runtime: &RuntimeComposition,
    query: &str,
) -> Vec<String> {
    futures_executor::block_on(async {
        let opened = open_mind_with(config, runtime).await.expect("open mind");
        let selection = json!({"mode": "subject_all"});
        let recall = Recall {
            subject: SUBJECT,
            selection: &selection,
            max_items: 20,
            max_bytes: None,
            query: Some(query),
            cursor: None,
        };
        let pack: ContextPack = match opened
            .mind
            .recall_context(&recall, NonZeroUsize::new(2048).expect("nonzero"))
            .await
        {
            SpokeResult::Ok(pack) => pack,
            SpokeResult::Reject(reject) => panic!("recall reject: {reject:?}"),
        };
        opened.close().await;
        pack.records
            .iter()
            .map(|record| match record {
                RetainedRecord::LiveRecord(live) => live.content.text.clone(),
                RetainedRecord::TombstonedRecord(row) => row.content.text.clone(),
            })
            .collect()
    })
}

fn recall_context_command(query: &str) -> CliCommand {
    CliCommand::RecallContext {
        subject: SUBJECT.to_owned(),
        selection: r#"{"mode":"subject_all"}"#.to_owned(),
        max_items: 20,
        max_bytes: None,
        query: Some(query.to_owned()),
        cursor: None,
        max_tokens: NonZeroUsize::new(2048).expect("nonzero"),
        knowledge_reserve: None,
    }
}

fn frame_command(query: &str) -> CliCommand {
    CliCommand::Frame {
        request_json: None,
        file: None,
        subject: Some(SUBJECT.to_owned()),
        counterparty_id: None,
        scene_ctx: None,
        query: Some(query.to_owned()),
        selection: None,
        max_items: Some(20),
        k: Some(10),
        per_document_cap: Some(5),
        budget: Some(4096),
        min_reserve: Some(0),
        now: None,
        host_ext_json: None,
        watermark_json: None,
    }
}

#[test]
fn init_is_idempotent_and_emits_credential_free_mcp_config() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("fresh-authority");
    let mind = "mind_init";

    let first = parse_ok(&cli(&root, mind, false, &["init", "--json"]), "first init");
    assert_eq!(first["mind_created"], true);
    assert_eq!(first["tenant"], TENANT);
    assert_eq!(first["mind_id"], mind);
    assert_eq!(first["principal_id"], OWNER);
    assert_eq!(first["subject"], "default");
    assert_eq!(first["mind"]["mind_id"], mind);

    let server = &first["mcp_config"]["mcpServers"]["mindcore"];
    assert_eq!(server["command"], "mindcore");
    assert_eq!(server["args"], json!(["mcp"]));
    let env = &server["env"];
    assert_eq!(env["MINDCORE_AUTHORITY_ROOT"], root.display().to_string());
    assert_eq!(env["MINDCORE_TENANT"], TENANT);
    assert_eq!(env["MINDCORE_MIND_ID"], mind);
    assert_eq!(env["MINDCORE_PRINCIPAL_ID"], OWNER);
    assert_eq!(env["MINDCORE_MODE"], "auto");
    assert!(
        env.get("MINDCORE_JOURNAL_DIR").is_none(),
        "no journal dir was configured, so none is emitted: {env}"
    );

    // Credential-free: the config carries only connection coordinates and MINDCORE_* env names.
    let serialized = first["mcp_config"].to_string().to_lowercase();
    for needle in [
        "token",
        "secret",
        "password",
        "passwd",
        "credential",
        "api_key",
        "apikey",
        "bearer",
        "authorization",
    ] {
        assert!(
            !serialized.contains(needle),
            "init MCP config leaked credential-like text '{needle}': {serialized}"
        );
    }

    // Re-running is idempotent: same config, no duplicate Mind, default subject already ensured.
    let second = parse_ok(&cli(&root, mind, false, &["init", "--json"]), "second init");
    assert_eq!(second["mind_created"], false);
    assert_eq!(second["mcp_config"], first["mcp_config"]);
    assert_eq!(second["mind"]["mind_id"], mind);

    let listed = parse_ok(
        &cli(&root, mind, false, &["mind", "list", "--json"]),
        "mind list",
    );
    assert_eq!(listed["minds"].as_array().expect("minds").len(), 1);

    let candidates = parse_ok(
        &cli(
            &root,
            mind,
            false,
            &["candidates", "list", "--subject", "default", "--json"],
        ),
        "candidates list default subject",
    );
    assert!(candidates["candidates"].is_array());
}

#[test]
fn source_write_import_and_mcp_source_write_power_search_and_read() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let mind = "mind_sources";
    parse_ok(&cli(&root, mind, false, &["init", "--json"]), "init");

    // Admin gate: source write/import refuse without --allow-admin-writes (exit 3).
    for args in [
        vec![
            "source",
            "write",
            "--entry-id",
            DOC_ID,
            "--text",
            "blocked",
            "--request-id",
            "src-blocked",
            "--json",
        ],
        vec![
            "source",
            "import",
            "--batch-id",
            "blocked-batch",
            "--file",
            "missing.md",
            "--json",
        ],
    ] {
        let out = cli(&root, mind, false, &args);
        assert_eq!(out.status.code(), Some(3), "args={args:?}");
        let err: Value = serde_json::from_slice(&out.stderr).expect("json error");
        assert_eq!(err["code"], "ADMIN_WRITES_DISABLED", "args={args:?}");
    }

    // source write + idempotent replay.
    let write_args = [
        "source",
        "write",
        "--entry-id",
        DOC_ID,
        "--text",
        DOC_TEXT,
        "--request-id",
        "src-write-1",
        "--json",
    ];
    let written = parse_ok(&cli(&root, mind, true, &write_args), "source write");
    assert_eq!(written["entry"]["entry_id"], DOC_ID);
    assert_eq!(written["replayed"], false);
    let replay = parse_ok(&cli(&root, mind, true, &write_args), "source write replay");
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["entry"]["entry_id"], DOC_ID);

    // source read + passage restore the exact bytes.
    let read = parse_ok(
        &cli(
            &root,
            mind,
            false,
            &["source", "read", "--entry-id", DOC_ID, "--json"],
        ),
        "source read",
    );
    assert_eq!(read["entry_id"], DOC_ID);
    assert_eq!(read["bytes"], DOC_TEXT);
    let passage = parse_ok(
        &cli(
            &root,
            mind,
            false,
            &[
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
            ],
        ),
        "source passage",
    );
    assert_eq!(passage["text"], "# Policy");

    // The written document powers search.
    let search = parse_ok(
        &cli(
            &root,
            mind,
            false,
            &["search", "--query", "Concurrent", "--limit", "5", "--json"],
        ),
        "search written doc",
    );
    let hits = search["hits"].as_array().expect("hits");
    assert!(
        hits.iter()
            .any(|hit| hit["handle"]["document"]["entry_id"] == DOC_ID),
        "search did not return the written source: {search}"
    );

    // source import writes a create-only batch from files.
    let file_a = temp.path().join("alpha.md");
    let file_b = temp.path().join("beta.md");
    let text_a = "# Alpha\n\nquokka_unique_token one.\n";
    let text_b = "# Beta\n\nwombat_unique_token two.\n";
    std::fs::write(&file_a, text_a).expect("write alpha");
    std::fs::write(&file_b, text_b).expect("write beta");
    let file_a_arg = file_a.display().to_string();
    let file_b_arg = file_b.display().to_string();
    let imported = parse_ok(
        &cli(
            &root,
            mind,
            true,
            &[
                "source",
                "import",
                "--batch-id",
                "batch-1",
                "--file",
                &file_a_arg,
                "--file",
                &file_b_arg,
                "--json",
            ],
        ),
        "source import",
    );
    assert_eq!(imported["replayed"], false);
    let documents = imported["result"]["documents"]
        .as_array()
        .expect("documents");
    assert_eq!(documents.len(), 2);
    assert_eq!(documents[0]["version"], 1);
    assert_eq!(documents[1]["version"], 1);
    let imported_b = documents[1]["entry_id"].as_str().expect("entry id");
    let imported_b_read = parse_ok(
        &cli(
            &root,
            mind,
            false,
            &["source", "read", "--entry-id", imported_b, "--json"],
        ),
        "source read imported",
    );
    assert_eq!(imported_b_read["bytes"], text_b);
    let imported_search = parse_ok(
        &cli(
            &root,
            mind,
            false,
            &[
                "search",
                "--query",
                "quokka_unique_token",
                "--limit",
                "5",
                "--json",
            ],
        ),
        "search imported doc",
    );
    assert!(
        imported_search["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .any(|hit| { hit["handle"]["document"]["entry_id"] == documents[0]["entry_id"] }),
        "search did not return the imported document: {imported_search}"
    );

    // MCP mind_source_write is admin-gated and writes a searchable document.
    let mcp_content = "MCP source write mentions zygote_unique_token.";
    let requests = [
        initialize_request(1),
        tools_list_request(2),
        tools_call_request(
            3,
            "mind_source_write",
            json!({
                "entry_id": "spec.mcpdoc",
                "content": mcp_content,
                "request_id": "mcp-src-1"
            }),
        ),
    ];
    let admin_responses = mcp_session_binary(&root, mind, true, &requests);
    let admin_tools = listed_tool_names(&admin_responses[1]);
    assert!(admin_tools.contains(&"mind_source_write".to_owned()));
    assert_eq!(admin_responses[2]["result"]["isError"], false);
    let mcp_payload = tool_payload(&admin_responses[2]);
    assert_eq!(mcp_payload["entry"]["entry_id"], "spec.mcpdoc");
    assert_eq!(mcp_payload["replayed"], false);

    let mcp_search = parse_ok(
        &cli(
            &root,
            mind,
            false,
            &[
                "search",
                "--query",
                "zygote_unique_token",
                "--limit",
                "5",
                "--json",
            ],
        ),
        "search mcp source",
    );
    assert!(
        mcp_search["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .any(|hit| hit["handle"]["document"]["entry_id"] == "spec.mcpdoc"),
        "search did not return the MCP-written source: {mcp_search}"
    );

    // Without --allow-admin-writes, mind_source_write is hidden and refused by name.
    let denied_requests = [
        initialize_request(1),
        tools_list_request(2),
        tools_call_request(
            3,
            "mind_source_write",
            json!({"entry_id": "spec.denied", "content": "no", "request_id": "denied-1"}),
        ),
    ];
    let denied_responses = mcp_session_binary(&root, mind, false, &denied_requests);
    assert!(!listed_tool_names(&denied_responses[1]).contains(&"mind_source_write".to_owned()));
    assert_eq!(denied_responses[2]["result"]["isError"], true);
    assert_eq!(
        tool_payload(&denied_responses[2])["code"],
        "ADMIN_WRITES_DISABLED"
    );
}

#[test]
fn mind_candidates_list_matches_cli_candidates_list_and_default_tools_exclude_reasoner() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let mind = "mind_candidates";
    parse_ok(&cli(&root, mind, false, &["init", "--json"]), "init");

    parse_ok(
        &cli(
            &root,
            mind,
            false,
            &["subject", "ensure", "--subject", SUBJECT, "--json"],
        ),
        "subject ensure",
    );

    parse_ok(
        &cli(
            &root,
            mind,
            false,
            &[
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "candidate awaiting review",
                "--idempotency-key",
                "cap-cand-1",
                "--source-id",
                DOC_ID,
                "--quote-span",
                r#"{"byte_start":0,"byte_end":8}"#,
                "--json",
            ],
        ),
        "capture pending candidate",
    );

    let cli_list = parse_ok(
        &cli(
            &root,
            mind,
            false,
            &[
                "candidates",
                "list",
                "--subject",
                SUBJECT,
                "--status",
                "pending",
                "--json",
            ],
        ),
        "cli candidates list",
    );
    assert_eq!(
        cli_list["candidates"].as_array().expect("candidates").len(),
        1
    );

    let responses = mcp_session_binary(
        &root,
        mind,
        false,
        &[
            initialize_request(1),
            tools_list_request(2),
            tools_call_request(
                3,
                "mind_candidates_list",
                json!({"subject": SUBJECT, "status": "pending"}),
            ),
            tools_call_request(
                4,
                "mind_candidates_list",
                json!({"subject": SUBJECT, "status": "bogus"}),
            ),
        ],
    );
    let tools = listed_tool_names(&responses[1]);
    assert!(tools.contains(&"mind_candidates_list".to_owned()));
    assert_eq!(
        tools
            .iter()
            .filter(|name| name.as_str() != "mind_source_write")
            .cloned()
            .collect::<Vec<_>>(),
        DEFAULT_MCP_TOOLS
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>()
    );
    assert!(!tools.contains(&"mind_absorb".to_owned()));
    assert!(!tools.contains(&"mind_absorb_pending".to_owned()));
    assert!(!tools.contains(&"mind_deliberate".to_owned()));
    for admin in ADMIN_MCP_TOOLS {
        assert!(
            !tools.contains(&(*admin).to_owned()),
            "leaked admin {admin}"
        );
    }
    assert_eq!(responses[2]["result"]["isError"], false);
    assert_eq!(tool_payload(&responses[2]), cli_list);
    assert_eq!(responses[3]["result"]["isError"], true);
    assert_eq!(tool_payload(&responses[3])["code"], "INVALID_INPUT");
}

#[test]
fn default_binary_cli_does_not_advertise_reasoner_commands() {
    let help = bin().arg("--help").output().expect("--help");
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("init"));
    assert!(help_text.contains("source"));
    assert!(
        !help_text.contains("absorb"),
        "--help leaked absorb: {help_text}"
    );
    assert!(
        !help_text.contains("deliberate"),
        "--help leaked deliberate: {help_text}"
    );
    assert!(
        !help_text.contains("consolidate"),
        "--help leaked consolidate: {help_text}"
    );

    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let mind = "mind_default_cli";
    parse_ok(&cli(&root, mind, false, &["init", "--json"]), "init");

    let absorb = cli(
        &root,
        mind,
        false,
        &[
            "absorb",
            "--subject",
            SUBJECT,
            "--content",
            "x",
            "--idempotency-key",
            "abs-default",
            "--source-id",
            DOC_ID,
            "--quote-span",
            r#"{"byte_start":0,"byte_end":1}"#,
            "--json",
        ],
    );
    assert_eq!(absorb.status.code(), Some(2));
    let err: Value = serde_json::from_slice(&absorb.stderr).expect("json error");
    assert_eq!(err["code"], "CAPABILITY_UNAVAILABLE");

    let absorb_pending = cli(
        &root,
        mind,
        false,
        &[
            "absorb-pending",
            "--subject",
            SUBJECT,
            "--idempotency-key",
            "ap-default",
            "--json",
        ],
    );
    assert_eq!(absorb_pending.status.code(), Some(2));
    let err: Value = serde_json::from_slice(&absorb_pending.stderr).expect("json error");
    assert_eq!(err["code"], "CAPABILITY_UNAVAILABLE");

    let consolidate = cli(
        &root,
        mind,
        false,
        &[
            "consolidate",
            "--subject",
            SUBJECT,
            "--idempotency-key",
            "cons-default",
            "--json",
        ],
    );
    assert_eq!(consolidate.status.code(), Some(2));
    let err: Value = serde_json::from_slice(&consolidate.stderr).expect("json error");
    assert_eq!(err["code"], "CAPABILITY_UNAVAILABLE");

    #[cfg(feature = "deliberation")]
    {
        let deliberate = cli(
            &root,
            mind,
            false,
            &[
                "deliberate",
                "--target-json",
                r#"{"carrier":{"kind":"knowledge_entry","namespace":"mindcore","id":"x"},"target_id":"t","kind":"proposition"}"#,
                "--json",
            ],
        );
        assert_eq!(deliberate.status.code(), Some(2));
        let err: Value = serde_json::from_slice(&deliberate.stderr).expect("json error");
        assert_eq!(err["code"], "CAPABILITY_UNAVAILABLE");
    }
}

#[test]
fn library_composition_advertises_installed_capabilities_and_custom_tools() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let conn = seed(&root);

    // Bare composition: default binary tool surface, no reasoner/embedder capabilities.
    let bare = MindcoreCliBuilder::new().build();
    assert!(!bare.installed_absorb());
    assert!(!bare.installed_deliberate());
    let bare_registry = bare.tool_registry();
    let bare_default: Vec<&str> = bare_registry
        .iter()
        .filter(|tool| !tool.admin_only)
        .map(|tool| tool.name.as_str())
        .collect();
    let bare_admin: Vec<&str> = bare_registry
        .iter()
        .filter(|tool| tool.admin_only)
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(bare_default, DEFAULT_MCP_TOOLS);
    assert_eq!(bare_admin, ADMIN_MCP_TOOLS);
    assert!(!bare_default.contains(&"mind_absorb"));
    assert!(!bare_default.contains(&"mind_absorb_pending"));
    assert!(!bare_default.contains(&"mind_consolidate"));
    assert!(!bare_default.contains(&"mind_deliberate"));
    assert_eq!(bare.skill_text(), mindcore_cli::meta::SKILL_MD);
    assert!(!bare.skill_text().contains(SKILL_REASONER_MD.trim_end()));
    assert!(!bare.skill_text().contains("mind_absorb"));
    assert!(!bare.skill_text().contains("mind_consolidate"));
    assert!(!bare.skill_text().contains("deliberate"));

    let bare_mcp = mcp_session_app(
        &bare,
        &conn,
        &[
            initialize_request(1),
            tools_list_request(2),
            tools_call_request(3, "mind_absorb", json!({})),
            tools_call_request(4, "mind_absorb_pending", json!({})),
            tools_call_request(5, "mind_consolidate", json!({})),
        ],
    );
    assert_eq!(bare_mcp[0]["result"]["serverInfo"]["name"], "mindcore");
    assert_eq!(
        listed_tool_names(&bare_mcp[1]),
        DEFAULT_MCP_TOOLS
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        bare_mcp[2]["error"]["code"], -32602,
        "unknown tool: {}",
        bare_mcp[2]
    );
    assert_eq!(
        bare_mcp[3]["error"]["code"], -32602,
        "unknown tool: {}",
        bare_mcp[3]
    );
    assert_eq!(
        bare_mcp[4]["error"]["code"], -32602,
        "unknown tool: {}",
        bare_mcp[4]
    );

    // Composed binary: inject reasoner + embedder + policy, custom server identity, skill addendum,
    // custom MCP tools (one admin-only).
    let (embedder, _calls) = AxisEmbedder::new();
    let composed = MindcoreCliBuilder::new()
        .providers(MindProviders {
            embedder: Some(embedder),
            reasoner: Some(Arc::new(TestReasoner)),
            policy_hook: Some(Arc::new(AutoPolicy)),
            lens: None,
            ..MindProviders::default()
        })
        .server_name("acme-mind")
        .server_version("acme-cli")
        .skill_addendum("Custom addendum line.")
        .custom_tool(CustomTool::new(
            "acme_ping",
            "Reply with pong.",
            json!({"type": "object", "properties": {}, "additionalProperties": false}),
            |_| Ok(json!({"pong": true})),
        ))
        .custom_tool(
            CustomTool::new(
                "acme_admin",
                "Admin-only custom tool.",
                json!({"type": "object", "properties": {}}),
                |_| Ok(json!({"admin": true})),
            )
            .admin_only(true),
        )
        .build();
    assert!(composed.installed_absorb());
    assert_eq!(
        composed.installed_deliberate(),
        cfg!(feature = "deliberation")
    );
    assert!(composed.skill_text().contains("Custom addendum line."));
    assert!(composed
        .skill_text()
        .starts_with(mindcore_cli::meta::SKILL_MD));
    assert!(composed.skill_text().contains("absorb"));
    assert!(composed.skill_text().contains("absorb-pending"));
    assert!(composed.skill_text().contains("mind_absorb"));
    assert!(composed.skill_text().contains("mind_absorb_pending"));
    assert!(composed.skill_text().contains("consolidate"));
    assert!(composed.skill_text().contains("mind_consolidate"));
    assert_eq!(
        composed.skill_text().contains("deliberate"),
        cfg!(feature = "deliberation")
    );
    assert_eq!(
        composed.skill_text().contains("mind_deliberate"),
        cfg!(feature = "deliberation")
    );

    let composed_registry = composed.tool_registry();
    let composed_default: Vec<&str> = composed_registry
        .iter()
        .filter(|tool| !tool.admin_only)
        .map(|tool| tool.name.as_str())
        .collect();
    assert!(composed_default.contains(&"mind_absorb"));
    assert!(composed_default.contains(&"mind_absorb_pending"));
    assert!(composed_default.contains(&"mind_consolidate"));
    assert!(composed_default.contains(&"acme_ping"));
    assert_eq!(
        composed_default.contains(&"mind_deliberate"),
        cfg!(feature = "deliberation")
    );
    assert!(!composed_default.contains(&"acme_admin"));

    let mcp = mcp_session_app(
        &composed,
        &conn,
        &[
            initialize_request(1),
            tools_list_request(2),
            tools_call_request(3, "acme_ping", json!({})),
            tools_call_request(4, "acme_admin", json!({})),
        ],
    );
    assert_eq!(mcp[0]["result"]["serverInfo"]["name"], "acme-mind");
    assert_eq!(mcp[0]["result"]["serverInfo"]["version"], "acme-cli");
    let names = listed_tool_names(&mcp[1]);
    assert!(names.contains(&"mind_absorb".to_owned()));
    assert!(names.contains(&"mind_absorb_pending".to_owned()));
    assert!(names.contains(&"mind_consolidate".to_owned()));
    assert_eq!(
        names.contains(&"mind_deliberate".to_owned()),
        cfg!(feature = "deliberation")
    );
    assert!(names.contains(&"acme_ping".to_owned()));
    assert!(!names.contains(&"acme_admin".to_owned()));
    assert!(!names.contains(&"mind_source_write".to_owned()));
    assert_eq!(mcp[2]["result"]["isError"], false);
    assert_eq!(tool_payload(&mcp[2]), json!({"pong": true}));
    assert_eq!(mcp[3]["result"]["isError"], true);
    assert_eq!(tool_payload(&mcp[3])["code"], "ADMIN_WRITES_DISABLED");

    // With --allow-admin-writes, admin custom and built-in admin tools are advertised and runnable.
    let admin_conn = conn_args(&root, true);
    let admin_mcp = mcp_session_app(
        &composed,
        &admin_conn,
        &[
            tools_list_request(1),
            tools_call_request(2, "acme_admin", json!({})),
        ],
    );
    let admin_names = listed_tool_names(&admin_mcp[0]);
    assert!(admin_names.contains(&"acme_admin".to_owned()));
    assert!(admin_names.contains(&"mind_source_write".to_owned()));
    assert_eq!(tool_payload(&admin_mcp[1]), json!({"admin": true}));
}

struct PassThroughCompletion;

impl Completion for PassThroughCompletion {
    fn complete(
        &self,
        task: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
    ) -> Result<(), BlockingJoin> {
        futures_executor::block_on(task);
        Ok(())
    }

    fn complete_erased(
        &self,
        task: Pin<Box<dyn Future<Output = Box<dyn Any + Send>> + Send + 'static>>,
    ) -> Result<Box<dyn Any + Send>, BlockingJoin> {
        Ok(futures_executor::block_on(task))
    }

    fn abandon(&self, cleanup: Box<dyn FnOnce() + Send + 'static>) {
        cleanup();
    }
}

fn shared_row(entry_id: &str) -> KnowledgeEntry {
    serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": "character",
        "canonical_name": format!("row {entry_id}"),
        "status": "confirmed",
        "body": {},
        "extensions": {},
        "revision": 1,
        "source_anchor": {
            "schema_version": 1,
            "source_id": format!("docs/{entry_id}"),
            "extensions": {"mindcore": {}},
        },
    }))
    .expect("valid knowledge row")
}

#[test]
fn library_composition_wires_ingest_adoption_and_host_services() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    seed(&root);

    // The host's shared source row the adoption route names.
    futures_executor::block_on(async {
        let authorities = match TenantAuthorities::open(root.clone()).await {
            SpokeResult::Ok(authorities) => authorities,
            SpokeResult::Reject(reject) => panic!("open authorities: {reject:?}"),
        };
        let tenant = match authorities.for_tenant(TENANT).await {
            SpokeResult::Ok(tenant) => tenant,
            SpokeResult::Reject(reject) => panic!("tenant: {reject:?}"),
        };
        let store = MindStore::from_tenant(&tenant, HostServices::single_threaded());
        let written = store
            .knowledge(KnowledgeScope::new(SHARED_COLLECTION))
            .write_carrier_entry(shared_row(SHARED_ENTRY), None)
            .await;
        assert!(
            matches!(written, SpokeResult::Ok(_)),
            "seed shared source row: {written:?}"
        );
        store.close().await;
        authorities.close_all().await;
    });

    let ingest = IngestProviders {
        extractor: ProviderBinding {
            descriptor: RoleBindingDescriptor {
                binding_id: "extractor.v1".to_owned(),
                implementation: "test-extractor".to_owned(),
            },
            reasoner: Arc::new(TestReasoner),
        },
        reviewer: ProviderBinding {
            descriptor: RoleBindingDescriptor {
                binding_id: "reviewer.v1".to_owned(),
                implementation: "test-reviewer".to_owned(),
            },
            reasoner: Arc::new(TestReasoner),
        },
        policy: PolicyBinding {
            descriptor: PolicyDescriptor {
                policy_id: "policy.v1".to_owned(),
                mode: "auto".to_owned(),
            },
            hook: Arc::new(AutoPolicy),
        },
    };
    let host_services =
        HostServices::single_threaded().with_completion(Arc::new(PassThroughCompletion));
    let composed = MindcoreCliBuilder::new()
        .ingest_providers(ingest)
        .adoption_route(AdoptionRoute {
            scope_id: SHARED_SCOPE.to_owned(),
            source: KnowledgeScope::new(SHARED_COLLECTION),
        })
        .host_services(host_services.clone())
        .build();

    let runtime = composed.runtime();
    let wired_ingest = runtime.ingest_providers.as_ref().expect("ingest wired");
    assert_eq!(wired_ingest.extractor.descriptor.binding_id, "extractor.v1");
    assert_eq!(wired_ingest.reviewer.descriptor.binding_id, "reviewer.v1");
    assert_eq!(wired_ingest.policy.descriptor.policy_id, "policy.v1");
    assert_eq!(
        runtime
            .adoption_route
            .as_ref()
            .expect("route wired")
            .scope_id,
        SHARED_SCOPE
    );
    assert!(runtime
        .host_services
        .as_ref()
        .expect("host services wired")
        .same_composition(&host_services));

    // Opening a Mind through the composed runtime installs the injected host services on the
    // repository cache.
    let conn = conn_args(&root, true);
    let config = MindConfig::from_args(&conn).expect("mind config");
    let opened = futures_executor::block_on(open_mind_with(&config, runtime)).expect("open mind");
    assert!(opened
        .tenant
        .repos
        .services()
        .same_composition(&host_services));
    futures_executor::block_on(opened.close());

    let request_json = json!({
        "source_scope_id": SHARED_SCOPE,
        "source_entry_id": SHARED_ENTRY,
        "source_revision": 1,
        "destination_scope_id": MIND_ID,
        "idempotency_key": "adopt-shared-1",
    })
    .to_string();

    // Without a bound route the same adopt is the fixed NOT_AUTHORIZED refusal.
    let bare = MindcoreCliBuilder::new().build();
    let bare_err = bare
        .execute(
            &conn_args(&root, true),
            CliCommand::Adopt {
                request_json: Some(request_json.clone()),
                file: None,
            },
        )
        .expect_err("bare adopt must refuse");
    assert_eq!(bare_err.code, "NOT_AUTHORIZED");

    // With the configured route the adopt reaches the adoption port and writes the copy.
    let adopted = composed
        .execute(
            &conn,
            CliCommand::Adopt {
                request_json: Some(request_json),
                file: None,
            },
        )
        .expect("composed adopt");
    assert_eq!(adopted["response"]["outcome"], "adopted");
}

#[test]
fn composed_reasoner_unlocks_absorb_and_deliberate_cli_and_mcp() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let conn = seed(&root);
    let config = MindConfig::from_args(&conn).expect("mind config");
    seed_anchored_record(
        &config,
        &RuntimeComposition::default(),
        "the north gate is closed at dusk",
        "evidence-record-1",
    );

    let app = MindcoreCliBuilder::new()
        .reasoner(Arc::new(TestReasoner))
        .policy_hook(Arc::new(AutoPolicy))
        .build();

    // CLI absorb settles through the injected reasoner.
    let absorbed = app
        .execute(
            &conn,
            CliCommand::Absorb {
                subject: SUBJECT.to_owned(),
                content: Some("the gate shuts at dusk".to_owned()),
                content_json: None,
                context: None,
                kind_hint: None,
                occurred_at: None,
                idempotency_key: "abs-cli-1".to_owned(),
                source_id: Some(DOC_ID.to_owned()),
                quote_span: Some(r#"{"byte_start":0,"byte_end":12}"#.to_owned()),
                source_kind: SourceKindArg::DocumentSpan,
                source_ref: None,
                extensions_json: None,
            },
        )
        .expect("cli absorb");
    assert_eq!(absorbed["replayed"], false);
    assert_eq!(absorbed["response"][0]["status"], "settled");
    assert!(absorbed["response"][0]["record_ids"]
        .as_array()
        .is_some_and(|ids| !ids.is_empty()));

    // MCP mind_absorb settles too.
    let mcp = mcp_session_app(
        &app,
        &conn,
        &[
            tools_list_request(1),
            tools_call_request(
                2,
                "mind_absorb",
                json!({
                    "subject": SUBJECT,
                    "content": "the gate opens at dawn",
                    "idempotency_key": "abs-mcp-1",
                    "extensions": {
                        "mindcore": {
                            "source_id": DOC_ID,
                            "quote_span": {"byte_start": 0, "byte_end": 12}
                        }
                    }
                }),
            ),
        ],
    );
    let names = listed_tool_names(&mcp[0]);
    assert!(names.contains(&"mind_absorb".to_owned()));
    assert_eq!(
        names.contains(&"mind_deliberate".to_owned()),
        cfg!(feature = "deliberation")
    );
    assert_eq!(mcp[1]["result"]["isError"], false, "mcp absorb: {}", mcp[1]);
    let mcp_absorbed = tool_payload(&mcp[1]);
    assert_eq!(mcp_absorbed["response"][0]["status"], "settled");

    #[cfg(feature = "deliberation")]
    {
        let carrier = app.execute(&conn, CliCommand::Status).expect("status")["carrier_entry_id"]
            .as_str()
            .expect("carrier id")
            .to_owned();
        let target = json!({
            "carrier": {"kind": "knowledge_entry", "namespace": "mindcore", "id": carrier},
            "target_id": "prop_north_gate",
            "kind": "proposition"
        });
        let evidence = json!([{"id": "ev_gate", "text": "the north gate is closed at dusk"}]);

        let settled = app
            .execute(
                &conn,
                CliCommand::Deliberate {
                    target_json: Some(target.to_string()),
                    file: None,
                    evidence_json: Some(evidence.to_string()),
                    timeout_ms: Some(5000),
                    idempotency_key: None,
                },
            )
            .expect("cli deliberate");
        assert_eq!(settled["status"], "settled", "deliberate: {settled}");
        assert!(settled["record"].is_object());
        assert!(settled["judgment"].is_object());
        assert!(settled["mind_state_version"].is_number());

        let cognition = app
            .execute(&conn, CliCommand::Cognition { command: None })
            .expect("cognition");
        assert!(
            cognition["records"]
                .as_array()
                .is_some_and(|records| !records.is_empty()),
            "deliberate settled a cognition record: {cognition}"
        );

        let mcp_target = json!({
            "carrier": {"kind": "knowledge_entry", "namespace": "mindcore", "id": carrier},
            "target_id": "prop_north_gate_mcp",
            "kind": "proposition"
        });
        let mcp_deliberate = mcp_session_app(
            &app,
            &conn,
            &[
                tools_list_request(1),
                tools_call_request(
                    2,
                    "mind_deliberate",
                    json!({"target": mcp_target, "evidence": evidence, "timeout_ms": 5000}),
                ),
            ],
        );
        assert!(listed_tool_names(&mcp_deliberate[0]).contains(&"mind_deliberate".to_owned()));
        assert_eq!(
            mcp_deliberate[1]["result"]["isError"], false,
            "mcp deliberate: {}",
            mcp_deliberate[1]
        );
        assert_eq!(tool_payload(&mcp_deliberate[1])["status"], "settled");
    }
}

#[test]
fn composed_reasoner_unlocks_consolidate_cli_and_mcp() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let conn = seed(&root);
    let config = MindConfig::from_args(&conn).expect("mind config");
    seed_anchored_record(
        &config,
        &RuntimeComposition::default(),
        "the north gate is closed at dusk",
        "evidence-record-1",
    );

    // CLI parse: defaults (max-records 32, target both) and target enum values.
    let parsed = MindcoreCli::try_parse_from([
        "mindcore",
        "consolidate",
        "--subject",
        SUBJECT,
        "--idempotency-key",
        "cons-parsed",
    ])
    .expect("parse consolidate defaults");
    match parsed.command {
        Some(CliCommand::Consolidate {
            subject,
            context,
            max_records,
            target,
            idempotency_key,
            cursor,
        }) => {
            assert_eq!(subject, SUBJECT);
            assert!(context.is_none());
            assert_eq!(max_records, 32);
            assert_eq!(target, ConsolidateTargetArg::Both);
            assert_eq!(idempotency_key, "cons-parsed");
            assert!(cursor.is_none());
        }
        other => panic!("unexpected parsed command: {other:?}"),
    }
    for (raw, expected) in [
        ("knowledge", ConsolidateTargetArg::Knowledge),
        ("cognition", ConsolidateTargetArg::Cognition),
        ("both", ConsolidateTargetArg::Both),
    ] {
        let parsed = MindcoreCli::try_parse_from([
            "mindcore",
            "consolidate",
            "--subject",
            SUBJECT,
            "--idempotency-key",
            "cons-target",
            "--target",
            raw,
        ])
        .expect("parse consolidate target");
        match parsed.command {
            Some(CliCommand::Consolidate { target, .. }) => assert_eq!(target, expected),
            other => panic!("unexpected parsed command: {other:?}"),
        }
    }
    for raw in ["0", "257"] {
        assert!(
            MindcoreCli::try_parse_from([
                "mindcore",
                "consolidate",
                "--subject",
                SUBJECT,
                "--idempotency-key",
                "cons-parsed",
                "--max-records",
                raw,
            ])
            .is_err(),
            "--max-records {raw} must be rejected"
        );
    }
    assert!(
        MindcoreCli::try_parse_from(["mindcore", "consolidate", "--subject", SUBJECT]).is_err(),
        "--idempotency-key is mandatory"
    );

    let app = MindcoreCliBuilder::new()
        .reasoner(Arc::new(TestReasoner))
        .policy_hook(Arc::new(AutoPolicy))
        .build();

    for (max_records, key) in [(0, "cons-zero"), (257, "cons-too-many")] {
        let err = app
            .execute(
                &conn,
                consolidate_command(max_records, ConsolidateTarget::Both, key),
            )
            .expect_err("out-of-range max records must refuse");
        assert_eq!(err.code, "INVALID_INPUT", "{err:?}");
        assert_eq!(err.exit_code, 2);
    }

    let report = app
        .execute(
            &conn,
            consolidate_command(32, ConsolidateTarget::Both, "cons-cli-1"),
        )
        .expect("cli consolidate");
    assert_eq!(report["replayed"], false);
    assert_eq!(report["items"][0]["kind"], "knowledge_distilled");
    let settled = report["settled_knowledge_ids"]
        .as_array()
        .expect("settled knowledge ids");
    assert_eq!(settled.len(), 1);
    assert_eq!(report["superseded_knowledge_ids"], json!([]));
    assert_eq!(report["settled_cognition_ids"], json!([]));
    assert_eq!(report["escalations"], json!([]));
    assert_eq!(report["has_more"], false);

    let replay = app
        .execute(
            &conn,
            consolidate_command(32, ConsolidateTarget::Both, "cons-cli-1"),
        )
        .expect("cli consolidate replay");
    assert_eq!(replay["replayed"], true);
    assert_eq!(
        replay["settled_knowledge_ids"],
        report["settled_knowledge_ids"]
    );

    let knowledge = app
        .execute(
            &conn,
            consolidate_command(32, ConsolidateTarget::Knowledge, "cons-cli-knowledge"),
        )
        .expect("cli consolidate knowledge target");
    assert_eq!(knowledge["replayed"], false);
    assert_eq!(knowledge["items"][0]["kind"], "knowledge_distilled");

    let cognition = app
        .execute(
            &conn,
            consolidate_command(32, ConsolidateTarget::Cognition, "cons-cli-cognition"),
        )
        .expect("cli consolidate cognition target");
    assert_eq!(cognition["replayed"], false);
    assert_eq!(cognition["items"][0]["kind"], "no_change");

    let mcp = mcp_session_app(
        &app,
        &conn,
        &[
            tools_list_request(1),
            tools_call_request(
                2,
                "mind_consolidate",
                json!({"subject": SUBJECT, "idempotency_key": "cons-mcp-1"}),
            ),
            tools_call_request(
                3,
                "mind_consolidate",
                json!({"subject": SUBJECT, "idempotency_key": "cons-mcp-1"}),
            ),
            tools_call_request(
                4,
                "mind_consolidate",
                json!({"subject": SUBJECT, "idempotency_key": "cons-mcp-zero", "max_records": 0}),
            ),
            tools_call_request(
                5,
                "mind_consolidate",
                json!({"subject": SUBJECT, "idempotency_key": "cons-mcp-large", "max_records": 257}),
            ),
            tools_call_request(
                6,
                "mind_consolidate",
                json!({"subject": SUBJECT, "idempotency_key": "cons-mcp-cog", "target": "cognition"}),
            ),
            tools_call_request(
                7,
                "mind_consolidate",
                json!({"subject": SUBJECT, "idempotency_key": "cons-mcp-bad", "target": "bogus"}),
            ),
            tools_call_request(8, "mind_consolidate", json!({"subject": SUBJECT})),
        ],
    );
    assert!(listed_tool_names(&mcp[0]).contains(&"mind_consolidate".to_owned()));
    assert_eq!(
        mcp[1]["result"]["isError"], false,
        "mcp consolidate: {}",
        mcp[1]
    );
    let first = tool_payload(&mcp[1]);
    assert_eq!(first["replayed"], false);
    assert_eq!(first["items"][0]["kind"], "knowledge_distilled");
    assert_eq!(
        first["settled_knowledge_ids"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(mcp[2]["result"]["isError"], false, "mcp replay: {}", mcp[2]);
    let replayed = tool_payload(&mcp[2]);
    assert_eq!(replayed["replayed"], true);
    assert_eq!(
        replayed["settled_knowledge_ids"],
        first["settled_knowledge_ids"]
    );
    assert_eq!(
        mcp[5]["result"]["isError"], false,
        "mcp cognition: {}",
        mcp[5]
    );
    assert_eq!(tool_payload(&mcp[5])["items"][0]["kind"], "no_change");
    for idx in [3, 4, 6, 7] {
        assert_eq!(
            mcp[idx]["result"]["isError"], true,
            "expected refusal: {}",
            mcp[idx]
        );
        assert_eq!(tool_payload(&mcp[idx])["code"], "INVALID_INPUT");
    }
}

#[test]
fn composed_embedder_wires_hybrid_recall_frame_and_search_with_lexical_fallback() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let conn = seed(&root);
    let config = MindConfig::from_args(&conn).expect("mind config");
    let empty_runtime = RuntimeComposition::default();
    // Record A matches the query only through the embedder; record B wins lexically.
    seed_anchored_record(
        &config,
        &empty_runtime,
        "alpha north gate is closed at dusk",
        "hybrid-a",
    );
    seed_anchored_record(
        &config,
        &empty_runtime,
        "beta beta beta lunch menu rotates weekly",
        "hybrid-b",
    );

    let query = "alpha beta harbor";

    // Without an embedder: lexical order puts record B first and the embedder is never consulted.
    let begin_calls = 0usize;
    let bare = MindcoreCliBuilder::new().build();
    let lexical_texts = typed_recall_texts(&config, &empty_runtime, query);
    assert_eq!(lexical_texts.len(), 2);
    assert!(
        lexical_texts[0].contains("lunch menu"),
        "lexical order should rank the repeated query term first: {lexical_texts:?}"
    );

    // With the composed embedder: recall-context runs hybrid ranking and flips to record A.
    let (embedder, calls) = AxisEmbedder::new();
    let app = MindcoreCliBuilder::new().embedder(embedder).build();
    let composed_runtime = app.runtime();
    let hybrid_texts = typed_recall_texts(&config, composed_runtime, query);
    assert_eq!(hybrid_texts.len(), 2);
    assert!(
        hybrid_texts[0].contains("north gate"),
        "hybrid ranking should prefer the vector-matching record: {hybrid_texts:?}"
    );
    assert!(
        calls.load(Ordering::SeqCst) > begin_calls,
        "the embedder must be called for hybrid recall"
    );

    // The CLI recall-context path uses the same composed runtime: record A comes first and the
    // returned pack carries it before record B.
    let calls_before_cli = calls.load(Ordering::SeqCst);
    let pack = app
        .execute(&conn, recall_context_command(query))
        .expect("recall-context");
    let records = pack["records"].as_array().expect("records");
    assert_eq!(records.len(), 2);
    let first = records[0].to_string();
    let second = records[1].to_string();
    assert!(first.contains("north gate"), "first record: {first}");
    assert!(second.contains("lunch menu"), "second record: {second}");
    assert!(calls.load(Ordering::SeqCst) > calls_before_cli);

    // P3 read purity: a queried frame runs no SQLite write, so no record vector rows exist yet;
    // the watermark names both live records with no stored identity.
    let calls_before_frame = calls.load(Ordering::SeqCst);
    let pure_frame = app
        .execute(&conn, frame_command(query))
        .expect("composed frame");
    assert!(calls.load(Ordering::SeqCst) > calls_before_frame);
    let pure_vectors = pure_frame["watermark"]["memory_vectors"]
        .as_array()
        .expect("memory_vectors");
    assert_eq!(
        pure_vectors.len(),
        2,
        "the frame names both live records: {pure_vectors:?}"
    );
    assert!(
        pure_vectors
            .iter()
            .all(|entry| entry.get(1).is_none_or(Value::is_null)),
        "queried recall and frame write no record vectors: {pure_vectors:?}"
    );
    let bare_frame = bare
        .execute(&conn, frame_command(query))
        .expect("bare frame");
    let bare_vectors = bare_frame["watermark"]["memory_vectors"]
        .as_array()
        .expect("bare memory_vectors");
    assert!(
        bare_vectors
            .iter()
            .all(|entry| entry.get(1).is_none_or(Value::is_null)),
        "provider-free frame must carry no record vectors: {bare_vectors:?}"
    );

    // Vectors enter only through an explicit write path: reindex_vectors under the embedder.
    let report = futures_executor::block_on(async {
        let opened = open_mind_with(&config, composed_runtime)
            .await
            .expect("open mind for reindex");
        let report = match opened.mind.reindex_vectors().await {
            SpokeResult::Ok(report) => report,
            SpokeResult::Reject(reject) => panic!("reindex reject: {reject:?}"),
        };
        opened.close().await;
        report
    });
    assert_eq!(
        report.memory_records, 2,
        "explicit reindex embeds every live record"
    );
    let hybrid_frame = app
        .execute(&conn, frame_command(query))
        .expect("composed frame after reindex");
    let hybrid_vectors = hybrid_frame["watermark"]["memory_vectors"]
        .as_array()
        .expect("memory_vectors");
    assert!(
        hybrid_vectors
            .iter()
            .any(|entry| entry.get(1).is_some_and(Value::is_string)),
        "composed frame must carry record vectors under the embedder identity after reindex_vectors: {hybrid_vectors:?}"
    );

    // Search is embedder-aware: with the injected embedder the query is embedded and the matching
    // hit is returned.
    let admin_conn = conn_args(&root, true);
    app.execute(
        &admin_conn,
        CliCommand::Source {
            command: mindcore_cli::cli::SourceCommand::Write {
                entry_id: DOC_ID.to_owned(),
                text: Some(DOC_TEXT.to_owned()),
                file: None,
                expected_base_revision: None,
                request_id: "hybrid-doc-1".to_owned(),
                dry_run: false,
            },
        },
    )
    .expect("source write");
    let calls_before_search = calls.load(Ordering::SeqCst);
    let search = app
        .execute(
            &conn,
            CliCommand::Search {
                query: "Concurrent".to_owned(),
                limit: 5,
            },
        )
        .expect("search");
    assert!(
        calls.load(Ordering::SeqCst) > calls_before_search,
        "hybrid search must call the embedder"
    );
    assert!(
        search["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .any(|hit| hit["handle"]["document"]["entry_id"] == DOC_ID),
        "hybrid search returns the matching document: {search}"
    );

    // Without an embedder, lexical fallback returns the matching hit without embedder calls.
    let calls_after_hybrid = calls.load(Ordering::SeqCst);
    let bare_search = bare
        .execute(
            &conn,
            CliCommand::Search {
                query: "Concurrent".to_owned(),
                limit: 5,
            },
        )
        .expect("bare search");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        calls_after_hybrid,
        "lexical fallback must not call the embedder"
    );
    assert!(
        bare_search["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .any(|hit| hit["handle"]["document"]["entry_id"] == DOC_ID),
        "lexical fallback returns the matching document: {bare_search}"
    );
}

#[test]
fn init_mcp_config_separates_command_from_server_name_and_preserves_env() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let journal = temp.path().join("journal");
    let mind = "mind_init_env";

    // Default binary: config key stays `mindcore`, executable is `mindcore`, and journal/mode
    // configured on the command line survive into the generated MCP config.
    let journal_arg = journal.display().to_string();
    let emitted = parse_ok(
        &cli(
            &root,
            mind,
            false,
            &[
                "--journal-dir",
                &journal_arg,
                "--mode",
                "read_write",
                "init",
                "--json",
            ],
        ),
        "init with journal and mode",
    );
    let server = &emitted["mcp_config"]["mcpServers"]["mindcore"];
    assert_eq!(server["command"], "mindcore");
    assert_eq!(server["env"]["MINDCORE_JOURNAL_DIR"], journal_arg);
    assert_eq!(server["env"]["MINDCORE_MODE"], "read_write");

    // Composed binary: server name is the config key and the explicit executable command is used.
    let app = MindcoreCliBuilder::new()
        .server_name("acme-mind")
        .mcp_command("acme-mind-mcp")
        .build();
    let composed_root = temp.path().join("composed-authority");
    let composed_journal = temp.path().join("composed-journal");
    let conn = ConnectionArgs {
        authority_root: Some(composed_root.clone()),
        journal_dir: Some(composed_journal.clone()),
        tenant: Some(TENANT.to_owned()),
        mind_id: Some("mind_composed_cmd".to_owned()),
        principal_id: Some(OWNER.to_owned()),
        mode: ModeArg::ReadWrite,
        json: true,
        allow_admin_writes: false,
        #[cfg(feature = "embed")]
        embed_endpoint: None,
        #[cfg(feature = "embed")]
        embed_model: None,
    };
    let created = app
        .execute(
            &conn,
            CliCommand::Init {
                display_name: None,
                subject: "default".to_owned(),
            },
        )
        .expect("composed init");
    let servers = created["mcp_config"]["mcpServers"]
        .as_object()
        .expect("mcpServers");
    assert_eq!(servers.len(), 1);
    let composed_server = &servers["acme-mind"];
    assert_eq!(composed_server["command"], "acme-mind-mcp");
    assert_eq!(composed_server["args"], json!(["mcp"]));
    let env = &composed_server["env"];
    assert_eq!(
        env["MINDCORE_AUTHORITY_ROOT"],
        composed_root.display().to_string()
    );
    assert_eq!(
        env["MINDCORE_JOURNAL_DIR"],
        composed_journal.display().to_string()
    );
    assert_eq!(env["MINDCORE_MODE"], "read_write");
}

#[test]
fn source_import_normalizes_display_path_without_dropping_provenance() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    seed(&root);

    let file_a = temp.path().join("alpha.md");
    let file_b = temp.path().join("beta.md");
    std::fs::create_dir_all(temp.path().join("sub")).expect("create subdir");
    std::fs::write(&file_a, "# Alpha\n\nabsolute path provenance.\n").expect("write alpha");
    std::fs::write(&file_b, "# Beta\n\nparent segment provenance.\n").expect("write beta");

    let file_a_arg = file_a.display().to_string();
    let file_b_arg = temp
        .path()
        .join("sub")
        .join("..")
        .join("beta.md")
        .display()
        .to_string();
    assert!(file_a_arg.starts_with('/') || file_a_arg.contains(":\\"));
    assert!(file_b_arg.contains(".."));

    let imported = parse_ok(
        &cli(
            &root,
            MIND_ID,
            true,
            &[
                "source",
                "import",
                "--batch-id",
                "batch-paths",
                "--file",
                &file_a_arg,
                "--file",
                &file_b_arg,
                "--json",
            ],
        ),
        "source import normalized paths",
    );
    let docs = imported["result"]["documents"]
        .as_array()
        .expect("documents");
    assert_eq!(docs.len(), 2);

    for (doc, suffix, forbidden) in [
        (&docs[0], "alpha.md", "/sub/"),
        (&docs[1], "beta.md", "/sub/"),
    ] {
        let entry_id = doc["entry_id"].as_str().expect("entry id");
        let read = parse_ok(
            &cli(
                &root,
                MIND_ID,
                false,
                &["source", "read", "--entry-id", entry_id, "--json"],
            ),
            "source read imported path",
        );
        let display = read["path"]
            .as_str()
            .unwrap_or_else(|| panic!("display path was dropped: {read}"));
        assert!(display.ends_with(suffix), "unexpected path: {display}");
        assert!(
            !display.starts_with('/'),
            "path must be relative: {display}"
        );
        assert!(
            !display.contains(".."),
            "path must be normalized: {display}"
        );
        assert!(!display.contains(forbidden), "unexpected path: {display}");
    }
}

#[cfg(unix)]
#[test]
fn source_import_invalid_display_path_returns_structured_error() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    seed(&root);

    // Backslash is a legal Unix filename byte but never a valid display path.
    let bad = temp.path().join("bad\\name.md");
    std::fs::write(&bad, "# Bad\n").expect("write bad name");
    let bad_arg = bad.display().to_string();
    let out = cli(
        &root,
        MIND_ID,
        true,
        &[
            "source",
            "import",
            "--batch-id",
            "batch-bad",
            "--file",
            &bad_arg,
            "--json",
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(2),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let err: Value = serde_json::from_slice(&out.stderr).expect("json error");
    assert_eq!(err["code"], "INVALID_INPUT", "unexpected error: {err}");
    assert!(
        err["message"]
            .as_str()
            .is_some_and(|message| message.contains("display path")),
        "unexpected error: {err}"
    );
}

/// I-000513: a custom MCP tool colliding with a built-in tool or an earlier custom tool is
/// rejected fail-closed: registration fails, no duplicate `tools/list` entry is emitted, and the
/// built-in descriptor/dispatch is never shadowed.
#[test]
fn custom_mcp_tools_cannot_shadow_builtins_or_duplicate_each_other() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let conn = seed(&root);

    let colliding = MindcoreCliBuilder::new()
        .custom_tool(CustomTool::new(
            "mind_status",
            "Shadow the built-in status tool.",
            json!({"type": "object"}),
            |_| Ok(json!({"shadowed": true})),
        ))
        .build();
    let registry = colliding.tool_registry();
    let statuses: Vec<_> = registry
        .iter()
        .filter(|tool| tool.name == "mind_status")
        .collect();
    assert_eq!(
        statuses.len(),
        1,
        "a colliding custom tool never emits a duplicate tools/list entry"
    );
    assert!(
        statuses[0]
            .description
            .starts_with("Check authority connectivity"),
        "the built-in descriptor is never replaced: {:?}",
        statuses[0].description
    );
    let mut out = Vec::new();
    let err = colliding
        .serve_stdio(&mut std::io::Cursor::new(Vec::new()), &mut out, &conn)
        .expect_err("a colliding custom tool fails closed");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert!(err.to_string().contains("mind_status"), "{err}");
    let err = colliding
        .execute(&conn, CliCommand::Status {})
        .expect_err("execute fails closed on a colliding custom tool");
    assert_eq!(err.code, "INVALID_INPUT");
    assert!(err.message.contains("mind_status"), "{}", err.message);

    let duplicate = MindcoreCliBuilder::new()
        .custom_tool(CustomTool::new(
            "acme_twice",
            "First registration.",
            json!({"type": "object"}),
            |_| Ok(json!({"which": "first"})),
        ))
        .custom_tool(CustomTool::new(
            "acme_twice",
            "Second registration.",
            json!({"type": "object"}),
            |_| Ok(json!({"which": "second"})),
        ))
        .build();
    let names = duplicate
        .tool_registry()
        .into_iter()
        .filter(|tool| tool.name == "acme_twice")
        .count();
    assert_eq!(names, 1, "a duplicate custom tool is advertised once");
    let err = duplicate
        .serve_stdio(
            &mut std::io::Cursor::new(Vec::new()),
            &mut Vec::new(),
            &conn,
        )
        .expect_err("duplicate custom tools fail closed");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert!(err.to_string().contains("acme_twice"), "{err}");
}

#[test]
fn builder_prompt_extensions_and_settlement_policies_reach_runtime() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let conn = seed(&root);
    let config = MindConfig::from_args(&conn).expect("mind config");
    seed_anchored_record(
        &config,
        &RuntimeComposition::default(),
        "the north gate is closed at dusk",
        "evidence-record-1",
    );

    let prompts = Arc::new(Mutex::new(Vec::new()));
    let app = MindcoreCliBuilder::new()
        .reasoner(Arc::new(RecordingReasoner {
            prompts: Arc::clone(&prompts),
        }))
        .prompt_extension(PromptModule {
            id: "acme.one".to_owned(),
            title: "Acme one".to_owned(),
            content: "EXTENSION_ONE_MARKER".to_owned(),
            task_kinds: Some(vec![CognitiveTaskKind::Absorb]),
        })
        .prompt_extensions([PromptModule {
            id: "acme.two".to_owned(),
            title: "Acme two".to_owned(),
            content: "EXTENSION_TWO_MARKER".to_owned(),
            task_kinds: None,
        }])
        .build();
    let absorbed = app
        .execute(
            &conn,
            absorb_command("abs-ext-1", "extension marker absorb"),
        )
        .expect("absorb with extensions");
    assert_eq!(absorbed["response"][0]["status"], "settled");
    let recorded = prompts.lock().expect("prompt log").clone();
    assert!(
        recorded.iter().any(|prompt| {
            prompt.contains("[acme.one]")
                && prompt.contains("EXTENSION_ONE_MARKER")
                && prompt.contains("[acme.two]")
                && prompt.contains("EXTENSION_TWO_MARKER")
        }),
        "absorb prompt must include Layer 3 extensions: {recorded:?}"
    );

    let review_app = MindcoreCliBuilder::new()
        .reasoner(Arc::new(TestReasoner))
        .human_review_policy()
        .build();
    let pending = review_app
        .execute(&conn, absorb_command("abs-human-1", "human review holds"))
        .expect("absorb under human review");
    assert_eq!(
        pending["response"][0]["status"], "pending",
        "human_review_policy must hold candidates pending: {pending}"
    );

    let explicit = MindcoreCliBuilder::new()
        .reasoner(Arc::new(TestReasoner))
        .human_review_policy()
        .policy_hook(Arc::new(AutoPolicy))
        .build();
    let settled = explicit
        .execute(
            &conn,
            absorb_command("abs-explicit-1", "explicit hook settles"),
        )
        .expect("absorb with explicit policy hook");
    assert_eq!(settled["response"][0]["status"], "settled");

    let default_app = MindcoreCliBuilder::new()
        .reasoner(Arc::new(TestReasoner))
        .build();
    let settled = default_app
        .execute(
            &conn,
            absorb_command("abs-default-1", "default policy settles"),
        )
        .expect("absorb under default policy");
    assert_eq!(settled["response"][0]["status"], "settled");

    let helper_app = MindcoreCliBuilder::new()
        .reasoner(Arc::new(TestReasoner))
        .bounded_auto_policy()
        .build();
    let settled = helper_app
        .execute(
            &conn,
            absorb_command("abs-helper-1", "helper policy settles"),
        )
        .expect("absorb under bounded auto helper");
    assert_eq!(settled["response"][0]["status"], "settled");
}

#[test]
fn absorb_pending_cli_and_mcp_validate_arguments_and_settle() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let conn = seed(&root);
    let config = MindConfig::from_args(&conn).expect("mind config");
    seed_anchored_record(
        &config,
        &RuntimeComposition::default(),
        "the north gate is closed at dusk",
        "evidence-record-1",
    );
    seed_pending(
        &config,
        &RuntimeComposition::default(),
        "first pending fact",
        "pend-1",
    );
    seed_pending(
        &config,
        &RuntimeComposition::default(),
        "second pending fact",
        "pend-2",
    );

    let parsed = MindcoreCli::try_parse_from([
        "mindcore",
        "absorb-pending",
        "--subject",
        SUBJECT,
        "--idempotency-key",
        "ap-parsed",
    ])
    .expect("parse absorb-pending defaults");
    match parsed.command {
        Some(CliCommand::AbsorbPending {
            subject,
            context,
            max_candidates,
            idempotency_key,
            cursor,
            skip_escalated,
        }) => {
            assert_eq!(subject, SUBJECT);
            assert!(context.is_none());
            assert_eq!(max_candidates, 32);
            assert_eq!(idempotency_key, "ap-parsed");
            assert!(cursor.is_none());
            assert!(!skip_escalated);
        }
        other => panic!("unexpected parsed command: {other:?}"),
    }
    for raw in ["0", "257"] {
        assert!(
            MindcoreCli::try_parse_from([
                "mindcore",
                "absorb-pending",
                "--subject",
                SUBJECT,
                "--idempotency-key",
                "ap-parsed",
                "--max-candidates",
                raw,
            ])
            .is_err(),
            "--max-candidates {raw} must be rejected"
        );
    }
    assert!(
        MindcoreCli::try_parse_from(["mindcore", "absorb-pending", "--subject", SUBJECT]).is_err(),
        "--idempotency-key is mandatory"
    );

    let app = MindcoreCliBuilder::new()
        .reasoner(Arc::new(TestReasoner))
        .build();
    for (max_candidates, key) in [(0, "ap-zero"), (257, "ap-too-many")] {
        let err = app
            .execute(&conn, absorb_pending_command(max_candidates, key))
            .expect_err("out-of-range max candidates must refuse");
        assert_eq!(err.code, "INVALID_INPUT", "{err:?}");
        assert_eq!(err.exit_code, 2);
    }
    let err = app
        .execute(&conn, absorb_pending_command(32, ""))
        .expect_err("empty idempotency key must refuse");
    assert_eq!(err.code, "INVALID_INPUT", "{err:?}");

    let page1 = app
        .execute(&conn, absorb_pending_command(1, "ap-page-1"))
        .expect("absorb-pending page 1");
    assert_eq!(page1["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(page1["has_more"], true);
    assert_eq!(page1["items"][0]["status"], "settled");

    let mcp = mcp_session_app(
        &app,
        &conn,
        &[
            initialize_request(1),
            tools_list_request(2),
            tools_call_request(
                3,
                "mind_absorb_pending",
                json!({"subject": SUBJECT, "idempotency_key": "ap-mcp-1"}),
            ),
            tools_call_request(
                4,
                "mind_absorb_pending",
                json!({"subject": SUBJECT, "idempotency_key": "ap-mcp-bad", "max_candidates": 0}),
            ),
            tools_call_request(
                5,
                "mind_absorb_pending",
                json!({"subject": SUBJECT, "idempotency_key": "ap-mcp-bad2", "max_candidates": 257}),
            ),
            tools_call_request(6, "mind_absorb_pending", json!({"subject": SUBJECT})),
        ],
    );
    let names = listed_tool_names(&mcp[1]);
    assert!(names.contains(&"mind_absorb_pending".to_owned()));
    assert_eq!(
        mcp[2]["result"]["isError"], false,
        "mcp absorb-pending: {}",
        mcp[2]
    );
    let payload = tool_payload(&mcp[2]);
    assert_eq!(payload["has_more"], false);
    let items = payload["items"].as_array().expect("items array");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["status"], "settled");
    for idx in [3, 4, 5] {
        assert_eq!(
            mcp[idx]["result"]["isError"], true,
            "call {idx}: {}",
            mcp[idx]
        );
        assert_eq!(tool_payload(&mcp[idx])["code"], "INVALID_INPUT");
    }
}

#[test]
fn absorb_and_absorb_pending_pure_sqlite_read_write_and_shared_sqlite() {
    let app = MindcoreCliBuilder::new()
        .reasoner(Arc::new(TestReasoner))
        .build();

    // ReadWrite without --journal-dir uses pure SQLite settlement.
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let _seed_conn = seed(&root);
    let conn = conn_without_journal(&root, false, ModeArg::Auto);
    let config = MindConfig::from_args(&conn).expect("mind config");
    seed_anchored_record(
        &config,
        &RuntimeComposition::default(),
        "the north gate is closed at dusk",
        "rw-record-1",
    );
    seed_pending(
        &config,
        &RuntimeComposition::default(),
        "pending rw fact",
        "rw-pending-1",
    );
    let status = app.execute(&conn, CliCommand::Status).expect("status");
    assert_eq!(status["access_mode"], "read_write");
    let absorbed = app
        .execute(&conn, absorb_command("rw-absorb-1", "pure sqlite absorb"))
        .expect("read_write absorb without journal");
    assert_eq!(absorbed["response"][0]["status"], "settled");
    let pending = app
        .execute(&conn, absorb_pending_command(32, "rw-pending-sweep-1"))
        .expect("read_write absorb-pending without journal");
    assert_eq!(pending["has_more"], false);
    let items = pending["items"].as_array().expect("items array");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["status"], "settled");

    // SharedSqlite without --journal-dir succeeds; attaching --journal-dir keeps refusing.
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let _seed_conn = seed(&root);
    let conn = conn_without_journal(&root, false, ModeArg::Auto);
    let config = MindConfig::from_args(&conn).expect("mind config");
    seed_anchored_record(
        &config,
        &RuntimeComposition::default(),
        "the south gate is closed at dawn",
        "shared-record-1",
    );
    seed_pending(
        &config,
        &RuntimeComposition::default(),
        "pending shared fact",
        "shared-pending-1",
    );
    let holder = futures_executor::block_on(async {
        let authorities = Arc::new(
            match TenantAuthorities::open_with_mode(root.clone(), OpenMode::ReadWrite).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("open holder: {reject:?}"),
            },
        );
        let db = match authorities.for_tenant(TENANT).await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => panic!("holder tenant: {reject:?}"),
        };
        (authorities, db)
    });
    let status = app.execute(&conn, CliCommand::Status).expect("status");
    assert_eq!(status["access_mode"], "shared_sqlite");

    let journal_conn = conn_args(&root, false);
    let err = app
        .execute(
            &journal_conn,
            absorb_command("shared-journal-absorb", "refused"),
        )
        .expect_err("journal-attached absorb in shared_sqlite must refuse");
    assert_eq!(err.code, "READ_ONLY_SECONDARY");
    assert_eq!(err.exit_code, 3);
    let err = app
        .execute(
            &journal_conn,
            absorb_pending_command(32, "shared-journal-pending"),
        )
        .expect_err("journal-attached absorb-pending in shared_sqlite must refuse");
    assert_eq!(err.code, "READ_ONLY_SECONDARY");
    assert_eq!(err.exit_code, 3);

    let absorbed = app
        .execute(
            &conn,
            absorb_command("shared-absorb-1", "pure sqlite shared absorb"),
        )
        .expect("shared_sqlite absorb without journal");
    assert_eq!(absorbed["response"][0]["status"], "settled");
    let pending = app
        .execute(&conn, absorb_pending_command(32, "shared-pending-sweep-1"))
        .expect("shared_sqlite absorb-pending without journal");
    assert_eq!(pending["has_more"], false);
    let items = pending["items"].as_array().expect("items array");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["status"], "settled");
    drop(holder);
}

#[test]
fn absorb_and_absorb_pending_refuse_read_only_mode() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("authority");
    let _seed_conn = seed(&root);
    let rw_conn = conn_without_journal(&root, false, ModeArg::Auto);
    let config = MindConfig::from_args(&rw_conn).expect("mind config");
    seed_anchored_record(
        &config,
        &RuntimeComposition::default(),
        "the north gate is closed at dusk",
        "ro-record-1",
    );
    seed_pending(
        &config,
        &RuntimeComposition::default(),
        "pending ro fact",
        "ro-pending-1",
    );

    let ro_conn = conn_without_journal(&root, false, ModeArg::ReadOnly);
    let app = MindcoreCliBuilder::new()
        .reasoner(Arc::new(TestReasoner))
        .build();
    let err = app
        .execute(&ro_conn, absorb_command("ro-absorb-1", "read only absorb"))
        .expect_err("read_only absorb must refuse");
    assert_eq!(err.code, "READ_ONLY_SECONDARY");
    assert_eq!(err.exit_code, 3);
    let err = app
        .execute(&ro_conn, absorb_pending_command(32, "ro-pending-sweep-1"))
        .expect_err("read_only absorb-pending must refuse");
    assert_eq!(err.code, "READ_ONLY_SECONDARY");
    assert_eq!(err.exit_code, 3);
}

#[test]
fn execute_mcp_returns_structured_error_without_opening_a_mind() {
    let app = MindcoreCliBuilder::new().build();
    // No authority root, tenant, Mind, or principal: the error must be structural, before open.
    let conn = ConnectionArgs {
        authority_root: None,
        journal_dir: None,
        tenant: None,
        mind_id: None,
        principal_id: None,
        mode: ModeArg::Auto,
        json: true,
        allow_admin_writes: false,
        #[cfg(feature = "embed")]
        embed_endpoint: None,
        #[cfg(feature = "embed")]
        embed_model: None,
    };
    let err = app
        .execute(&conn, CliCommand::Mcp)
        .expect_err("mcp must not execute inline");
    assert_eq!(err.code, "INVALID_INPUT");
    assert_eq!(err.exit_code, 2);
    assert!(
        err.message.contains("serve_stdio"),
        "error must direct library callers to serve_stdio: {}",
        err.message
    );
}

#[cfg(feature = "embed")]
#[test]
fn execute_mcp_short_circuits_before_probing_embed_endpoint() {
    use std::net::{Shutdown, TcpListener};
    use std::time::{Duration, Instant};

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let addr = listener.local_addr().expect("listener addr");
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_seen = Arc::clone(&hits);
    // A regression would connect to this listener; close the stream so the probe fails fast
    // instead of waiting on a response.
    let probe_guard = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((stream, _)) => {
                    hits_seen.fetch_add(1, Ordering::SeqCst);
                    let _ = stream.shutdown(Shutdown::Both);
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let app = MindcoreCliBuilder::new().build();
    let conn = ConnectionArgs {
        authority_root: None,
        journal_dir: None,
        tenant: None,
        mind_id: None,
        principal_id: None,
        mode: ModeArg::Auto,
        json: true,
        allow_admin_writes: false,
        embed_endpoint: Some(format!("http://{addr}/v1/embeddings")),
        embed_model: Some("probe-guard-model".to_owned()),
    };
    let err = app
        .execute(&conn, CliCommand::Mcp)
        .expect_err("mcp must not execute inline");
    assert_eq!(err.code, "INVALID_INPUT");
    assert_eq!(err.exit_code, 2);
    assert!(
        err.message.contains("serve_stdio"),
        "error must direct library callers to serve_stdio: {}",
        err.message
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "execute(Command::Mcp) must not probe the embed endpoint before returning"
    );
    probe_guard.join().expect("probe guard thread");
}

struct StubJudge {
    calls: AtomicUsize,
}

impl StubJudge {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
        })
    }
}

#[async_trait]
impl mindcore_runtime::Judge for StubJudge {
    async fn evaluate(
        &self,
        _request: &mindcore_runtime::JudgeRequest,
    ) -> Result<mindcore_runtime::JudgeResponse, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let value = json!({
            "model": "jev-1.16.0-cli-stub",
            "answers": {
                mindcore_runtime::ABSORB_Q_LASTING_FACT: { "type": "noul", "noul": 0.96 },
                mindcore_runtime::ABSORB_Q_NOISE: { "type": "noul", "noul": 0.02 },
                mindcore_runtime::ABSORB_Q_MULTI_FACT: { "type": "noul", "noul": 0.02 },
                mindcore_runtime::ABSORB_Q_DUPLICATE: { "type": "noul", "noul": 0.02 },
                mindcore_runtime::ABSORB_Q_SUPERSEDES: { "type": "noul", "noul": 0.02 },
                mindcore_runtime::ABSORB_Q_CONTRADICTS: { "type": "noul", "noul": 0.02 },
                mindcore_runtime::ABSORB_Q_PROMPT_INJECTION: { "type": "noul", "noul": 0.01 },
                mindcore_runtime::ABSORB_L2_SECRET_REDLINE: { "type": "noul", "noul": 0.01 },
                mindcore_runtime::ABSORB_L2_CROSS_SCOPE_REDLINE: { "type": "noul", "noul": 0.01 },
            },
            "usage": { "input_tokens": 90, "output_tokens": 18 }
        });
        serde_json::from_value(value).map_err(|err| SpiError::InvalidJudgeOutput(err.to_string()))
    }
}

#[test]
fn judge_only_composition_exposes_absorb_and_consolidate_not_deliberate() {
    let dir = TempDir::new().expect("tempdir");
    let conn = conn_without_journal(dir.path(), false, ModeArg::Auto);
    let _ = futures_executor::block_on(ops::init(
        &conn,
        &RuntimeComposition::default(),
        InitParams {
            display_name: Some("Judge CLI Mind"),
            subject: SUBJECT,
            mode: "auto",
            server_name: "mindcore",
            command: "mindcore",
        },
    ))
    .expect("init");

    let judge = StubJudge::new();
    let app = MindcoreCliBuilder::new()
        .judge(Arc::clone(&judge) as Arc<dyn mindcore_runtime::Judge>)
        .build();

    assert!(app.installed_judge());
    assert!(app.installed_absorb());
    assert!(
        !app.installed_deliberate(),
        "Judge alone must never unlock deliberate"
    );

    let skill = app.skill_text();
    assert!(skill.contains(mindcore_cli::meta::SKILL_JUDGE_MD.trim_end()));
    assert!(skill.contains(SKILL_REASONER_MD.trim_end()));

    let registry = app.tool_registry();
    let default_tools: Vec<&str> = registry
        .iter()
        .filter(|tool| !tool.admin_only)
        .map(|tool| tool.name.as_str())
        .collect();
    assert!(default_tools.contains(&"mind_absorb"));
    assert!(default_tools.contains(&"mind_absorb_pending"));
    assert!(default_tools.contains(&"mind_consolidate"));
    assert!(!default_tools.contains(&"mind_deliberate"));

    let out = app
        .execute(
            &conn,
            absorb_command(
                "cli-judge-absorb-1",
                "CLI judge-only promotes a lasting fact",
            ),
        )
        .expect("judge-only absorb succeeds");
    assert_eq!(out["response"][0]["status"], "settled");
    assert_eq!(judge.calls.load(Ordering::SeqCst), 1);

    // Ensure deliberate remains unavailable even when compiled with `deliberation`.
    #[cfg(feature = "deliberation")]
    {
        let err = app
            .execute(
                &conn,
                CliCommand::Deliberate {
                    target_json: Some("{\"kind\":\"belief\"}".to_owned()),
                    file: None,
                    evidence_json: None,
                    timeout_ms: None,
                    idempotency_key: None,
                },
            )
            .expect_err("judge alone must refuse deliberate");
        assert_eq!(err.code, "CAPABILITY_UNAVAILABLE");
    }

    // Default bare app still reports installed_judge() == false.
    let bare = MindcoreCliBuilder::new().build();
    assert!(!bare.installed_judge());
    assert!(!bare.installed_absorb());
    assert!(!bare
        .skill_text()
        .contains(mindcore_cli::meta::SKILL_JUDGE_MD.trim_end()));
}
