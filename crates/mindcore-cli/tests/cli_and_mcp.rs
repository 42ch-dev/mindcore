use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use async_trait::async_trait;
use clap::{CommandFactory, Parser};
use mindcore_base::boundary::CallerId;
use mindcore_cli::cli::Cli;
use mindcore_cli::mcp;
use mindcore_cli::meta::{
    ADMIN_MCP_TOOLS, ALL_ENV_VARS, CAPABILITY_GATED_SUBCOMMANDS, DEFAULT_MCP_TOOLS,
    ENV_EMBED_ENDPOINT, ENV_EMBED_MODEL, SKILL_DELIBERATION_MD, SKILL_EMBED_MD, SKILL_MD,
    SKILL_REASONER_MD,
};
use mindcore_cli::MindcoreCliBuilder;
use mindcore_runtime::ingest::SourceDocument;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    activation, journal_dir, AccessMode, Capture, Embedder, EmbeddingIdentity, HostServices,
    KnowledgeEntry, MemoryCandidatesReviewDecision, MemoryRecordsGetRequest,
    MemorySubjectsEnsureRequest, Mind, MindStore, OpenMode, Principal, Reasoner, SpiError,
    SpokeResult, StructuredReasonRequest, TenantAuthorities, TenantRepos,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const TENANT: &str = "acme";
const OWNER: &str = "agent_pm";
const SUBJECT: &str = "subj_project";
const DOC_ID: &str = "spec.policy";
const DOC_BYTES: &str = "# Policy\n\nConcurrent WAL reads stay lock-free.\n";

fn bin() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_mindcore"));
    cmd.env_remove(ENV_EMBED_ENDPOINT);
    cmd.env_remove(ENV_EMBED_MODEL);
    cmd
}

/// Minimal injected embedder for advertisement gating assertions (never called).
struct NoopEmbedder;

#[async_trait]
impl Embedder for NoopEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        None
    }

    async fn embed_batch(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        Ok(Vec::new())
    }
}

/// Minimal injected reasoner for advertisement gating assertions (never called).
struct NoopReasoner;

#[async_trait]
impl Reasoner for NoopReasoner {
    async fn reason_structured(
        &self,
        _request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        Err(SpiError::ReasonerUnavailable)
    }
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
        // Capability-gated subcommands are not advertised by the default binary; the composed
        // tests assert their conditional advertisement instead.
        if CAPABILITY_GATED_SUBCOMMANDS.contains(&sub.as_str()) {
            continue;
        }
        // Parent group names (e.g. `knowledge`, `source`) are covered by their leaf bullets
        // (`- `knowledge list``, `- `source read``); every leaf must have its own exact bullet.
        let is_group = subcommands.iter().any(|other| {
            other.len() > sub.len() && other.starts_with(sub) && other.as_bytes()[sub.len()] == b' '
        });
        if is_group {
            continue;
        }
        let bullet = format!("- `{sub}`");
        assert!(
            skill
                .lines()
                .any(|line| line.trim_start().starts_with(&bullet)
                    && matches!(
                        line.trim_start().as_bytes().get(bullet.len()),
                        None | Some(b' ') | Some(b'\t')
                    )),
            "SKILL.md is missing bullet documentation entry '{bullet}' for CLI subcommand '{sub}'"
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
    assert!(skill.contains(ENV_EMBED_ENDPOINT));
    assert!(skill.contains(ENV_EMBED_MODEL));
    let embed_envs = [ENV_EMBED_ENDPOINT, ENV_EMBED_MODEL];
    if cfg!(feature = "embed") {
        for env in embed_envs {
            assert!(
                ALL_ENV_VARS.contains(&env),
                "embed build ALL_ENV_VARS missing '{env}'"
            );
            assert!(
                clap_envs.contains(env),
                "embed build clap args missing env '{env}'"
            );
        }
    } else {
        for env in embed_envs {
            assert!(
                !ALL_ENV_VARS.contains(&env),
                "default ALL_ENV_VARS must not include '{env}'"
            );
            assert!(
                !clap_envs.contains(env),
                "default clap args must not expose '{env}'"
            );
        }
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
    assert_eq!(reg_default.len(), 16);
    assert_eq!(reg_admin.len(), 13);
    for spec in &registry {
        assert!(
            skill.contains(spec.name),
            "SKILL.md is missing MCP tool '{}'",
            spec.name
        );
    }
    assert!(!reg_default.contains(&"mind_reindex_vectors"));
    assert!(!reg_admin.contains(&"mind_reindex_vectors"));
    assert!(skill.contains("mind_reindex_vectors"));
    // Capability-gated commands and tools are never advertised by the default binary at all.
    // `reindex` is documented as opt-in/embed-only; its actual CLI/MCP advertisement is gated below.
    // The base skill may explain how to reach Reasoner-backed settlement, but the installed
    // capability sections themselves must be appended only when a Reasoner is installed.
    assert!(!skill.contains(SKILL_REASONER_MD.trim_end()));
    assert!(!skill.contains(SKILL_DELIBERATION_MD.trim_end()));
    for gated in CAPABILITY_GATED_SUBCOMMANDS {
        if matches!(
            *gated,
            "reindex" | "absorb" | "absorb-pending" | "consolidate"
        ) {
            continue;
        }
        assert!(
            !skill.contains(gated),
            "default SKILL.md advertises uninstalled capability '{gated}'"
        );
    }
    assert!(!skill.contains("mind_absorb"));
    assert!(!skill.contains("mind_consolidate"));
    assert!(!skill.contains("mind_deliberate"));
    assert!(!reg_default.contains(&"mind_absorb"));
    assert!(!reg_default.contains(&"mind_consolidate"));
    assert!(!reg_default.contains(&"mind_deliberate"));
    assert!(!reg_admin.contains(&"mind_absorb"));
    assert!(!reg_admin.contains(&"mind_consolidate"));
    assert!(!reg_admin.contains(&"mind_deliberate"));

    // 4. Embed-gated advertisement: `reindex` / `mind_reindex_vectors` are only advertised when
    // compiled with `embed` and an embedder is installed/configured.
    let help = bin().arg("--help").output().expect("run --help");
    assert!(help.status.success());
    let help_text = String::from_utf8(help.stdout).expect("utf8 help");
    assert!(
        !help_text.contains("reindex"),
        "unconfigured --help must not advertise reindex: {help_text}"
    );
    assert!(
        !help_text.contains("consolidate"),
        "default --help must not advertise consolidate: {help_text}"
    );
    if cfg!(feature = "embed") {
        let configured_help = bin()
            .env(ENV_EMBED_ENDPOINT, "http://127.0.0.1:9/v1/embeddings")
            .env(ENV_EMBED_MODEL, "drift-model")
            .arg("--help")
            .output()
            .expect("run configured --help");
        assert!(configured_help.status.success());
        let configured_help_text =
            String::from_utf8(configured_help.stdout).expect("utf8 configured help");
        assert!(
            configured_help_text.contains("reindex"),
            "configured --help must advertise reindex: {configured_help_text}"
        );
    }
    let bare = MindcoreCliBuilder::new().build();
    assert!(!bare.installed_reindex());
    assert!(!bare
        .tool_registry()
        .iter()
        .any(|tool| tool.name == "mind_reindex_vectors"));
    assert_eq!(bare.skill_text(), SKILL_MD);
    let injected = MindcoreCliBuilder::new()
        .embedder(Arc::new(NoopEmbedder))
        .build();
    assert_eq!(injected.installed_reindex(), cfg!(feature = "embed"));
    let injected_has_reindex_tool = injected
        .tool_registry()
        .iter()
        .any(|tool| tool.name == "mind_reindex_vectors" && tool.admin_only);
    assert_eq!(injected_has_reindex_tool, cfg!(feature = "embed"));
    if cfg!(feature = "embed") {
        assert!(injected.skill_text().contains(SKILL_EMBED_MD.trim_end()));
    } else {
        assert_eq!(injected.skill_text(), SKILL_MD);
    }
    assert!(
        !skill.contains("0.2.0-rc."),
        "SKILL.md must not contain scalar release version pins"
    );

    // 5. Composed with a Reasoner: `consolidate` / `mind_consolidate` are advertised.
    let composed = MindcoreCliBuilder::new()
        .reasoner(Arc::new(NoopReasoner))
        .build();
    assert!(composed
        .tool_registry()
        .iter()
        .any(|tool| tool.name == "mind_consolidate" && !tool.admin_only));
    let composed_skill = composed.skill_text();
    assert!(composed_skill.contains("consolidate"));
    assert!(composed_skill.contains("mind_consolidate"));
}

#[cfg(feature = "embed")]
mod embed_config {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;

    const MODEL: &str = "loopback-embed";

    fn base_env(seeded: &SeededAuthority) -> Vec<(&'static str, String)> {
        vec![
            (
                "MINDCORE_AUTHORITY_ROOT",
                seeded.root.to_str().unwrap().to_owned(),
            ),
            ("MINDCORE_TENANT", TENANT.to_owned()),
            ("MINDCORE_MIND_ID", seeded.mind_id.clone()),
            ("MINDCORE_PRINCIPAL_ID", OWNER.to_owned()),
            ("MINDCORE_MODE", "auto".to_owned()),
        ]
    }

    /// Deterministic loopback OpenAI-compatible embeddings server; answers every request with a
    /// fixed two-dimensional non-zero vector per input text.
    fn spawn_embeddings_server() -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let address = listener.local_addr().expect("local addr");
        let handle = thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut content_length = 0usize;
                loop {
                    let read = stream.read(&mut chunk).unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..read]);
                    if let Some(pos) = find_header_end(&buf) {
                        let headers = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                        for line in headers.lines() {
                            if let Some(len) = line.strip_prefix("content-length:") {
                                content_length = len.trim().parse().unwrap_or(0);
                            }
                        }
                        if buf.len() >= pos + 4 + content_length {
                            break;
                        }
                    }
                }
                let body_text = String::from_utf8_lossy(&buf);
                let body =
                    extract_json_after(&body_text, "{\"model\"").unwrap_or_else(|| "{}".to_owned());
                let parsed: Value = serde_json::from_str(&body).unwrap_or_else(|_| json!({}));
                let count = parsed["input"].as_array().map(|arr| arr.len()).unwrap_or(1);
                let data: Vec<Value> = (0..count)
                    .map(|index| json!({"index": index, "embedding": [0.5, 0.5]}))
                    .collect();
                let payload = json!({"data": data}).to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://{address}/v1/embeddings"), handle)
    }

    fn find_header_end(buf: &[u8]) -> Option<usize> {
        buf.windows(4).position(|w| w == b"\r\n\r\n")
    }

    fn extract_json_after(text: &str, marker: &str) -> Option<String> {
        let start = text.find(marker)?;
        Some(text[start..].trim_end_matches(['\r', '\n']).to_owned())
    }

    #[test]
    fn partial_embed_config_is_invalid_input() {
        let seeded = seed_authority();
        let env = base_env(&seeded);
        let out = bin()
            .envs(env.clone())
            .env(
                "MINDCORE_EMBED_ENDPOINT",
                "http://127.0.0.1:9/v1/embeddings",
            )
            .env_remove("MINDCORE_EMBED_MODEL")
            .args(["--json", "status"])
            .output()
            .expect("status partial endpoint");
        assert_json_error(&out, 2, "INVALID_INPUT", "endpoint without model");

        let out = bin()
            .envs(env)
            .env_remove("MINDCORE_EMBED_ENDPOINT")
            .env("MINDCORE_EMBED_MODEL", MODEL)
            .args(["--json", "status"])
            .output()
            .expect("status partial model");
        assert_json_error(&out, 2, "INVALID_INPUT", "model without endpoint");
    }

    #[test]
    fn reindex_admin_gate_and_unconfigured_capability() {
        let seeded = seed_authority();
        let env = base_env(&seeded);
        // Unconfigured with admin flag -> CAPABILITY_UNAVAILABLE (exit 2).
        let out = bin()
            .envs(env.clone())
            .env_remove("MINDCORE_EMBED_ENDPOINT")
            .env_remove("MINDCORE_EMBED_MODEL")
            .args(["--allow-admin-writes", "--json", "reindex"])
            .output()
            .expect("reindex unconfigured");
        assert_json_error(&out, 2, "CAPABILITY_UNAVAILABLE", "reindex unconfigured");

        // Configured but no admin flag -> ADMIN_WRITES_DISABLED (exit 3) before any provider work.
        let out = bin()
            .envs(env)
            .env(
                "MINDCORE_EMBED_ENDPOINT",
                "http://127.0.0.1:9/v1/embeddings",
            )
            .env("MINDCORE_EMBED_MODEL", MODEL)
            .args(["--json", "reindex"])
            .output()
            .expect("reindex no admin");
        assert_json_error(&out, 3, "ADMIN_WRITES_DISABLED", "reindex admin gate");
    }

    #[test]
    fn reindex_cli_and_mind_reindex_vectors_via_loopback() {
        let seeded = seed_authority();
        let (endpoint, _server) = spawn_embeddings_server();
        let env = base_env(&seeded);

        // CLI reindex with configured non-credential endpoint/model.
        let report = parse_json_stdout(
            &bin()
                .envs(env.clone())
                .env("MINDCORE_EMBED_ENDPOINT", &endpoint)
                .env("MINDCORE_EMBED_MODEL", MODEL)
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
                report.get(key).and_then(Value::as_u64).is_some(),
                "reindex report missing '{key}': {report}"
            );
        }
        assert!(
            report["batches"].as_u64().unwrap() >= 1,
            "configured reindex must call the embedder: {report}"
        );

        // MCP admin tools/list advertises mind_reindex_vectors when configured, and calling it works.
        let requests = [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"mind_reindex_vectors","arguments":{}}}"#,
        ];
        let responses = run_mcp_session_env(
            &seeded.root,
            &seeded.mind_id,
            true,
            &env,
            &[
                ("MINDCORE_EMBED_ENDPOINT", &endpoint),
                ("MINDCORE_EMBED_MODEL", MODEL),
            ],
            &requests,
        );
        let listed: Vec<&str> = responses[1]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(
            listed.contains(&"mind_reindex_vectors"),
            "configured admin tools/list must advertise mind_reindex_vectors: {listed:?}"
        );
        let payload = parse_tool_payload(&responses[2], "mind_reindex_vectors");
        assert!(
            payload["batches"].as_u64().unwrap() >= 1,
            "mind_reindex_vectors must return the reindex report: {payload}"
        );
    }

    #[test]
    fn mind_reindex_vectors_absent_without_embed_config() {
        let seeded = seed_authority();
        let env = base_env(&seeded);
        let requests = [
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"mind_reindex_vectors","arguments":{}}}"#,
        ];
        let responses =
            run_mcp_session_env(&seeded.root, &seeded.mind_id, true, &env, &[], &requests);
        let listed: Vec<&str> = responses[0]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(
            !listed.contains(&"mind_reindex_vectors"),
            "unconfigured tools/list must not advertise mind_reindex_vectors: {listed:?}"
        );
        assert_eq!(responses[1]["error"]["code"], -32602);
    }

    #[test]
    fn skill_and_help_advertise_from_pure_embed_config_without_probing() {
        let endpoint = "http://127.0.0.1:9/v1/embeddings";
        let model = "pure-config-model";

        // Complete config via env: `--skill` appends the embed section and exits 0 without probing
        // the unreachable endpoint.
        let skill_env = bin()
            .env(ENV_EMBED_ENDPOINT, endpoint)
            .env(ENV_EMBED_MODEL, model)
            .arg("--skill")
            .output()
            .expect("configured --skill");
        assert!(skill_env.status.success());
        let skill_env_text = String::from_utf8(skill_env.stdout).expect("utf8 skill");
        assert!(skill_env_text.contains(SKILL_EMBED_MD.trim_end()));

        // Complete config via flags behaves the same.
        let skill_flags = bin()
            .args([
                "--embed-endpoint",
                endpoint,
                "--embed-model",
                model,
                "--skill",
            ])
            .output()
            .expect("configured flags --skill");
        assert!(skill_flags.status.success());
        let skill_flags_text = String::from_utf8(skill_flags.stdout).expect("utf8 skill");
        assert!(skill_flags_text.contains(SKILL_EMBED_MD.trim_end()));

        // Partial config still prints the skill and exits 0, without the embed section.
        let skill_partial = bin()
            .env(ENV_EMBED_ENDPOINT, endpoint)
            .env_remove(ENV_EMBED_MODEL)
            .arg("--skill")
            .output()
            .expect("partial --skill");
        assert!(skill_partial.status.success());
        assert_eq!(
            String::from_utf8(skill_partial.stdout).expect("utf8 skill"),
            SKILL_MD
        );

        // `--help` advertises `reindex` when endpoint+model are configured (env or flags) and hides
        // it for unconfigured/partial config.
        let help_env = bin()
            .env(ENV_EMBED_ENDPOINT, endpoint)
            .env(ENV_EMBED_MODEL, model)
            .arg("--help")
            .output()
            .expect("configured --help");
        assert!(help_env.status.success());
        assert!(String::from_utf8(help_env.stdout)
            .expect("utf8 help")
            .contains("reindex"));

        let help_flags = bin()
            .args([
                "--embed-endpoint",
                endpoint,
                "--embed-model",
                model,
                "--help",
            ])
            .output()
            .expect("configured flags --help");
        assert!(help_flags.status.success());
        assert!(String::from_utf8(help_flags.stdout)
            .expect("utf8 help")
            .contains("reindex"));

        let help_partial = bin()
            .env(ENV_EMBED_ENDPOINT, endpoint)
            .env_remove(ENV_EMBED_MODEL)
            .arg("--help")
            .output()
            .expect("partial --help");
        assert!(help_partial.status.success());
        assert!(!String::from_utf8(help_partial.stdout)
            .expect("utf8 help")
            .contains("reindex"));

        // MCP tools/list advertises `mind_reindex_vectors` from pure config without probing; the
        // probe error surfaces only when a tool call opens a Mind.
        let seeded = seed_authority();
        let env = base_env(&seeded);
        let requests = [
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"mind_status","arguments":{}}}"#,
        ];
        let responses = run_mcp_session_env(
            &seeded.root,
            &seeded.mind_id,
            true,
            &env,
            &[(ENV_EMBED_ENDPOINT, endpoint), (ENV_EMBED_MODEL, model)],
            &requests,
        );
        let listed: Vec<&str> = responses[0]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(
            listed.contains(&"mind_reindex_vectors"),
            "configured tools/list must advertise mind_reindex_vectors without probing: {listed:?}"
        );
        assert_eq!(responses[1]["result"]["isError"], true);
        let payload = parse_tool_payload(&responses[1], "deferred probe failure");
        assert_eq!(payload["code"], "INVALID_INPUT");
    }

    #[test]
    fn injected_embedder_still_rejects_partial_embed_cli_config() {
        use mindcore_cli::cli::{Command as CliCommand, ConnectionArgs, ModeArg};

        let app = MindcoreCliBuilder::new()
            .embedder(Arc::new(NoopEmbedder))
            .build();
        let partial = |endpoint: Option<&str>, model: Option<&str>| ConnectionArgs {
            authority_root: None,
            journal_dir: None,
            tenant: None,
            mind_id: None,
            principal_id: None,
            mode: ModeArg::Auto,
            json: true,
            allow_admin_writes: false,
            embed_endpoint: endpoint.map(str::to_owned),
            embed_model: model.map(str::to_owned),
        };

        let err = app
            .execute(
                &partial(Some("http://127.0.0.1:9/v1/embeddings"), None),
                CliCommand::Status,
            )
            .expect_err("endpoint-only config with injected embedder must fail");
        assert_eq!(err.code, "INVALID_INPUT");
        let err = app
            .execute(&partial(None, Some("partial-model")), CliCommand::Status)
            .expect_err("model-only config with injected embedder must fail");
        assert_eq!(err.code, "INVALID_INPUT");

        // Complete config validates without probing when an embedder is injected.
        let complete = partial(
            Some("http://127.0.0.1:9/v1/embeddings"),
            Some("injected-model"),
        );
        assert!(app.runtime_for(&complete).is_ok());
    }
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
        vec![
            "knowledge",
            "supersede",
            "--entry-id",
            "ke.1",
            "--expected-base-revision",
            "1",
            "--superseding-entry-id",
            "ke.2",
            "--idempotency-key",
            "k1",
        ],
        vec![
            "knowledge",
            "revoke",
            "--entry-id",
            "ke.1",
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
        r#"{"byte_start":10,"byte_end":47}"#,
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
            r#"{"byte_start":10,"byte_end":47}"#,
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
    run_mcp_session_env(
        root,
        mind_id,
        allow_admin,
        &[
            ("MINDCORE_AUTHORITY_ROOT", root.to_str().unwrap().to_owned()),
            ("MINDCORE_TENANT", TENANT.to_owned()),
            ("MINDCORE_MIND_ID", mind_id.to_owned()),
            ("MINDCORE_PRINCIPAL_ID", OWNER.to_owned()),
            ("MINDCORE_MODE", "auto".to_owned()),
        ],
        &[],
        lines,
    )
}

fn run_mcp_session_env(
    _root: &Path,
    _mind_id: &str,
    allow_admin: bool,
    env: &[(&'static str, String)],
    extra: &[(&str, &str)],
    lines: &[&str],
) -> Vec<Value> {
    #[allow(unused_mut)]
    let mut cmd = bin();
    for (key, value) in env {
        cmd.env(key, value);
    }
    for (key, value) in extra {
        cmd.env(key, value);
    }
    cmd.arg("mcp");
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

    // With --allow-admin-writes: all registered tools exposed and mind_knowledge_put works.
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

fn parse_tool_payload(resp: &Value, ctx: &str) -> Value {
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{ctx}: missing content[0].text in {resp}"));
    serde_json::from_str(text)
        .unwrap_or_else(|err| panic!("{ctx}: invalid tool JSON ({err}): {text}"))
}

#[test]
fn shared_sqlite_concurrent_mcp_and_fail_closed_refusal() {
    let seeded = seed_authority();

    // Hold the companion writer lock open in-process via OpenMode::ReadWrite.
    futures_executor::block_on(async {
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open_with_mode(seeded.root.clone(), OpenMode::ReadWrite).await,
            "open rw authorities",
        ));
        let db = expect_ok(authorities.for_tenant(TENANT).await, "open rw tenant");
        assert_eq!(db.access_mode(), AccessMode::ReadWrite);

        // Spawn 3 concurrent MCP child processes synchronized at a barrier.
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let handles: Vec<_> = (0..3)
            .map(|idx| {
                let root = seeded.root.clone();
                let journal = seeded.journal_dir.clone();
                let mind_id = seeded.mind_id.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let mut child = bin()
                        .env("MINDCORE_AUTHORITY_ROOT", &root)
                        .env("MINDCORE_JOURNAL_DIR", &journal)
                        .env("MINDCORE_TENANT", TENANT)
                        .env("MINDCORE_MIND_ID", &mind_id)
                        .env("MINDCORE_PRINCIPAL_ID", OWNER)
                        .args(["mcp", "--mode", "auto", "--allow-admin-writes"])
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .spawn()
                        .expect("spawn shared_sqlite mcp");

                    let cap_key = format!("shared-cap-{idx}");
                    let ke_key = format!("shared-ke-{idx}");
                    let rev_key = format!("shared-rev-{idx}");
                    let requests = [
                        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"shared-test","version":"1"}}}"#.to_owned(),
                        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"mind_status","arguments":{}}}"#.to_owned(),
                        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"mind_recall_context","arguments":{"subject":"subj_project","max_tokens":512}}}"#.to_owned(),
                        json!({
                            "jsonrpc": "2.0",
                            "id": 4,
                            "method": "tools/call",
                            "params": {
                                "name": "mind_capture",
                                "arguments": {
                                    "subject": SUBJECT,
                                    "content": format!("concurrent capture from worker {idx}"),
                                    "idempotency_key": cap_key,
                                    "extensions": {
                                        "mindcore": {
                                            "source_id": DOC_ID,
                                            "quote_span": { "byte_start": 0, "byte_end": 8 }
                                        }
                                    }
                                }
                            }
                        })
                        .to_string(),
                        json!({
                            "jsonrpc": "2.0",
                            "id": 5,
                            "method": "tools/call",
                            "params": {
                                "name": "mind_knowledge_put",
                                "arguments": {
                                    "idempotency_key": ke_key,
                                    "entry": {
                                        "entry_id": format!("ke.shared.{idx}"),
                                        "entry_type": "character",
                                        "canonical_name": "Should Fail",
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
                                    }
                                }
                            }
                        })
                        .to_string(),
                        json!({
                            "jsonrpc": "2.0",
                            "id": 6,
                            "method": "tools/call",
                            "params": {
                                "name": "mind_review",
                                "arguments": {
                                    "candidate_id": "cand_unused",
                                    "decision": { "action": "promote" },
                                    "idempotency_key": rev_key
                                }
                            }
                        })
                        .to_string(),
                    ];

                    barrier.wait();
                    {
                        let mut stdin = child.stdin.take().expect("stdin");
                        for line in &requests {
                            stdin.write_all(line.as_bytes()).expect("write request");
                            stdin.write_all(b"\r\n").expect("write crlf");
                        }
                        stdin.flush().expect("flush stdin");
                    }

                    let stdout = child.stdout.take().expect("stdout");
                    let reader = BufReader::new(stdout);
                    let mut responses = Vec::new();
                    for line in reader.lines() {
                        let line = line.expect("read stdout");
                        let parsed: Value =
                            serde_json::from_str(&line).expect("valid json-rpc response");
                        responses.push(parsed);
                    }
                    let status = child.wait().expect("wait mcp");
                    assert!(status.success(), "worker {idx} exited non-zero: {status:?}");
                    (idx, responses)
                })
            })
            .collect();

        for handle in handles {
            let (idx, responses) = handle.join().expect("join worker");
            assert_eq!(responses.len(), 6, "worker {idx} responses: {responses:#?}");

            // mind_status -> shared_sqlite
            assert_eq!(
                responses[1]["result"]["isError"], false,
                "worker {idx} status: {}",
                responses[1]
            );
            let st = parse_tool_payload(&responses[1], "mind_status");
            assert_eq!(
                st["access_mode"], "shared_sqlite",
                "worker {idx} expected shared_sqlite, got {st}"
            );

            // mind_recall_context -> ok
            assert_eq!(
                responses[2]["result"]["isError"], false,
                "worker {idx} recall_context: {}",
                responses[2]
            );

            // mind_capture -> ok (concurrent SQLite atomic write)
            assert_eq!(
                responses[3]["result"]["isError"], false,
                "worker {idx} capture: {}",
                responses[3]
            );
            let cap = parse_tool_payload(&responses[3], "mind_capture");
            assert_eq!(cap["replayed"], false, "worker {idx} capture: {cap}");

            // mind_knowledge_put -> fail-closed READ_ONLY_SECONDARY
            assert_eq!(
                responses[4]["result"]["isError"], true,
                "worker {idx} knowledge_put must fail: {}",
                responses[4]
            );
            let ke_err = parse_tool_payload(&responses[4], "mind_knowledge_put");
            assert_eq!(
                ke_err["code"], "READ_ONLY_SECONDARY",
                "worker {idx} knowledge_put error: {ke_err}"
            );

            // mind_review -> fail-closed READ_ONLY_SECONDARY
            assert_eq!(
                responses[5]["result"]["isError"], true,
                "worker {idx} review must fail: {}",
                responses[5]
            );
            let rev_err = parse_tool_payload(&responses[5], "mind_review");
            assert_eq!(
                rev_err["code"], "READ_ONLY_SECONDARY",
                "worker {idx} review error: {rev_err}"
            );
        }

        db.connection.close().await.expect("close rw db");
    });
}

#[test]
fn recall_context_8192_mixed_and_knowledge_reserve() {
    let seeded = seed_authority();

    // Seed 13 knowledge entries + 8 verbose promoted memory records (> 8192B each side).
    futures_executor::block_on(async {
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open_with_mode(seeded.root.clone(), OpenMode::ReadWrite).await,
            "open rw authorities",
        ));
        let db = expect_ok(authorities.for_tenant(TENANT).await, "open rw tenant");
        let services = HostServices::single_threaded();
        let repos = Arc::new(
            TenantRepos::new(Arc::clone(&authorities)).with_host_services(services.clone()),
        );
        let store = MindStore::from_tenant(&db, services);
        let principal: Principal = serde_json::from_value(json!({
            "principal_id": OWNER,
            "extensions": { "mindcore": { "tenant": TENANT } }
        }))
        .expect("principal");
        let mind = expect_ok(
            Mind::open_authenticated(&store, principal, &seeded.mind_id, &repos).await,
            "open mind",
        )
        .with_journal_publisher(journal_dir(seeded.journal_dir.clone()));

        let kb_padding = "k".repeat(420);
        for i in 0..13 {
            let entry: KnowledgeEntry = serde_json::from_value(json!({
                "entry_id": format!("ke.mix.{i:02}"),
                "entry_type": "location",
                "canonical_name": format!("Mixed Knowledge {i:02}"),
                "status": "confirmed",
                "schema_version": 1,
                "revision": 1,
                "body": { "summary": format!("knowledge entry {i:02} {kb_padding}") },
                "extensions": {},
                "modules": {},
                "source_anchor": {
                    "schema_version": 1,
                    "source_id": DOC_ID,
                    "extensions": { "mindcore": {} }
                }
            }))
            .expect("knowledge entry");
            expect_ok(
                mind.knowledge_put(entry, None, &format!("seed-ke-{i:02}"))
                    .await,
                "seed knowledge_put",
            );
        }

        let mem_padding = "m".repeat(1200);
        let ext = json!({
            "mindcore": {
                "source_id": DOC_ID,
                "quote_span": { "byte_start": 0, "byte_end": 8 }
            }
        });
        let promote: MemoryCandidatesReviewDecision =
            serde_json::from_value(json!({ "action": "promote" })).expect("promote");
        for i in 0..8 {
            let content = json!({ "text": format!("verbose memory {i:02} {mem_padding}") });
            let cap_key = format!("seed-mem-cap-{i:02}");
            let cap = Capture {
                subject: SUBJECT,
                context: None,
                content: &content,
                occurred_at: None,
                kind_hint: None,
                idempotency_key: &cap_key,
                extensions: Some(&ext),
            };
            let outcome = expect_ok(mind.capture_with_receipt(&cap).await, "seed capture");
            let cap_val = serde_json::to_value(&outcome.response).expect("serialize capture");
            let cand_id = cap_val["result"]["candidate_ids"][0]
                .as_str()
                .expect("candidate id");
            expect_ok(
                mind.review_with_receipt(cand_id, &promote, &format!("seed-mem-rev-{i:02}"))
                    .await,
                "seed promote",
            );
        }

        drop(mind);
        drop(store);
        drop(repos);
        db.connection.close().await.expect("close rw db");
    });

    let base_env = [
        ("MINDCORE_AUTHORITY_ROOT", seeded.root.to_str().unwrap()),
        ("MINDCORE_JOURNAL_DIR", seeded.journal_dir.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_MIND_ID", seeded.mind_id.as_str()),
        ("MINDCORE_PRINCIPAL_ID", OWNER),
        ("MINDCORE_MODE", "auto"),
    ];

    // Default 50/50 bidirectional water-filling split at 8192 bytes.
    let default_pack = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "recall-context",
                "--subject",
                SUBJECT,
                "--max-tokens",
                "8192",
                "--json",
            ])
            .output()
            .expect("recall-context 8192 default"),
        "recall-context 8192 default",
    );
    let default_k = default_pack["knowledge"].as_array().unwrap().len();
    let default_r = default_pack["records"].as_array().unwrap().len();
    let default_tokens = default_pack["tokens_used"].as_u64().unwrap();
    assert!(
        default_k > 0,
        "expected knowledge entries in default 8192B pack: {default_pack}"
    );
    assert!(
        default_r > 0,
        "expected memory records in default 8192B pack: {default_pack}"
    );
    assert!(
        default_tokens <= 8192,
        "default pack exceeded 8192B: {default_tokens}"
    );

    // Explicit --knowledge-reserve 1024.
    let reserve_1024 = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "recall-context",
                "--subject",
                SUBJECT,
                "--max-tokens",
                "8192",
                "--knowledge-reserve",
                "1024",
                "--json",
            ])
            .output()
            .expect("recall-context reserve 1024"),
        "recall-context reserve 1024",
    );
    let k_1024 = reserve_1024["knowledge"].as_array().unwrap().len();
    let r_1024 = reserve_1024["records"].as_array().unwrap().len();
    let t_1024 = reserve_1024["tokens_used"].as_u64().unwrap();
    assert!(k_1024 > 0, "expected knowledge with reserve 1024");
    assert!(r_1024 > 0, "expected records with reserve 1024");
    assert!(t_1024 <= 8192, "reserve 1024 exceeded 8192B: {t_1024}");

    // Explicit --knowledge-reserve 4096.
    let reserve_4096 = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "recall-context",
                "--subject",
                SUBJECT,
                "--max-tokens",
                "8192",
                "--knowledge-reserve",
                "4096",
                "--json",
            ])
            .output()
            .expect("recall-context reserve 4096"),
        "recall-context reserve 4096",
    );
    let k_4096 = reserve_4096["knowledge"].as_array().unwrap().len();
    let r_4096 = reserve_4096["records"].as_array().unwrap().len();
    let t_4096 = reserve_4096["tokens_used"].as_u64().unwrap();
    assert!(k_4096 > 0, "expected knowledge with reserve 4096");
    assert!(r_4096 > 0, "expected records with reserve 4096");
    assert!(t_4096 <= 8192, "reserve 4096 exceeded 8192B: {t_4096}");
    assert!(
        k_4096 > k_1024,
        "expected larger knowledge reserve (4096 -> {k_4096}) to pack more knowledge than 1024 -> {k_1024}"
    );
    assert!(
        r_1024 >= r_4096,
        "expected smaller knowledge reserve (1024 -> {r_1024}) to leave at least as much room for memory as 4096 -> {r_4096}"
    );

    // Oversized --knowledge-reserve clamps cleanly to max_tokens.
    let reserve_clamped = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "recall-context",
                "--subject",
                SUBJECT,
                "--max-tokens",
                "8192",
                "--knowledge-reserve",
                "12000",
                "--json",
            ])
            .output()
            .expect("recall-context reserve clamped"),
        "recall-context reserve clamped",
    );
    let k_clamped = reserve_clamped["knowledge"].as_array().unwrap().len();
    let r_clamped = reserve_clamped["records"].as_array().unwrap().len();
    let t_clamped = reserve_clamped["tokens_used"].as_u64().unwrap();
    assert_eq!(
        r_clamped, 0,
        "clamped reserve should leave no budget for memory records: {reserve_clamped}"
    );
    assert!(
        k_clamped > 0,
        "expected knowledge entries with clamped reserve: {reserve_clamped}"
    );
    assert!(
        t_clamped <= 8192,
        "clamped reserve exceeded 8192B: {t_clamped}"
    );
}

#[test]
fn capture_extensions_round_trip() {
    let seeded = seed_authority();
    let base_env = [
        ("MINDCORE_AUTHORITY_ROOT", seeded.root.to_str().unwrap()),
        ("MINDCORE_JOURNAL_DIR", seeded.journal_dir.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_MIND_ID", seeded.mind_id.as_str()),
        ("MINDCORE_PRINCIPAL_ID", OWNER),
        ("MINDCORE_MODE", "auto"),
    ];

    let expected_extensions = json!({
        "mindcore": {
            "source_id": DOC_ID,
            "quote_span": { "byte_start": 0, "byte_end": 8 }
        },
        "custom": {
            "tag": "rc2-e2e"
        }
    });

    // 1. Capture via CLI with both mindcore provenance and custom extension bag.
    let cap_out = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "extensions round-trip fact",
                "--idempotency-key",
                "cap-ext-rt-1",
                "--extensions-json",
                &expected_extensions.to_string(),
                "--json",
            ])
            .output()
            .expect("capture with extensions"),
        "capture with extensions",
    );
    let candidate_id = cap_out["response"]["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate_id")
        .to_owned();

    // 2. Promote candidate via ReadWrite Mind handle with journal_dir, then check get_record.
    let record_id = futures_executor::block_on(async {
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open_with_mode(seeded.root.clone(), OpenMode::ReadWrite).await,
            "open rw authorities",
        ));
        let db = expect_ok(authorities.for_tenant(TENANT).await, "open rw tenant");
        let services = HostServices::single_threaded();
        let repos = Arc::new(
            TenantRepos::new(Arc::clone(&authorities)).with_host_services(services.clone()),
        );
        let store = MindStore::from_tenant(&db, services);
        let principal: Principal = serde_json::from_value(json!({
            "principal_id": OWNER,
            "extensions": { "mindcore": { "tenant": TENANT } }
        }))
        .expect("principal");
        let mind = expect_ok(
            Mind::open_authenticated(&store, principal, &seeded.mind_id, &repos).await,
            "open mind",
        )
        .with_journal_publisher(journal_dir(seeded.journal_dir.clone()));

        let promote: MemoryCandidatesReviewDecision =
            serde_json::from_value(json!({ "action": "promote" })).expect("promote");
        let review = expect_ok(
            mind.review_with_receipt(&candidate_id, &promote, "rev-ext-rt-1")
                .await,
            "promote candidate",
        );
        let rev_val = serde_json::to_value(&review.response).expect("serialize review");
        let record_id = rev_val["result"]["record_ids"][0]
            .as_str()
            .expect("record_id")
            .to_owned();

        let get_req: MemoryRecordsGetRequest = serde_json::from_value(json!({
            "space_id": seeded.mind_id,
            "record_id": record_id,
        }))
        .expect("get record req");
        let got = expect_ok(mind.get_record(&get_req).await, "get_record");
        let got_val = serde_json::to_value(&got).expect("serialize get_record");
        assert_eq!(
            got_val["record"]["extensions"], expected_extensions,
            "get_record extensions mismatch: {got_val}"
        );

        drop(mind);
        drop(store);
        drop(repos);
        db.connection.close().await.expect("close rw db");
        record_id
    });

    // 3. Verify extensions round-trips intact through `mindcore recall`.
    let recalled = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args(["recall", "--subject", SUBJECT, "--json"])
            .output()
            .expect("recall"),
        "recall",
    );
    let records = recalled["records"]
        .as_array()
        .or_else(|| recalled["result"]["records"].as_array())
        .unwrap_or_else(|| panic!("expected records array in recall response: {recalled}"));
    let found = records
        .iter()
        .find(|r| r["record_id"] == record_id)
        .unwrap_or_else(|| panic!("promoted record {record_id} missing from recall: {recalled}"));
    assert_eq!(
        found["extensions"], expected_extensions,
        "recall extensions mismatch: {found}"
    );
}

#[test]
fn mcp_stdio_invalid_utf8_and_oversized_line_recover() {
    let conn = Cli::try_parse_from(["mindcore", "mcp"]).unwrap().conn;
    let mut input = Vec::new();
    // 0: oversized valid JSON line (> 128 bytes) -> -32600, id null, drained cleanly.
    input.extend_from_slice(
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"ping","pad":"{}"}}"#,
            "x".repeat(160)
        )
        .as_bytes(),
    );
    input.extend_from_slice(b"\r\n");
    // 1: invalid UTF-8 line -> -32700, id null.
    input.extend_from_slice(b"\xff\xfe\r\n");
    // 2: valid ping -> ok, server stayed alive.
    input.extend_from_slice(br#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#);
    input.extend_from_slice(b"\r\n");
    // 3: exact max_line_bytes (128) payload with CRLF -> accepted (not rejected as oversized).
    let exact_frame = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"ping","pad":"{}"}}"#,
        "a".repeat(128 - r#"{"jsonrpc":"2.0","id":3,"method":"ping","pad":""}"#.len())
    );
    assert_eq!(exact_frame.len(), 128);
    input.extend_from_slice(exact_frame.as_bytes());
    input.extend_from_slice(b"\r\n");
    // 4: exact max_line_bytes (128) payload with LF -> accepted.
    input.extend_from_slice(exact_frame.as_bytes());
    input.extend_from_slice(b"\n");
    // 5: max_line_bytes + 1 (129) payload with LF -> rejected with -32600 without eating next frame.
    let over_by_one = format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"ping","pad":"{}"}}"#,
        "b".repeat(129 - r#"{"jsonrpc":"2.0","id":5,"method":"ping","pad":""}"#.len())
    );
    assert_eq!(over_by_one.len(), 129);
    input.extend_from_slice(over_by_one.as_bytes());
    input.extend_from_slice(b"\n");
    // 6: trailing ping after over-by-one confirms framing stayed synchronized.
    input.extend_from_slice(br#"{"jsonrpc":"2.0","id":6,"method":"ping"}"#);
    input.extend_from_slice(b"\n");

    let mut reader = BufReader::new(input.as_slice());
    let mut output = Vec::new();
    mcp::serve_stdio_with_limit(&mut reader, &mut output, &conn, 128)
        .expect("serve_stdio_with_limit");

    let lines: Vec<Value> = String::from_utf8(output)
        .expect("utf8 output")
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid json-rpc response"))
        .collect();
    assert_eq!(lines.len(), 7, "lines: {lines:#?}");
    assert_eq!(lines[0]["id"], Value::Null);
    assert_eq!(lines[0]["error"]["code"], -32600);
    assert!(
        lines[0]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("maximum line size"),
        "unexpected oversized message: {}",
        lines[0]
    );
    assert_eq!(lines[1]["id"], Value::Null);
    assert_eq!(lines[1]["error"]["code"], -32700);
    assert!(
        lines[1]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("invalid UTF-8"),
        "unexpected utf8 message: {}",
        lines[1]
    );
    assert_eq!(lines[2]["id"], 2);
    assert_eq!(lines[2]["result"], json!({}));
    assert_eq!(lines[3]["id"], 3);
    assert_eq!(lines[3]["result"], json!({}));
    assert_eq!(lines[4]["id"], 3);
    assert_eq!(lines[4]["result"], json!({}));
    assert_eq!(lines[5]["id"], Value::Null);
    assert_eq!(lines[5]["error"]["code"], -32600);
    assert_eq!(lines[6]["id"], 6);
    assert_eq!(lines[6]["result"], json!({}));

    // Also verify invalid UTF-8 over the actual `mindcore mcp` child process stays alive for ping.
    let mut child = bin()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mcp");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        stdin
            .write_all(b"\xff\xfe\r\n")
            .expect("write invalid utf8");
        stdin
            .write_all(br#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#)
            .expect("write ping");
        stdin.write_all(b"\r\n").expect("write crlf");
        stdin.flush().expect("flush");
    }
    let stdout = child.stdout.take().expect("stdout");
    let responses: Vec<Value> = BufReader::new(stdout)
        .lines()
        .map(|l| serde_json::from_str(&l.expect("line")).expect("json"))
        .collect();
    let status = child.wait().expect("wait");
    assert!(status.success(), "mcp exited non-zero: {status:?}");
    assert_eq!(responses.len(), 2, "responses: {responses:#?}");
    assert_eq!(responses[0]["id"], Value::Null);
    assert_eq!(responses[0]["error"]["code"], -32700);
    assert_eq!(responses[1]["id"], 7);
    assert_eq!(responses[1]["result"], json!({}));
}

fn cli_knowledge_entry_json(entry_id: &str, canonical_name: &str, summary: &str) -> String {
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

#[test]
fn knowledge_retired_and_history_cli_and_mcp() {
    let seeded = seed_authority();
    let base_env = [
        ("MINDCORE_AUTHORITY_ROOT", seeded.root.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_MIND_ID", seeded.mind_id.as_str()),
        ("MINDCORE_PRINCIPAL_ID", OWNER),
        ("MINDCORE_MODE", "auto"),
    ];

    for (id, name, summary, key) in [
        ("ke.old", "Old Policy", "Legacy rule", "ke-put-old"),
        ("ke.new", "New Policy", "Updated rule", "ke-put-new"),
        ("ke.revoked", "Revoked Note", "Withdrawn rule", "ke-put-rev"),
    ] {
        parse_json_stdout(
            &bin()
                .envs(base_env)
                .args([
                    "--allow-admin-writes",
                    "--json",
                    "knowledge",
                    "put",
                    "--entry-json",
                    &cli_knowledge_entry_json(id, name, summary),
                    "--idempotency-key",
                    key,
                ])
                .output()
                .expect("knowledge put"),
            &format!("knowledge put {id}"),
        );
    }

    parse_json_stdout(
        &bin()
            .envs(base_env)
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
                "ke-sup-1",
            ])
            .output()
            .expect("knowledge supersede"),
        "knowledge supersede",
    );
    parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "knowledge",
                "revoke",
                "--entry-id",
                "ke.revoked",
                "--idempotency-key",
                "ke-rev-1",
            ])
            .output()
            .expect("knowledge revoke"),
        "knowledge revoke",
    );

    let retired = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args(["knowledge", "retired", "--json"])
            .output()
            .expect("knowledge retired"),
        "knowledge retired",
    );
    let ids: Vec<&str> = retired["entries"]
        .as_array()
        .expect("retired entries")
        .iter()
        .map(|entry| entry["entry_id"].as_str().expect("entry_id"))
        .collect();
    assert_eq!(ids, ["ke.old", "ke.revoked"]);
    assert_eq!(retired["next_cursor"], Value::Null);
    let old = &retired["entries"][0];
    assert_eq!(old["revision"], 2);
    assert_eq!(old["superseded_by"], "ke.new");
    assert!(old["revoked_at"].is_null());
    assert_eq!(old["entry"]["entry_id"], "ke.old");

    let page1 = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args(["knowledge", "retired", "--limit", "1", "--json"])
            .output()
            .expect("knowledge retired page 1"),
        "knowledge retired page 1",
    );
    assert_eq!(page1["entries"].as_array().expect("entries").len(), 1);
    assert_eq!(page1["entries"][0]["entry_id"], "ke.old");
    let cursor = page1["next_cursor"]
        .as_str()
        .expect("next_cursor for page 2")
        .to_owned();
    let page2 = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "knowledge",
                "retired",
                "--limit",
                "1",
                "--cursor",
                &cursor,
                "--json",
            ])
            .output()
            .expect("knowledge retired page 2"),
        "knowledge retired page 2",
    );
    assert_eq!(page2["entries"][0]["entry_id"], "ke.revoked");
    assert_eq!(page2["next_cursor"], Value::Null);

    let bad_limit = bin()
        .envs(base_env)
        .args(["knowledge", "retired", "--limit", "513", "--json"])
        .output()
        .expect("knowledge retired invalid limit");
    assert_eq!(bad_limit.status.code(), Some(2));

    let history = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args(["knowledge", "history", "--entry-id", "ke.old", "--json"])
            .output()
            .expect("knowledge history"),
        "knowledge history",
    );
    assert_eq!(history["entry_id"], "ke.old");
    let node_ids: Vec<&str> = history["nodes"]
        .as_array()
        .expect("history nodes")
        .iter()
        .map(|node| node["entry_id"].as_str().expect("node entry_id"))
        .collect();
    assert_eq!(node_ids, ["ke.old", "ke.new"]);
    assert_eq!(history["cycle"], false);
    assert_eq!(history["truncated"], false);
    assert_eq!(history["nodes"][0]["superseded_by"], "ke.new");
    assert_eq!(history["nodes"][0]["revisions"], json!([1, 2]));

    let missing_history = bin()
        .envs(base_env)
        .args(["knowledge", "history", "--entry-id", "ke.missing", "--json"])
        .output()
        .expect("knowledge history missing");
    assert_json_error(
        &missing_history,
        4,
        "KNOWLEDGE_ENTRY_NOT_FOUND",
        "knowledge history missing",
    );

    let tools_list = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.to_owned();
    let retired_call = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {"name": "mind_knowledge_retired", "arguments": {}}
    })
    .to_string();
    let history_call = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {"name": "mind_knowledge_history", "arguments": {"entry_id": "ke.old"}}
    })
    .to_string();
    let responses = run_mcp_session(
        &seeded.root,
        &seeded.mind_id,
        false,
        &[&tools_list, &retired_call, &history_call],
    );
    let names: Vec<&str> = responses[0]["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    assert!(names.contains(&"mind_knowledge_retired"));
    assert!(names.contains(&"mind_knowledge_history"));
    assert_eq!(
        parse_tool_payload(&responses[1], "mind_knowledge_retired"),
        retired
    );
    assert_eq!(
        parse_tool_payload(&responses[2], "mind_knowledge_history"),
        history
    );
}

#[test]
fn memory_update_and_delete_cli_and_mcp_admin_gated() {
    let seeded = seed_authority();
    let base_env = [
        ("MINDCORE_AUTHORITY_ROOT", seeded.root.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_MIND_ID", seeded.mind_id.as_str()),
        ("MINDCORE_PRINCIPAL_ID", OWNER),
        ("MINDCORE_MODE", "auto"),
    ];

    let seed_record = |key: &str| -> String {
        let captured = parse_json_stdout(
            &bin()
                .envs(base_env)
                .args([
                    "--allow-admin-writes",
                    "--json",
                    "capture",
                    "--subject",
                    SUBJECT,
                    "--content",
                    "memory record seed",
                    "--idempotency-key",
                    key,
                    "--source-id",
                    DOC_ID,
                    "--quote-span",
                    r#"{"byte_start":0,"byte_end":8}"#,
                    "--auto-promote",
                ])
                .output()
                .expect("seed record capture"),
            "seed record capture",
        );
        captured["promotions"][0]["response"]["result"]["record_ids"][0]
            .as_str()
            .expect("record_id")
            .to_owned()
    };

    let cli_record = seed_record("mem-seed-cli");
    let mcp_record = seed_record("mem-seed-mcp");

    let denied_update = bin()
        .envs(base_env)
        .args([
            "memory",
            "update",
            "--record-id",
            &cli_record,
            "--expected-revision",
            "1",
            "--idempotency-key",
            "mem-up-denied",
            "--content-json",
            r#"{"text":"denied"}"#,
            "--json",
        ])
        .output()
        .expect("memory update denied");
    assert_json_error(
        &denied_update,
        3,
        "ADMIN_WRITES_DISABLED",
        "memory update without admin flag",
    );
    let denied_delete = bin()
        .envs(base_env)
        .args([
            "memory",
            "delete",
            "--record-id",
            &cli_record,
            "--expected-revision",
            "1",
            "--idempotency-key",
            "mem-del-denied",
            "--json",
        ])
        .output()
        .expect("memory delete denied");
    assert_json_error(
        &denied_delete,
        3,
        "ADMIN_WRITES_DISABLED",
        "memory delete without admin flag",
    );

    let updated = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "memory",
                "update",
                "--record-id",
                &cli_record,
                "--expected-revision",
                "1",
                "--idempotency-key",
                "mem-up-1",
                "--content-json",
                r#"{"text":"updated memory text"}"#,
            ])
            .output()
            .expect("memory update"),
        "memory update",
    );
    assert_eq!(updated["status"], "committed");
    assert_eq!(updated["result"]["revision"], 2);

    let stale = bin()
        .envs(base_env)
        .args([
            "--allow-admin-writes",
            "--json",
            "memory",
            "update",
            "--record-id",
            &cli_record,
            "--expected-revision",
            "1",
            "--idempotency-key",
            "mem-up-stale",
            "--content-json",
            r#"{"text":"stale"}"#,
        ])
        .output()
        .expect("memory update stale");
    assert_json_error(&stale, 5, "REVISION_CONFLICT", "memory update stale");

    let deleted = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "memory",
                "delete",
                "--record-id",
                &cli_record,
                "--expected-revision",
                "2",
                "--idempotency-key",
                "mem-del-1",
                "--reason",
                "cleanup",
            ])
            .output()
            .expect("memory delete"),
        "memory delete",
    );
    assert_eq!(deleted["status"], "committed");
    assert_eq!(deleted["result"]["tombstoned"], true);

    let delete_replay = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "memory",
                "delete",
                "--record-id",
                &cli_record,
                "--expected-revision",
                "2",
                "--idempotency-key",
                "mem-del-1",
                "--reason",
                "cleanup",
            ])
            .output()
            .expect("memory delete replay"),
        "memory delete replay",
    );
    assert_eq!(delete_replay["receipt_id"], deleted["receipt_id"]);

    let tools_list = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.to_owned();
    let denied_update_call = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "mind_memory_update",
            "arguments": {
                "record_id": mcp_record,
                "expected_revision": 1,
                "idempotency_key": "mcp-up-denied",
                "content": {"text": "denied"}
            }
        }
    })
    .to_string();
    let denied_delete_call = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "mind_memory_delete",
            "arguments": {
                "record_id": mcp_record,
                "expected_revision": 1,
                "idempotency_key": "mcp-del-denied"
            }
        }
    })
    .to_string();
    let denied = run_mcp_session(
        &seeded.root,
        &seeded.mind_id,
        false,
        &[&tools_list, &denied_update_call, &denied_delete_call],
    );
    let listed: Vec<&str> = denied[0]["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    assert!(!listed.contains(&"mind_memory_update"));
    assert!(!listed.contains(&"mind_memory_delete"));
    for resp in &denied[1..=2] {
        assert_eq!(resp["result"]["isError"], true);
        assert_eq!(
            parse_tool_payload(resp, "denied memory admin tool")["code"],
            "ADMIN_WRITES_DISABLED"
        );
    }

    let admin_update_call = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "mind_memory_update",
            "arguments": {
                "record_id": mcp_record,
                "expected_revision": 1,
                "idempotency_key": "mcp-up-1",
                "content": {"text": "mcp updated text"}
            }
        }
    })
    .to_string();
    let admin_delete_call = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "mind_memory_delete",
            "arguments": {
                "record_id": mcp_record,
                "expected_revision": 2,
                "idempotency_key": "mcp-del-1",
                "reason": "mcp cleanup"
            }
        }
    })
    .to_string();
    let admin = run_mcp_session(
        &seeded.root,
        &seeded.mind_id,
        true,
        &[&admin_update_call, &admin_delete_call],
    );
    assert_eq!(admin[0]["result"]["isError"], false, "update: {}", admin[0]);
    let mcp_updated = parse_tool_payload(&admin[0], "mind_memory_update");
    assert_eq!(mcp_updated["status"], "committed");
    assert_eq!(mcp_updated["result"]["revision"], 2);
    assert_eq!(admin[1]["result"]["isError"], false, "delete: {}", admin[1]);
    let mcp_deleted = parse_tool_payload(&admin[1], "mind_memory_delete");
    assert_eq!(mcp_deleted["status"], "committed");
    assert_eq!(mcp_deleted["result"]["tombstoned"], true);
}

#[test]
fn capture_typed_provenance_conversation_ref_and_manual_note() {
    let seeded = seed_authority();
    let base_env = [
        ("MINDCORE_AUTHORITY_ROOT", seeded.root.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_MIND_ID", seeded.mind_id.as_str()),
        ("MINDCORE_PRINCIPAL_ID", OWNER),
        ("MINDCORE_MODE", "auto"),
    ];

    let conv_capture = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "conversation provenance fact",
                "--idempotency-key",
                "cap-conv-1",
                "--source-kind",
                "conversation_ref",
                "--source-ref",
                "conv_42:turn_7:msg_3",
                "--json",
            ])
            .output()
            .expect("capture conversation_ref colon form"),
        "capture conversation_ref colon form",
    );
    let conv_candidate = conv_capture["response"]["result"]["candidate_ids"][0]
        .as_str()
        .expect("conversation candidate_id")
        .to_owned();

    let conv_json_ref = json!({
        "conversation_id": "conv_json",
        "turn_id": "turn_1",
        "message_id": "msg_1"
    })
    .to_string();
    parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "conversation json provenance fact",
                "--idempotency-key",
                "cap-conv-json-1",
                "--source-kind",
                "conversation_ref",
                "--source-ref",
                &conv_json_ref,
                "--json",
            ])
            .output()
            .expect("capture conversation_ref JSON form"),
        "capture conversation_ref JSON form",
    );

    parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "manual note provenance fact",
                "--idempotency-key",
                "cap-manual-1",
                "--source-kind",
                "manual_note",
                "--source-ref",
                "operator_7:reviewed: gate stays closed",
                "--json",
            ])
            .output()
            .expect("capture manual_note colon form"),
        "capture manual_note colon form",
    );

    let mixed_source = bin()
        .envs(base_env)
        .args([
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "mixed provenance",
            "--idempotency-key",
            "cap-mix-source",
            "--source-kind",
            "conversation_ref",
            "--source-ref",
            "conv_42:turn_7:msg_3",
            "--source-id",
            DOC_ID,
            "--quote-span",
            r#"{"byte_start":0,"byte_end":4}"#,
            "--json",
        ])
        .output()
        .expect("capture mixed source");
    assert_json_error(
        &mixed_source,
        2,
        "INVALID_INPUT",
        "mixing conversation_ref with --source-id/--quote-span",
    );

    let mixed_quote = bin()
        .envs(base_env)
        .args([
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "mixed quote span",
            "--idempotency-key",
            "cap-mix-quote",
            "--source-kind",
            "manual_note",
            "--source-ref",
            "operator_7:note",
            "--quote-span",
            r#"{"byte_start":0,"byte_end":4}"#,
            "--json",
        ])
        .output()
        .expect("capture mixed manual note quote span");
    assert_json_error(
        &mixed_quote,
        2,
        "INVALID_INPUT",
        "mixing manual_note with --quote-span",
    );

    let missing_ref = bin()
        .envs(base_env)
        .args([
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "missing source ref",
            "--idempotency-key",
            "cap-missing-ref",
            "--source-kind",
            "conversation_ref",
            "--json",
        ])
        .output()
        .expect("capture missing source_ref");
    assert_json_error(
        &missing_ref,
        2,
        "INVALID_INPUT",
        "conversation_ref without --source-ref",
    );

    let typed_extensions = json!({
        "mindcore": {
            "provenance_kind": "manual_note",
            "author_id": "ext_author",
            "note": "via extensions"
        }
    })
    .to_string();
    parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "typed extensions pass-through",
                "--idempotency-key",
                "cap-ext-typed-1",
                "--extensions-json",
                &typed_extensions,
                "--json",
            ])
            .output()
            .expect("capture typed extensions pass-through"),
        "capture typed extensions pass-through",
    );

    let bad_typed_extensions = json!({
        "mindcore": {
            "provenance_kind": "conversation_ref",
            "conversation_id": "c",
            "turn_id": "t",
            "message_id": "m",
            "byte_start": 0
        }
    })
    .to_string();
    let refused_extensions = bin()
        .envs(base_env)
        .args([
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "typed extensions with byte span",
            "--idempotency-key",
            "cap-ext-typed-bad",
            "--extensions-json",
            &bad_typed_extensions,
            "--json",
        ])
        .output()
        .expect("capture typed extensions with byte span");
    assert_json_error(
        &refused_extensions,
        2,
        "INVALID_INPUT",
        "typed extensions with byte member",
    );

    let incomplete_document_extensions = json!({
        "mindcore": { "source_id": DOC_ID }
    })
    .to_string();
    let refused_document = bin()
        .envs(base_env)
        .args([
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "document span missing quote span",
            "--idempotency-key",
            "cap-doc-incomplete",
            "--extensions-json",
            &incomplete_document_extensions,
            "--json",
        ])
        .output()
        .expect("capture document span missing quote_span");
    assert_json_error(
        &refused_document,
        2,
        "INVALID_INPUT",
        "document_span missing quote_span",
    );

    let promoted = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "--allow-admin-writes",
                "--json",
                "review",
                "--candidate-id",
                &conv_candidate,
                "--decision-json",
                r#"{"action":"promote"}"#,
                "--idempotency-key",
                "rev-conv-1",
            ])
            .output()
            .expect("review conversation candidate"),
        "review conversation candidate",
    );
    let conv_record_id = promoted["response"]["result"]["record_ids"][0]
        .as_str()
        .expect("conversation record_id")
        .to_owned();

    let recalled = parse_json_stdout(
        &bin()
            .envs(base_env)
            .args(["recall", "--subject", SUBJECT, "--json"])
            .output()
            .expect("recall conversation record"),
        "recall conversation record",
    );
    let records = recalled["records"]
        .as_array()
        .or_else(|| recalled["result"]["records"].as_array())
        .expect("recall records array");
    let found = records
        .iter()
        .find(|record| record["record_id"] == conv_record_id.as_str())
        .unwrap_or_else(|| panic!("record {conv_record_id} missing from recall: {recalled}"));
    let anchor = &found["provenance"]["anchors"][0];
    assert_eq!(anchor["source_id"], "conversation:conv_42");
    assert_eq!(
        anchor["extensions"]["mindcore"]["provenance_kind"],
        "conversation_ref"
    );
    assert_eq!(
        anchor["extensions"]["mindcore"]["conversation_id"],
        "conv_42"
    );
    assert_eq!(anchor["extensions"]["mindcore"]["turn_id"], "turn_7");
    assert_eq!(anchor["extensions"]["mindcore"]["message_id"], "msg_3");
    assert!(anchor.get("span").is_none(), "no fabricated span: {anchor}");
    assert!(
        anchor.get("byte_start").is_none(),
        "no fabricated byte_start: {anchor}"
    );
    assert!(
        anchor.get("byte_end").is_none(),
        "no fabricated byte_end: {anchor}"
    );

    let mcp_conv = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "mind_capture",
            "arguments": {
                "subject": SUBJECT,
                "content": "mcp conversation provenance",
                "idempotency_key": "mcp-cap-conv-1",
                "source_kind": "conversation_ref",
                "source_ref": "conv_mcp:turn_1:msg_1"
            }
        }
    })
    .to_string();
    let mcp_manual = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "mind_capture",
            "arguments": {
                "subject": SUBJECT,
                "content": "mcp manual note provenance",
                "idempotency_key": "mcp-cap-manual-1",
                "source_kind": "manual_note",
                "source_ref": "mcp_author:note: with colon"
            }
        }
    })
    .to_string();
    let mcp_mixed = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "mind_capture",
            "arguments": {
                "subject": SUBJECT,
                "content": "mcp mixed provenance",
                "idempotency_key": "mcp-cap-mix-1",
                "source_kind": "conversation_ref",
                "source_ref": "conv_mcp:turn_1:msg_1",
                "extensions": {
                    "mindcore": {
                        "source_id": DOC_ID,
                        "quote_span": {"byte_start": 0, "byte_end": 4}
                    }
                }
            }
        }
    })
    .to_string();
    let responses = run_mcp_session(
        &seeded.root,
        &seeded.mind_id,
        false,
        &[&mcp_conv, &mcp_manual, &mcp_mixed],
    );
    assert_eq!(
        responses[0]["result"]["isError"], false,
        "conv: {}",
        responses[0]
    );
    assert_eq!(
        parse_tool_payload(&responses[0], "mind_capture conversation_ref")["replayed"],
        false
    );
    assert_eq!(
        responses[1]["result"]["isError"], false,
        "manual: {}",
        responses[1]
    );
    assert_eq!(
        parse_tool_payload(&responses[1], "mind_capture manual_note")["replayed"],
        false
    );
    assert_eq!(
        responses[2]["result"]["isError"], true,
        "mixed: {}",
        responses[2]
    );
    assert_eq!(
        parse_tool_payload(&responses[2], "mind_capture mixed")["code"],
        "INVALID_INPUT"
    );
}

#[test]
fn capture_provenance_members_without_source_ref_cli_and_mcp() {
    let seeded = seed_authority();
    let base_env = [
        ("MINDCORE_AUTHORITY_ROOT", seeded.root.to_str().unwrap()),
        ("MINDCORE_TENANT", TENANT),
        ("MINDCORE_MIND_ID", seeded.mind_id.as_str()),
        ("MINDCORE_PRINCIPAL_ID", OWNER),
        ("MINDCORE_MODE", "auto"),
    ];

    let conv_extensions = json!({
        "mindcore": {
            "provenance_kind": "conversation_ref",
            "conversation_id": "conv_ext",
            "turn_id": "turn_ext",
            "message_id": "msg_ext"
        }
    })
    .to_string();
    parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "member-only conversation provenance",
                "--idempotency-key",
                "cap-members-conv-1",
                "--source-kind",
                "conversation_ref",
                "--extensions-json",
                &conv_extensions,
                "--json",
            ])
            .output()
            .expect("capture conversation_ref member-only extensions"),
        "capture conversation_ref member-only extensions",
    );

    let manual_extensions = json!({
        "mindcore": {
            "provenance_kind": "manual_note",
            "author_id": "ext_author",
            "note": "member-only note"
        }
    })
    .to_string();
    parse_json_stdout(
        &bin()
            .envs(base_env)
            .args([
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "member-only manual note provenance",
                "--idempotency-key",
                "cap-members-manual-1",
                "--source-kind",
                "manual_note",
                "--extensions-json",
                &manual_extensions,
                "--json",
            ])
            .output()
            .expect("capture manual_note member-only extensions"),
        "capture manual_note member-only extensions",
    );

    let conflicting_extensions = json!({
        "mindcore": {
            "provenance_kind": "manual_note",
            "author_id": "ext_author",
            "note": "conflicting kind"
        }
    })
    .to_string();
    let conflict = bin()
        .envs(base_env)
        .args([
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "conflicting provenance kind",
            "--idempotency-key",
            "cap-kind-conflict-1",
            "--source-kind",
            "conversation_ref",
            "--extensions-json",
            &conflicting_extensions,
            "--json",
        ])
        .output()
        .expect("capture conflicting provenance_kind");
    assert_json_error(
        &conflict,
        2,
        "INVALID_INPUT",
        "conflicting provenance_kind without source_ref",
    );

    let conflict_with_ref = bin()
        .envs(base_env)
        .args([
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "conflicting provenance kind with ref",
            "--idempotency-key",
            "cap-kind-conflict-2",
            "--source-kind",
            "conversation_ref",
            "--source-ref",
            "conv_42:turn_7:msg_3",
            "--extensions-json",
            &conflicting_extensions,
            "--json",
        ])
        .output()
        .expect("capture conflicting provenance_kind with source_ref");
    assert_json_error(
        &conflict_with_ref,
        2,
        "INVALID_INPUT",
        "conflicting provenance_kind with source_ref",
    );

    let incomplete_extensions = json!({
        "mindcore": {
            "provenance_kind": "conversation_ref",
            "conversation_id": "conv_ext"
        }
    })
    .to_string();
    let incomplete = bin()
        .envs(base_env)
        .args([
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "incomplete member-only provenance",
            "--idempotency-key",
            "cap-members-incomplete-1",
            "--source-kind",
            "conversation_ref",
            "--extensions-json",
            &incomplete_extensions,
            "--json",
        ])
        .output()
        .expect("capture incomplete member-only provenance");
    assert_json_error(
        &incomplete,
        2,
        "INVALID_INPUT",
        "conversation_ref incomplete extensions without source_ref",
    );

    let mcp_members = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "mind_capture",
            "arguments": {
                "subject": SUBJECT,
                "content": "mcp member-only provenance",
                "idempotency_key": "mcp-cap-members-1",
                "source_kind": "conversation_ref",
                "extensions": {
                    "mindcore": {
                        "provenance_kind": "conversation_ref",
                        "conversation_id": "conv_mcp_ext",
                        "turn_id": "turn_mcp_ext",
                        "message_id": "msg_mcp_ext"
                    }
                }
            }
        }
    })
    .to_string();
    let mcp_conflict = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "mind_capture",
            "arguments": {
                "subject": SUBJECT,
                "content": "mcp conflicting provenance",
                "idempotency_key": "mcp-cap-conflict-1",
                "source_kind": "conversation_ref",
                "extensions": {
                    "mindcore": {
                        "provenance_kind": "manual_note",
                        "author_id": "mcp_author",
                        "note": "conflicting"
                    }
                }
            }
        }
    })
    .to_string();
    let responses = run_mcp_session(
        &seeded.root,
        &seeded.mind_id,
        false,
        &[&mcp_members, &mcp_conflict],
    );
    assert_eq!(
        responses[0]["result"]["isError"], false,
        "members: {}",
        responses[0]
    );
    assert_eq!(
        parse_tool_payload(&responses[0], "mind_capture member-only provenance")["replayed"],
        false
    );
    assert_eq!(
        responses[1]["result"]["isError"], true,
        "conflict: {}",
        responses[1]
    );
    assert_eq!(
        parse_tool_payload(&responses[1], "mind_capture conflicting provenance")["code"],
        "INVALID_INPUT"
    );
}

fn cli_base_env(seeded: &SeededAuthority) -> Vec<(&'static str, String)> {
    vec![
        (
            "MINDCORE_AUTHORITY_ROOT",
            seeded.root.to_string_lossy().into_owned(),
        ),
        ("MINDCORE_TENANT", TENANT.to_owned()),
        ("MINDCORE_MIND_ID", seeded.mind_id.clone()),
        ("MINDCORE_PRINCIPAL_ID", OWNER.to_owned()),
        ("MINDCORE_MODE", "auto".to_owned()),
    ]
}

fn assert_write_lint_failed(output: &std::process::Output, ctx: &str) -> Value {
    assert_json_error(output, 2, "WRITE_LINT_FAILED", ctx);
    let err: Value =
        serde_json::from_slice(&output.stderr).expect("write lint failure JSON stderr");
    let details = err.get("details").expect("write lint details");
    assert_eq!(
        details["code"].as_str(),
        Some("WRITE_LINT_FAILED"),
        "{ctx}: details.code: {details}"
    );
    let violations = details["violations"]
        .as_array()
        .unwrap_or_else(|| panic!("{ctx}: missing details.violations: {details}"));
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
    err
}

fn assert_mcp_write_lint_failed(resp: &Value, ctx: &str) -> Value {
    assert_eq!(
        resp["result"]["isError"], true,
        "{ctx}: expected isError true: {resp}"
    );
    let payload = parse_tool_payload(resp, ctx);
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

fn knowledge_entry_value(entry_id: &str, canonical_name: &str, summary: &str) -> Value {
    json!({
        "entry_id": entry_id,
        "entry_type": "fact",
        "canonical_name": canonical_name,
        "status": "confirmed",
        "schema_version": 1,
        "revision": 1,
        "body": { "summary": summary },
        "extensions": {},
        "modules": {},
        "source_anchor": {
            "schema_version": 1,
            "source_id": "spec.policy",
            "extensions": { "mindcore": {} }
        }
    })
}

fn belief_record_value(evidence: Value, statement: &str, record_id: &str) -> Value {
    json!({
        "kind": "belief",
        "order": 1,
        "record_id": record_id,
        "holder": {
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": "ke_carrier",
        },
        "target": {
            "carrier": {
                "kind": "knowledge_entry",
                "namespace": "mindcore",
                "id": "ke_carrier",
            },
            "target_id": format!("prop_{record_id}"),
            "kind": "proposition",
            "text": statement,
        },
        "assessor": {
            "kind": "principal",
            "namespace": "mindcore",
            "id": OWNER,
        },
        "assessor_role": "holder_self_report",
        "basis": { "kind": "evidence", "evidence": evidence },
        "assessment_context": { "context_id": "ctx_cli" },
        "assessed_at": "2026-12-30T00:00:00Z",
        "effective_at": "2026-12-30T00:00:00Z",
        "view": "current",
        "q": {
            "value": 0.8,
            "assertion": "belief_attribution",
            "method": "two_witness_reports",
            "calibration": "uncalibrated",
        },
        "extensions": {},
    })
}

#[test]
fn write_lint_failures_surface_top_level_code_for_cli_and_mcp() {
    let seeded = seed_authority();
    let env = cli_base_env(&seeded);

    // Secret capture -> top-level WRITE_LINT_FAILED, exit 2, violation with hint.
    let secret_capture = bin()
        .envs(env.clone())
        .args([
            "capture",
            "--subject",
            SUBJECT,
            "--content",
            "token ghp_1234567890abcdef",
            "--idempotency-key",
            "wl-secret-capture",
            "--source-id",
            DOC_ID,
            "--quote-span",
            r#"{"byte_start":0,"byte_end":8}"#,
            "--json",
        ])
        .output()
        .expect("secret capture");
    let err = assert_write_lint_failed(&secret_capture, "secret capture");
    assert!(
        !err.to_string().contains("1234567890"),
        "secret must not be echoed: {err}"
    );
    let rules: Vec<&str> = err["details"]["violations"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["rule"].as_str())
        .collect();
    assert!(rules.contains(&"secret_leak"), "rules: {rules:?}");

    // Secret knowledge put -> top-level WRITE_LINT_FAILED.
    let secret_entry =
        knowledge_entry_value("ke.secret", "Secret Entry", "token ghp_1234567890abcdef")
            .to_string();
    let secret_put = bin()
        .envs(env.clone())
        .args([
            "--allow-admin-writes",
            "--json",
            "knowledge",
            "put",
            "--entry-json",
            &secret_entry,
            "--idempotency-key",
            "wl-secret-put",
        ])
        .output()
        .expect("secret knowledge put");
    assert_write_lint_failed(&secret_put, "secret knowledge put");

    // Source write with secret -> top-level WRITE_LINT_FAILED.
    let secret_doc = bin()
        .envs(env.clone())
        .args([
            "--allow-admin-writes",
            "--json",
            "source",
            "write",
            "--entry-id",
            "spec.secret",
            "--text",
            "token ghp_1234567890abcdef",
            "--request-id",
            "wl-secret-doc",
        ])
        .output()
        .expect("secret source write");
    assert_write_lint_failed(&secret_doc, "secret source write");

    // Memory update with secret content -> top-level WRITE_LINT_FAILED.
    let captured = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args([
                "--allow-admin-writes",
                "--json",
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "memory record for lint update",
                "--idempotency-key",
                "wl-update-seed",
                "--source-id",
                DOC_ID,
                "--quote-span",
                r#"{"byte_start":0,"byte_end":8}"#,
                "--auto-promote",
            ])
            .output()
            .expect("seed record"),
        "seed record",
    );
    let record_id = captured["promotions"][0]["response"]["result"]["record_ids"][0]
        .as_str()
        .expect("record_id")
        .to_owned();
    let secret_update = bin()
        .envs(env.clone())
        .args([
            "--allow-admin-writes",
            "--json",
            "memory",
            "update",
            "--record-id",
            &record_id,
            "--expected-revision",
            "1",
            "--idempotency-key",
            "wl-secret-update",
            "--content-json",
            r#"{"text":"token ghp_1234567890abcdef"}"#,
        ])
        .output()
        .expect("secret memory update");
    assert_write_lint_failed(&secret_update, "secret memory update");

    // MCP capture with secret -> tool error with top-level WRITE_LINT_FAILED.
    let mcp_secret = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "mind_capture",
            "arguments": {
                "subject": SUBJECT,
                "content": "token ghp_1234567890abcdef",
                "idempotency_key": "wl-mcp-secret-capture",
                "extensions": {
                    "mindcore": {
                        "source_id": DOC_ID,
                        "quote_span": { "byte_start": 0, "byte_end": 8 }
                    }
                }
            }
        }
    })
    .to_string();
    let responses = run_mcp_session(&seeded.root, &seeded.mind_id, false, &[&mcp_secret]);
    assert_mcp_write_lint_failed(&responses[0], "mcp secret capture");
}

#[test]
fn lint_write_cli_dry_run_and_mcp_are_read_only() {
    let seeded = seed_authority();
    let env = cli_base_env(&seeded);

    // lint-write valid knowledge -> ok true, no write.
    let valid_entry = knowledge_entry_value(
        "ke.lint-valid",
        "Lint Valid",
        "a valid summary for the lint precheck",
    )
    .to_string();
    let report = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args([
                "--json",
                "lint-write",
                "--kind",
                "knowledge",
                "--entry-json",
                &valid_entry,
            ])
            .output()
            .expect("lint-write valid knowledge"),
        "lint-write valid knowledge",
    );
    assert_eq!(report, json!({ "ok": true, "violations": [] }));

    // lint-write invalid knowledge -> WRITE_LINT_FAILED with violations.
    let secret_entry = knowledge_entry_value(
        "ke.lint-secret",
        "Lint Secret",
        "token ghp_1234567890abcdef",
    )
    .to_string();
    let failed = bin()
        .envs(env.clone())
        .args([
            "--json",
            "lint-write",
            "--kind",
            "knowledge",
            "--entry-json",
            &secret_entry,
        ])
        .output()
        .expect("lint-write invalid knowledge");
    assert_write_lint_failed(&failed, "lint-write invalid knowledge");

    // lint-write document valid / secret.
    let doc_report = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args([
                "--json",
                "lint-write",
                "--kind",
                "document",
                "--text",
                "# Policy\n\nConcurrent WAL reads stay lock-free.\n",
            ])
            .output()
            .expect("lint-write document"),
        "lint-write document",
    );
    assert_eq!(doc_report, json!({ "ok": true, "violations": [] }));

    // lint-write memory with extensions.
    let memory_report = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args([
                "--json",
                "lint-write",
                "--kind",
                "memory",
                "--subject",
                SUBJECT,
                "--content-json",
                r#"{"text":"The gate closes at dusk."}"#,
                "--extensions-json",
                &json!({
                    "mindcore": {
                        "source_id": DOC_ID,
                        "quote_span": { "byte_start": 0, "byte_end": 8 }
                    }
                })
                .to_string(),
            ])
            .output()
            .expect("lint-write memory"),
        "lint-write memory",
    );
    assert_eq!(memory_report, json!({ "ok": true, "violations": [] }));

    // Nothing was written: knowledge list does not include lint entries, and spec.secret absent.
    let list = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args(["knowledge", "list", "--json"])
            .output()
            .expect("knowledge list"),
        "knowledge list",
    );
    assert!(
        list["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["entry_id"] != "ke.lint-valid"
                && entry["entry_id"] != "ke.lint-secret")
    );
    let source_read = bin()
        .envs(env.clone())
        .args(["source", "read", "--entry-id", "spec.secret", "--json"])
        .output()
        .expect("source read spec.secret");
    assert_json_error(&source_read, 4, "NOT_FOUND", "spec.secret absent");

    // capture --dry-run needs no admin flag and writes nothing.
    let dry_run = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args([
                "--json",
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "dry-run capture must not write",
                "--idempotency-key",
                "wl-dry-capture",
                "--source-id",
                DOC_ID,
                "--quote-span",
                r#"{"byte_start":0,"byte_end":8}"#,
                "--dry-run",
            ])
            .output()
            .expect("capture dry-run"),
        "capture dry-run",
    );
    assert_eq!(dry_run, json!({ "ok": true, "violations": [] }));
    let candidates = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args(["candidates", "list", "--subject", SUBJECT, "--json"])
            .output()
            .expect("candidates list after dry-run"),
        "candidates list after dry-run",
    );
    assert_eq!(
        candidates["candidates"]
            .as_array()
            .expect("candidates")
            .len(),
        0,
        "capture --dry-run must not write candidates: {candidates}"
    );

    // Admin write --dry-run still requires --allow-admin-writes first.
    let denied_dry_run = bin()
        .envs(env.clone())
        .args([
            "--json",
            "knowledge",
            "put",
            "--entry-json",
            &valid_entry,
            "--idempotency-key",
            "wl-dry-put",
            "--dry-run",
        ])
        .output()
        .expect("knowledge put dry-run without admin");
    assert_json_error(
        &denied_dry_run,
        3,
        "ADMIN_WRITES_DISABLED",
        "knowledge put --dry-run admin gate",
    );

    // knowledge put --dry-run with admin flag writes nothing.
    let put_dry = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args([
                "--allow-admin-writes",
                "--json",
                "knowledge",
                "put",
                "--entry-json",
                &valid_entry,
                "--idempotency-key",
                "wl-dry-put",
                "--dry-run",
            ])
            .output()
            .expect("knowledge put dry-run"),
        "knowledge put dry-run",
    );
    assert_eq!(put_dry, json!({ "ok": true, "violations": [] }));
    let get_after_dry = bin()
        .envs(env.clone())
        .args(["knowledge", "get", "--entry-id", "ke.lint-valid", "--json"])
        .output()
        .expect("knowledge get after dry-run");
    assert_json_error(
        &get_after_dry,
        4,
        "KNOWLEDGE_ENTRY_NOT_FOUND",
        "knowledge put --dry-run must not write",
    );

    // source write --dry-run writes nothing and reports the same lint rules.
    let doc_dry = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args([
                "--allow-admin-writes",
                "--json",
                "source",
                "write",
                "--entry-id",
                "spec.lint-dry",
                "--text",
                "# Dry Run\n\nNothing is written by a dry run.\n",
                "--request-id",
                "wl-doc-dry",
                "--dry-run",
            ])
            .output()
            .expect("source write dry-run"),
        "source write dry-run",
    );
    assert_eq!(doc_dry, json!({ "ok": true, "violations": [] }));
    let read_after_dry = bin()
        .envs(env.clone())
        .args(["source", "read", "--entry-id", "spec.lint-dry", "--json"])
        .output()
        .expect("source read after dry-run");
    assert_json_error(
        &read_after_dry,
        4,
        "NOT_FOUND",
        "source write --dry-run must not write",
    );

    // memory update --dry-run writes nothing (record revision stays 1).
    let seeded_update = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args([
                "--allow-admin-writes",
                "--json",
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "memory record for dry-run update",
                "--idempotency-key",
                "wl-update-dry-seed",
                "--source-id",
                DOC_ID,
                "--quote-span",
                r#"{"byte_start":0,"byte_end":8}"#,
                "--auto-promote",
            ])
            .output()
            .expect("seed update record"),
        "seed update record",
    );
    let update_record_id = seeded_update["promotions"][0]["response"]["result"]["record_ids"][0]
        .as_str()
        .expect("record_id")
        .to_owned();
    let update_dry = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args([
                "--allow-admin-writes",
                "--json",
                "memory",
                "update",
                "--record-id",
                &update_record_id,
                "--expected-revision",
                "1",
                "--idempotency-key",
                "wl-dry-update",
                "--content-json",
                r#"{"text":"dry run replacement"}"#,
                "--dry-run",
            ])
            .output()
            .expect("memory update dry-run"),
        "memory update dry-run",
    );
    assert_eq!(update_dry, json!({ "ok": true, "violations": [] }));
    let update_after = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args([
                "--allow-admin-writes",
                "--json",
                "memory",
                "update",
                "--record-id",
                &update_record_id,
                "--expected-revision",
                "1",
                "--idempotency-key",
                "wl-dry-update-real",
                "--content-json",
                r#"{"text":"real replacement"}"#,
            ])
            .output()
            .expect("memory update after dry-run"),
        "memory update after dry-run",
    );
    assert_eq!(
        update_after["status"], "committed",
        "memory update --dry-run must not advance revision: {update_after}"
    );

    // MCP mind_lint_write is exposed by default, read-only, and returns WRITE_LINT_FAILED.
    let mcp_valid = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "mind_lint_write",
            "arguments": {
                "kind": "knowledge",
                "entry": knowledge_entry_value(
                    "ke.lint-mcp",
                    "Lint MCP",
                    "a valid MCP summary for the lint precheck",
                )
            }
        }
    })
    .to_string();
    let mcp_invalid = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "mind_lint_write",
            "arguments": {
                "kind": "memory",
                "subject": SUBJECT,
                "content": { "text": "token ghp_1234567890abcdef" },
                "extensions": {
                    "mindcore": {
                        "source_id": DOC_ID,
                        "quote_span": { "byte_start": 0, "byte_end": 8 }
                    }
                }
            }
        }
    })
    .to_string();
    let listed = r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#;
    let responses = run_mcp_session(
        &seeded.root,
        &seeded.mind_id,
        false,
        &[listed, &mcp_valid, &mcp_invalid],
    );
    let listed_names: Vec<&str> = responses[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(listed_names.contains(&"mind_lint_write"));
    assert_eq!(responses[1]["result"]["isError"], false);
    assert_eq!(
        parse_tool_payload(&responses[1], "mind_lint_write valid"),
        json!({ "ok": true, "violations": [] })
    );
    assert_mcp_write_lint_failed(&responses[2], "mind_lint_write secret");
}

#[test]
fn cognition_append_cli_and_mcp_gate_validate_and_replay() {
    let seeded = seed_authority();
    let env = cli_base_env(&seeded);

    // Seed a live knowledge entry as citable evidence.
    let evidence_entry =
        knowledge_entry_value("ke.evidence", "Evidence Entry", "the gate closes at dusk")
            .to_string();
    parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args([
                "--allow-admin-writes",
                "--json",
                "knowledge",
                "put",
                "--entry-json",
                &evidence_entry,
                "--idempotency-key",
                "cog-ke-evidence",
            ])
            .output()
            .expect("seed knowledge evidence"),
        "seed knowledge evidence",
    );

    let record = belief_record_value(
        json!([{
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": "ke.evidence"
        }]),
        "the gate closes at dusk",
        "cog_gate_dusk",
    );
    let record_json = record.to_string();

    // Admin gate: without --allow-admin-writes -> exit 3.
    let denied = bin()
        .envs(env.clone())
        .args([
            "--json",
            "cognition",
            "append",
            "--record-json",
            &record_json,
            "--expected-carrier-revision",
            "1",
            "--idempotency-key",
            "cog-cli-1",
        ])
        .output()
        .expect("cognition append denied");
    assert_json_error(
        &denied,
        3,
        "ADMIN_WRITES_DISABLED",
        "cognition append admin gate",
    );

    // Valid append.
    let appended = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args([
                "--allow-admin-writes",
                "--json",
                "cognition",
                "append",
                "--record-json",
                &record_json,
                "--expected-carrier-revision",
                "1",
                "--idempotency-key",
                "cog-cli-1",
            ])
            .output()
            .expect("cognition append"),
        "cognition append",
    );
    assert_eq!(appended["record_id"], "cog_gate_dusk");
    assert_eq!(appended["carrier_revision"], 2);
    assert_eq!(appended["append_seq"], 1);
    assert_eq!(appended["replayed"], false);
    assert!(appended["receipt"]["receipt_id"].is_string());

    // Replay returns the recorded outcome.
    let replay = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args([
                "--allow-admin-writes",
                "--json",
                "cognition",
                "append",
                "--record-json",
                &record_json,
                "--expected-carrier-revision",
                "1",
                "--idempotency-key",
                "cog-cli-1",
            ])
            .output()
            .expect("cognition append replay"),
        "cognition append replay",
    );
    assert_eq!(replay["replayed"], true);
    assert_eq!(
        replay["receipt"]["receipt_id"],
        appended["receipt"]["receipt_id"]
    );
    assert_eq!(replay["carrier_revision"], 2);

    // Read behavior preserved: cognition shows the appended record.
    let read = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args(["cognition", "--json"])
            .output()
            .expect("cognition read"),
        "cognition read",
    );
    assert_eq!(read["carrier_revision"], 2);
    assert_eq!(read["records"][0]["record_id"], "cog_gate_dusk");

    // Fabricated evidence refusal -> top-level WRITE_LINT_FAILED.
    let fabricated = belief_record_value(
        json!([{
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": "ke.does-not-exist"
        }]),
        "a fabricated claim",
        "cog_fabricated",
    )
    .to_string();
    let refused = bin()
        .envs(env.clone())
        .args([
            "--allow-admin-writes",
            "--json",
            "cognition",
            "append",
            "--record-json",
            &fabricated,
            "--expected-carrier-revision",
            "2",
            "--idempotency-key",
            "cog-cli-fabricated",
        ])
        .output()
        .expect("cognition append fabricated");
    let err = assert_write_lint_failed(&refused, "cognition fabricated evidence");
    assert!(err["details"]["violations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["rule"] == "evidence_unavailable"));

    // Secret refusal -> top-level WRITE_LINT_FAILED.
    let secret = belief_record_value(
        json!([{
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": "ke.evidence"
        }]),
        "token ghp_1234567890abcdef",
        "cog_secret",
    )
    .to_string();
    let refused_secret = bin()
        .envs(env.clone())
        .args([
            "--allow-admin-writes",
            "--json",
            "cognition",
            "append",
            "--record-json",
            &secret,
            "--expected-carrier-revision",
            "2",
            "--idempotency-key",
            "cog-cli-secret",
        ])
        .output()
        .expect("cognition append secret");
    let secret_err = assert_write_lint_failed(&refused_secret, "cognition secret");
    assert!(!secret_err.to_string().contains("1234567890"));

    // cognition append --dry-run writes nothing.
    let dry_record = belief_record_value(
        json!([{
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": "ke.evidence"
        }]),
        "the gate stays dry",
        "cog_dry",
    )
    .to_string();
    let dry_report = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args([
                "--allow-admin-writes",
                "--json",
                "cognition",
                "append",
                "--record-json",
                &dry_record,
                "--expected-carrier-revision",
                "2",
                "--idempotency-key",
                "cog-cli-dry",
                "--dry-run",
            ])
            .output()
            .expect("cognition append dry-run"),
        "cognition append dry-run",
    );
    assert_eq!(dry_report, json!({ "ok": true, "violations": [] }));
    let read_after_dry = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args(["cognition", "--json"])
            .output()
            .expect("cognition read after dry-run"),
        "cognition read after dry-run",
    );
    assert_eq!(read_after_dry["records"].as_array().unwrap().len(), 1);

    // MCP mind_cognition_append: hidden and refused without admin flag.
    let mcp_record = belief_record_value(
        json!([{
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": "ke.evidence"
        }]),
        "mcp appended belief",
        "cog_mcp_belief",
    );
    let denied_call = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "mind_cognition_append",
            "arguments": {
                "record": mcp_record,
                "expected_carrier_revision": 2,
                "idempotency_key": "cog-mcp-denied"
            }
        }
    })
    .to_string();
    let denied_resps = run_mcp_session(
        &seeded.root,
        &seeded.mind_id,
        false,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
            &denied_call,
        ],
    );
    let default_tools: Vec<&str> = denied_resps[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(!default_tools.contains(&"mind_cognition_append"));
    assert_eq!(denied_resps[1]["result"]["isError"], true);
    assert_eq!(
        parse_tool_payload(&denied_resps[1], "mind_cognition_append denied")["code"],
        "ADMIN_WRITES_DISABLED"
    );

    // MCP valid append with admin flag + replay.
    let valid_call = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "mind_cognition_append",
            "arguments": {
                "record": mcp_record,
                "expected_carrier_revision": 2,
                "idempotency_key": "cog-mcp-valid"
            }
        }
    })
    .to_string();
    let admin_resps = run_mcp_session(
        &seeded.root,
        &seeded.mind_id,
        true,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
            &valid_call,
            &valid_call,
        ],
    );
    let admin_tools: Vec<&str> = admin_resps[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(admin_tools.contains(&"mind_cognition_append"));
    assert_eq!(admin_resps[1]["result"]["isError"], false);
    let mcp_appended = parse_tool_payload(&admin_resps[1], "mind_cognition_append valid");
    assert_eq!(mcp_appended["record_id"], "cog_mcp_belief");
    assert_eq!(mcp_appended["carrier_revision"], 3);
    assert_eq!(mcp_appended["replayed"], false);
    // Replay with id 2 on existing record would conflict because carrier revision changed?
    // Same key + same digest replays the recorded outcome regardless of current revision.
    let mcp_replay = parse_tool_payload(&admin_resps[2], "mind_cognition_append replay");
    assert_eq!(mcp_replay["replayed"], true);
    assert_eq!(
        mcp_replay["receipt"]["receipt_id"],
        mcp_appended["receipt"]["receipt_id"]
    );
}

#[test]
fn mcp_shorthand_matches_raw_and_rejects_mixing() {
    let seeded = seed_authority();
    let env = cli_base_env(&seeded);

    // --- mind_knowledge_put shorthand vs raw ---
    let raw_entry = knowledge_entry_value("ke.shorthand-raw", "Shorthand Raw", "raw summary body");
    let raw_put = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "mind_knowledge_put",
            "arguments": {
                "entry": raw_entry,
                "idempotency_key": "kp-raw-1"
            }
        }
    })
    .to_string();
    let shorthand_put = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "mind_knowledge_put",
            "arguments": {
                "canonical_name": "Shorthand Entry",
                "summary": "shorthand summary body",
                "text": "shorthand extra body",
                "entry_id": "ke.shorthand-1",
                "tags": ["policy", "gate"],
                "source_id": "spec.policy",
                "idempotency_key": "kp-short-1"
            }
        }
    })
    .to_string();
    let mixed_put = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "mind_knowledge_put",
            "arguments": {
                "entry": raw_entry,
                "summary": "mixed should fail",
                "idempotency_key": "kp-mix-1"
            }
        }
    })
    .to_string();
    let put_resps = run_mcp_session(
        &seeded.root,
        &seeded.mind_id,
        true,
        &[&raw_put, &shorthand_put, &mixed_put],
    );
    assert_eq!(put_resps[0]["result"]["isError"], false, "{}", put_resps[0]);
    assert_eq!(put_resps[1]["result"]["isError"], false, "{}", put_resps[1]);
    let raw_out = parse_tool_payload(&put_resps[0], "raw knowledge put");
    let short_out = parse_tool_payload(&put_resps[1], "shorthand knowledge put");
    assert_eq!(raw_out["entry"]["canonical_name"], "Shorthand Raw");
    assert_eq!(short_out["entry"]["canonical_name"], "Shorthand Entry");
    assert_eq!(
        short_out["entry"]["body"]["summary"],
        "shorthand summary body"
    );
    assert_eq!(
        short_out["entry"]["body"]["tags"],
        json!(["policy", "gate"])
    );
    assert_eq!(short_out["entry"]["entry_type"], "fact");
    assert_eq!(short_out["entry"]["status"], "confirmed");
    assert_eq!(
        short_out["entry"]["source_anchor"]["source_id"],
        "spec.policy"
    );
    assert_eq!(
        parse_tool_payload(&put_resps[2], "mixed knowledge put")["code"],
        "INVALID_INPUT"
    );

    // Deterministic shorthand entry_id when omitted: same key & name -> same id; replay idempotent.
    let auto_put = json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "mind_knowledge_put",
            "arguments": {
                "title": "Auto Id Entry",
                "summary": "auto id summary",
                "idempotency_key": "kp-auto-1"
            }
        }
    })
    .to_string();
    let auto_resps = run_mcp_session(&seeded.root, &seeded.mind_id, true, &[&auto_put, &auto_put]);
    let auto_first = parse_tool_payload(&auto_resps[0], "auto id put first");
    let auto_second = parse_tool_payload(&auto_resps[1], "auto id put replay");
    let auto_id = auto_first["entry"]["entry_id"]
        .as_str()
        .expect("auto entry_id");
    assert!(auto_id.starts_with("ke."), "auto entry_id: {auto_id}");
    assert_eq!(auto_second["entry"]["entry_id"], auto_id);
    assert_eq!(auto_second["replayed"], true);
    assert_eq!(
        auto_first["entry"]["source_anchor"]["source_id"],
        format!("manual:{auto_id}")
    );

    // --- mind_cognition_append shorthand vs raw ---
    let evidence_entry =
        knowledge_entry_value("ke.cog-evidence", "Cog Evidence", "the gate closes at dusk")
            .to_string();
    parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args([
                "--allow-admin-writes",
                "--json",
                "knowledge",
                "put",
                "--entry-json",
                &evidence_entry,
                "--idempotency-key",
                "cog-ke-short-evidence",
            ])
            .output()
            .expect("seed knowledge evidence"),
        "seed knowledge evidence",
    );
    let raw_record = belief_record_value(
        json!([{
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": "ke.cog-evidence"
        }]),
        "the gate closes at dusk",
        "cog_short_raw",
    );
    let raw_append = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "mind_cognition_append",
            "arguments": {
                "record": raw_record,
                "expected_carrier_revision": 1,
                "idempotency_key": "cog-raw-1"
            }
        }
    })
    .to_string();
    let shorthand_append = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "mind_cognition_append",
            "arguments": {
                "statement": "the gate closes at dusk",
                "evidence": [
                    "ke.cog-evidence"
                ],
                "record_id": "cog_short_1",
                "q_value": 0.8,
                "expected_carrier_revision": 2,
                "idempotency_key": "cog-short-1"
            }
        }
    })
    .to_string();
    let mixed_append = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "mind_cognition_append",
            "arguments": {
                "record": raw_record,
                "statement": "mixed",
                "expected_carrier_revision": 2,
                "idempotency_key": "cog-mix-1"
            }
        }
    })
    .to_string();
    let cog_resps = run_mcp_session(
        &seeded.root,
        &seeded.mind_id,
        true,
        &[&raw_append, &shorthand_append, &mixed_append],
    );
    assert_eq!(cog_resps[0]["result"]["isError"], false, "{}", cog_resps[0]);
    assert_eq!(cog_resps[1]["result"]["isError"], false, "{}", cog_resps[1]);
    let raw_cog = parse_tool_payload(&cog_resps[0], "raw cognition append");
    let short_cog = parse_tool_payload(&cog_resps[1], "shorthand cognition append");
    assert_eq!(raw_cog["record_id"], "cog_short_raw");
    assert_eq!(raw_cog["carrier_revision"], 2);
    assert_eq!(raw_cog["append_seq"], 1);
    assert_eq!(short_cog["record_id"], "cog_short_1");
    assert_eq!(short_cog["carrier_revision"], 3);
    assert_eq!(short_cog["append_seq"], 2);
    assert_eq!(
        parse_tool_payload(&cog_resps[2], "mixed cognition append")["code"],
        "INVALID_INPUT"
    );

    // Shorthand append with fabricated evidence -> WRITE_LINT_FAILED.
    let fabricated_append = json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "mind_cognition_append",
            "arguments": {
                "statement": "fabricated shorthand",
                "evidence": [
                    { "kind": "knowledge_entry", "id": "ke.missing" }
                ],
                "record_id": "cog_short_fabricated",
                "expected_carrier_revision": 2,
                "idempotency_key": "cog-short-fab"
            }
        }
    })
    .to_string();
    let fab_resps = run_mcp_session(&seeded.root, &seeded.mind_id, true, &[&fabricated_append]);
    assert_mcp_write_lint_failed(&fab_resps[0], "shorthand fabricated evidence");

    // --- mind_review shorthand vs raw ---
    let candidate_ids = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args([
                "--json",
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "candidate for shorthand review",
                "--idempotency-key",
                "rev-short-seed",
                "--source-id",
                DOC_ID,
                "--quote-span",
                r#"{"byte_start":0,"byte_end":8}"#,
            ])
            .output()
            .expect("seed review candidate"),
        "seed review candidate",
    );
    let candidate_id = candidate_ids["response"]["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_owned();
    let raw_review = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "mind_review",
            "arguments": {
                "candidate_id": candidate_id,
                "decision": { "action": "drop", "rationale": "raw drop" },
                "idempotency_key": "rev-raw-1"
            }
        }
    })
    .to_string();
    let mixed_review = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "mind_review",
            "arguments": {
                "candidate_id": "c_other",
                "decision": { "action": "drop" },
                "action": "drop",
                "idempotency_key": "rev-mix-1"
            }
        }
    })
    .to_string();
    let conflict_review = json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "mind_review",
            "arguments": {
                "candidate_id": "c_other",
                "action": "drop",
                "rationale": "one reason",
                "reason": "a different reason",
                "idempotency_key": "rev-conflict-1"
            }
        }
    })
    .to_string();
    let raw_resps = run_mcp_session(
        &seeded.root,
        &seeded.mind_id,
        true,
        &[&raw_review, &mixed_review, &conflict_review],
    );
    assert_eq!(raw_resps[0]["result"]["isError"], false, "{}", raw_resps[0]);
    assert_eq!(
        parse_tool_payload(&raw_resps[1], "mixed review decision")["code"],
        "INVALID_INPUT"
    );
    assert_eq!(
        parse_tool_payload(&raw_resps[2], "conflicting rationale/reason")["code"],
        "INVALID_INPUT"
    );

    // Shorthand action (drop with rationale) on a second candidate.
    let candidate2 = parse_json_stdout(
        &bin()
            .envs(env.clone())
            .args([
                "--json",
                "capture",
                "--subject",
                SUBJECT,
                "--content",
                "second candidate for shorthand review",
                "--idempotency-key",
                "rev-short-seed-2",
                "--source-id",
                DOC_ID,
                "--quote-span",
                r#"{"byte_start":0,"byte_end":8}"#,
            ])
            .output()
            .expect("seed second review candidate"),
        "seed second review candidate",
    )["response"]["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_owned();
    let shorthand_review = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "mind_review",
            "arguments": {
                "candidate_id": candidate2,
                "action": "drop",
                "rationale": "shorthand drop",
                "idempotency_key": "rev-short-1"
            }
        }
    })
    .to_string();
    let short_resps = run_mcp_session(&seeded.root, &seeded.mind_id, true, &[&shorthand_review]);
    assert_eq!(
        short_resps[0]["result"]["isError"], false,
        "{}",
        short_resps[0]
    );
    let short_review_out = parse_tool_payload(&short_resps[0], "shorthand review");
    assert_eq!(short_review_out["replayed"], false);
}
