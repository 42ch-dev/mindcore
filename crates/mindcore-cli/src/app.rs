//! Library-first composition: build your own CLI and stdio MCP binary by injecting providers.
//!
//! The default `mindcore` binary runs [`crate::run`], which is
//! `MindcoreCliBuilder::new().build().run()`: a lightweight, network-free, provider-free build that
//! advertises only persistence, retrieval, document, and lifecycle capabilities.
//!
//! A consumer composes its own binary with [`MindcoreCliBuilder`]:
//!
//! ```ignore
//! let app = MindcoreCliBuilder::new()
//!     .providers(MindProviders {
//!         embedder: Some(my_embedder),
//!         reasoner: Some(my_reasoner),
//!         ..MindProviders::default()
//!     })
//!     .ingest_providers(my_ingest)
//!     .adoption_route(my_route)
//!     .server_name("acme-mind")
//!     .skill_addendum("Acme note: verify sources before capture.")
//!     .custom_tool(CustomTool::new("acme_ping", "Reply pong.", json!({"type": "object"}), |_| Ok(json!({"pong": true}))))
//!     .build();
//! std::process::exit(app.run());
//! ```
//!
//! Capabilities are advertised truthfully (`advertise-only-what-is-installed`):
//!
//! - `absorb` / `absorb-pending` / `consolidate` and `mind_absorb` / `mind_absorb_pending` /
//!   `mind_consolidate` are advertised when a `Reasoner` or System One `Judge` is installed.
//! - `deliberate` / `mind_deliberate` are advertised only when a `Reasoner` is installed and the
//!   `deliberation` Cargo feature is enabled (`Judge` alone never unlocks them).
//! - A consumer-injected `Embedder` enables hybrid memory ranking in `recall-context`, hybrid
//!   query-vector retrieval in `frame`, and hybrid admitted document `search`; without one,
//!   `search` falls back to lexical ranking.

use std::io::{self, BufRead, Write};
use std::sync::Arc;

use clap::error::ErrorKind;
use clap::{CommandFactory, FromArgMatches};
use mindcore_runtime::ingest::IngestProviders;
use mindcore_runtime::{
    AdoptionRoute, BoundedAutoPolicy, DomainLens, Embedder, HostServices, HumanReviewPolicy, Judge,
    MindProviders, PolicyHook, PromptExtension, Reasoner,
};
use serde_json::Value;

use crate::cli::{Cli, Command, ConnectionArgs};
use crate::context::RuntimeComposition;
use crate::error::{CliError, EXIT_INTERNAL, EXIT_INVALID_INPUT};
use crate::mcp::{self, ToolDescriptor};
use crate::meta::{
    ADMIN_MCP_TOOLS, DEFAULT_MCP_TOOLS, SKILL_DELIBERATION_MD, SKILL_EMBED_MD, SKILL_JUDGE_MD,
    SKILL_MD, SKILL_REASONER_MD, TOOL_ABSORB, TOOL_ABSORB_PENDING, TOOL_CONSOLIDATE,
    TOOL_DELIBERATE, TOOL_REINDEX_VECTORS,
};

/// Handler invoked for a consumer-supplied custom MCP tool.
pub type CustomToolHandler = Arc<dyn Fn(&Value) -> Result<Value, CliError> + Send + Sync>;

/// One consumer-supplied MCP tool: descriptor plus handler.
///
/// The handler receives the JSON `arguments` object and returns a JSON result value, or a
/// structured [`CliError`] that the server renders as `isError: true` with the same error
/// envelope as built-in tools.
#[derive(Clone)]
pub struct CustomTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    /// When `true`, the tool is hidden from `tools/list` and refused unless
    /// `--allow-admin-writes` is passed, matching the built-in admin tools.
    pub admin_only: bool,
    pub handler: CustomToolHandler,
}

impl CustomTool {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
        handler: impl Fn(&Value) -> Result<Value, CliError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema,
            admin_only: false,
            handler: Arc::new(handler),
        }
    }

    pub fn admin_only(mut self, admin_only: bool) -> Self {
        self.admin_only = admin_only;
        self
    }
}

/// Builder for a composed [`MindcoreApp`].
#[derive(Clone)]
pub struct MindcoreCliBuilder {
    runtime: RuntimeComposition,
    server_name: String,
    server_version: String,
    mcp_command: String,
    skill_addendum: Option<String>,
    custom_tools: Vec<CustomTool>,
}

impl Default for MindcoreCliBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl MindcoreCliBuilder {
    pub fn new() -> Self {
        Self {
            runtime: RuntimeComposition::default(),
            server_name: "mindcore".to_owned(),
            server_version: env!("CARGO_PKG_VERSION").to_owned(),
            mcp_command: "mindcore".to_owned(),
            skill_addendum: None,
            custom_tools: Vec::new(),
        }
    }

    /// Inject the full runtime provider bundle (`embedder`, `reasoner`, `policy_hook`, `lens`).
    pub fn providers(mut self, providers: MindProviders) -> Self {
        self.runtime.providers = providers;
        self
    }

    /// Inject an `Embedder` (hybrid `recall-context` ranking, `frame` query vectors, and `search`).
    pub fn embedder(mut self, embedder: Arc<dyn Embedder>) -> Self {
        self.runtime.providers.embedder = Some(embedder);
        self
    }

    /// Inject a `Reasoner` (unlocks `absorb` and, with the `deliberation` feature, `deliberate`).
    pub fn reasoner(mut self, reasoner: Arc<dyn Reasoner>) -> Self {
        self.runtime.providers.reasoner = Some(reasoner);
        self
    }

    /// Inject a System One `Judge` (unlocks non-generative `absorb`, `absorb-pending`, and
    /// `consolidate` judgment legs; `deliberate` stays `Reasoner`-gated).
    pub fn judge(mut self, judge: Arc<dyn Judge>) -> Self {
        self.runtime.providers.judge = Some(judge);
        self
    }

    /// Inject a settlement `PolicyHook`.
    pub fn policy_hook(mut self, policy_hook: Arc<dyn PolicyHook>) -> Self {
        self.runtime.providers.policy_hook = Some(policy_hook);
        self
    }

    /// Hold every settlement for human review via `HumanReviewPolicy`.
    pub fn human_review_policy(self) -> Self {
        self.policy_hook(Arc::new(HumanReviewPolicy))
    }

    /// Explicitly select the default autonomous `BoundedAutoPolicy`.
    pub fn bounded_auto_policy(self) -> Self {
        self.policy_hook(Arc::new(BoundedAutoPolicy))
    }

    /// Append one Layer 3 `PromptExtension` applied to every Mind this composition opens.
    pub fn prompt_extension(mut self, extension: PromptExtension) -> Self {
        self.runtime.providers = self.runtime.providers.with_prompt_extension(extension);
        self
    }

    /// Append Layer 3 `PromptExtension` modules applied to every Mind this composition opens.
    pub fn prompt_extensions(
        mut self,
        extensions: impl IntoIterator<Item = PromptExtension>,
    ) -> Self {
        self.runtime.providers = self.runtime.providers.with_prompt_extensions(extensions);
        self
    }

    /// Inject a domain `DomainLens`.
    pub fn lens(mut self, lens: Arc<dyn DomainLens>) -> Self {
        self.runtime.providers.lens = Some(lens);
        self
    }

    /// Inject the collaborator bundle a production ingest run binds.
    pub fn ingest_providers(mut self, ingest_providers: IngestProviders) -> Self {
        self.runtime.ingest_providers = Some(ingest_providers);
        self
    }

    /// Bind the shared adoption source route for `adopt`.
    pub fn adoption_route(mut self, adoption_route: AdoptionRoute) -> Self {
        self.runtime.adoption_route = Some(adoption_route);
        self
    }

    /// Compose the host execution seams (timer and worker) for every opened store and Mind.
    pub fn host_services(mut self, host_services: HostServices) -> Self {
        self.runtime.host_services = Some(host_services);
        self
    }

    /// Override the MCP `serverInfo.name` and the `init` MCP config server key.
    pub fn server_name(mut self, server_name: impl Into<String>) -> Self {
        self.server_name = server_name.into();
        self
    }

    /// Override the MCP `serverInfo.version`.
    pub fn server_version(mut self, server_version: impl Into<String>) -> Self {
        self.server_version = server_version.into();
        self
    }

    /// Override the executable `command` emitted in the `init` MCP client configuration
    /// (separate from the `server_name` config key). Defaults to `mindcore`.
    pub fn mcp_command(mut self, mcp_command: impl Into<String>) -> Self {
        self.mcp_command = mcp_command.into();
        self
    }

    /// Append host-specific text to the embedded skill printed by `--skill`.
    pub fn skill_addendum(mut self, skill_addendum: impl Into<String>) -> Self {
        self.skill_addendum = Some(skill_addendum.into());
        self
    }

    /// Register a custom MCP tool handler.
    pub fn custom_tool(mut self, tool: CustomTool) -> Self {
        self.custom_tools.push(tool);
        self
    }

    pub fn build(self) -> MindcoreApp {
        MindcoreApp {
            runtime: self.runtime,
            server_name: self.server_name,
            server_version: self.server_version,
            mcp_command: self.mcp_command,
            skill_addendum: self.skill_addendum,
            custom_tools: self.custom_tools,
            embed_configured: false,
        }
    }
}

/// A composed Mindcore CLI + stdio MCP application.
#[derive(Clone)]
pub struct MindcoreApp {
    runtime: RuntimeComposition,
    server_name: String,
    server_version: String,
    mcp_command: String,
    skill_addendum: Option<String>,
    custom_tools: Vec<CustomTool>,
    /// Pure embed configuration (complete endpoint + model) for this invocation; never derived
    /// from a network probe.
    embed_configured: bool,
}

impl MindcoreApp {
    /// The default provider-free application (the `mindcore` binary).
    pub fn default_app() -> Self {
        MindcoreCliBuilder::new().build()
    }

    pub fn runtime(&self) -> &RuntimeComposition {
        &self.runtime
    }

    /// The effective runtime for one invocation: the composed runtime plus an HTTP embedder built
    /// from `--embed-endpoint`/`--embed-model` when both are configured and none is already injected.
    /// Partial embed configuration is always refused, even when an embedder is already injected.
    pub fn runtime_for(&self, conn: &ConnectionArgs) -> Result<RuntimeComposition, CliError> {
        #[cfg(not(feature = "embed"))]
        {
            let _ = conn;
            Ok(self.runtime.clone())
        }
        #[cfg(feature = "embed")]
        {
            let mut runtime = self.runtime.clone();
            let configured = crate::context::embed_config(conn)?;
            if configured.is_some() && runtime.providers.embedder.is_none() {
                if let Some(embedder) = crate::context::embedder_from_args(conn)? {
                    runtime.providers.embedder = Some(embedder);
                }
            }
            Ok(runtime)
        }
    }

    pub(crate) fn with_runtime(mut self, runtime: RuntimeComposition) -> Self {
        self.runtime = runtime;
        self
    }

    /// Bind the pure embed configuration from `conn` without probing the endpoint.
    pub(crate) fn configured_for(self, conn: &ConnectionArgs) -> Self {
        #[cfg(feature = "embed")]
        {
            let mut this = self;
            this.embed_configured = crate::context::embed_config(conn).ok().flatten().is_some();
            this
        }
        #[cfg(not(feature = "embed"))]
        {
            let _ = conn;
            self
        }
    }

    /// Whether `reindex` / `mind_reindex_vectors` is installed and configured.
    pub fn installed_reindex(&self) -> bool {
        cfg!(feature = "embed")
            && (self.runtime.providers.embedder.is_some() || self.embed_configured)
    }

    pub fn providers(&self) -> &MindProviders {
        &self.runtime.providers
    }

    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    pub fn server_version(&self) -> &str {
        &self.server_version
    }

    /// The executable `command` emitted in the `init` MCP client configuration.
    pub fn mcp_command(&self) -> &str {
        &self.mcp_command
    }

    /// Whether a System One `Judge` is installed.
    pub fn installed_judge(&self) -> bool {
        self.runtime.providers.judge.is_some()
    }

    /// Whether a `Reasoner` or `Judge` is installed (advertises
    /// `absorb`/`absorb-pending`/`consolidate` and their MCP tools).
    pub fn installed_absorb(&self) -> bool {
        self.runtime.providers.reasoner.is_some() || self.runtime.providers.judge.is_some()
    }

    /// Whether `deliberate` / `mind_deliberate` is installed (a `Reasoner` plus the `deliberation`
    /// feature; never unlocked by `Judge` alone).
    pub fn installed_deliberate(&self) -> bool {
        cfg!(feature = "deliberation") && self.runtime.providers.reasoner.is_some()
    }

    pub fn custom_tools(&self) -> &[CustomTool] {
        &self.custom_tools
    }

    /// The first custom tool whose name collides with a built-in MCP tool or with an earlier
    /// registered custom tool, if any. Built-in names stay reserved even when a capability-gated
    /// tool is not installed, so a provider change can never make a custom tool shadow one.
    fn custom_tool_conflict(&self) -> Option<String> {
        let mut seen: Vec<&str> = Vec::new();
        for tool in &self.custom_tools {
            if Self::is_builtin_tool(&tool.name) {
                return Some(format!(
                    "custom MCP tool '{}' collides with a built-in tool",
                    tool.name
                ));
            }
            if seen.contains(&tool.name.as_str()) {
                return Some(format!(
                    "custom MCP tool '{}' is registered more than once",
                    tool.name
                ));
            }
            seen.push(&tool.name);
        }
        None
    }

    /// Whether `name` is reserved by the built-in MCP tool set (installed or capability-gated).
    fn is_builtin_tool(name: &str) -> bool {
        DEFAULT_MCP_TOOLS.contains(&name)
            || ADMIN_MCP_TOOLS.contains(&name)
            || name == TOOL_ABSORB
            || name == TOOL_ABSORB_PENDING
            || name == TOOL_CONSOLIDATE
            || name == TOOL_DELIBERATE
            || name == TOOL_REINDEX_VECTORS
    }

    /// The advertised MCP tool registry for this composition: built-in tools filtered by installed
    /// capabilities, plus custom tools. A custom tool colliding with a built-in or an earlier
    /// custom tool is omitted (fail-closed) so built-ins are never shadowed or duplicated.
    pub fn tool_registry(&self) -> Vec<ToolDescriptor> {
        let mut specs: Vec<ToolDescriptor> = mcp::tool_registry_for(
            self.installed_absorb(),
            self.installed_deliberate(),
            self.installed_reindex(),
        )
        .into_iter()
        .map(ToolDescriptor::from)
        .collect();
        let mut seen: Vec<&str> = Vec::new();
        for tool in &self.custom_tools {
            if Self::is_builtin_tool(&tool.name) || seen.contains(&tool.name.as_str()) {
                continue;
            }
            seen.push(&tool.name);
            specs.push(ToolDescriptor {
                name: tool.name.clone(),
                description: tool.description.clone(),
                admin_only: tool.admin_only,
                input_schema: tool.input_schema.clone(),
            });
        }
        specs
    }

    pub(crate) fn custom_tool_handler(&self, name: &str) -> Option<&CustomToolHandler> {
        if Self::is_builtin_tool(name) {
            return None;
        }
        self.custom_tools
            .iter()
            .find(|tool| tool.name == name)
            .map(|tool| &tool.handler)
    }

    /// The embedded skill text: the default contract plus capability sections for installed
    /// providers, plus the optional consumer addendum.
    pub fn skill_text(&self) -> String {
        let mut sections = Vec::new();
        if self.installed_absorb() {
            sections.push(SKILL_REASONER_MD);
        }
        if self.installed_judge() {
            sections.push(SKILL_JUDGE_MD);
        }
        if self.installed_deliberate() {
            sections.push(SKILL_DELIBERATION_MD);
        }
        if self.installed_reindex() {
            sections.push(SKILL_EMBED_MD);
        }
        if let Some(addendum) = &self.skill_addendum {
            sections.push(addendum.as_str());
        }
        if sections.is_empty() {
            return SKILL_MD.to_owned();
        }
        let mut text = SKILL_MD.to_owned();
        if !text.ends_with('\n') {
            text.push('\n');
        }
        for section in sections {
            text.push('\n');
            text.push_str(section.trim_end());
            text.push('\n');
        }
        text
    }

    /// Execute one parsed CLI command against this composition.
    pub fn execute(&self, conn: &ConnectionArgs, command: Command) -> Result<Value, CliError> {
        if let Some(conflict) = self.custom_tool_conflict() {
            return Err(CliError::invalid_input(conflict));
        }
        self.gate_reindex(conn, &command)?;
        if matches!(command, Command::Mcp) {
            return Err(CliError::mcp_requires_serve_stdio());
        }
        let effective = self.clone().with_runtime(self.runtime_for(conn)?);
        crate::execute_command_with(conn, command, &effective)
    }

    /// Fail fast on unconfigured `reindex` or a missing `--allow-admin-writes` before probing.
    pub(crate) fn gate_reindex(
        &self,
        conn: &ConnectionArgs,
        command: &Command,
    ) -> Result<(), CliError> {
        #[cfg(feature = "embed")]
        if matches!(command, Command::Reindex) {
            let configured =
                self.installed_reindex() || crate::context::embed_config(conn)?.is_some();
            if !configured {
                return Err(CliError::capability_unavailable("reindex"));
            }
            if !conn.allow_admin_writes {
                return Err(CliError::admin_writes_disabled("reindex"));
            }
        }
        let _ = (conn, command);
        Ok(())
    }

    /// Run the stdio JSON-RPC 2.0 MCP server with the default line-size limit.
    pub fn serve_stdio<R: BufRead, W: Write>(
        &self,
        reader: &mut R,
        writer: &mut W,
        conn: &ConnectionArgs,
    ) -> io::Result<()> {
        if let Some(conflict) = self.custom_tool_conflict() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, conflict));
        }
        mcp::serve_app(reader, writer, conn, self)
    }

    /// Run the stdio JSON-RPC 2.0 MCP server with an explicit maximum byte length per line.
    pub fn serve_stdio_with_limit<R: BufRead, W: Write>(
        &self,
        reader: &mut R,
        writer: &mut W,
        conn: &ConnectionArgs,
        max_line_bytes: usize,
    ) -> io::Result<()> {
        if let Some(conflict) = self.custom_tool_conflict() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, conflict));
        }
        mcp::serve_app_with_limit(reader, writer, conn, self, max_line_bytes)
    }

    /// Execute this application against the process arguments and return the exit code.
    pub fn run(self) -> i32 {
        let raw_args: Vec<String> = std::env::args().collect();
        self.run_from(raw_args)
    }

    /// Execute this application against explicit arguments (excluding the program name? no —
    /// same shape as `std::env::args`, the first element is the program name).
    pub fn run_from(mut self, raw_args: Vec<String>) -> i32 {
        let wants_json = raw_args.iter().any(|a| a == "--json");
        #[cfg(feature = "embed")]
        {
            self.embed_configured = Self::embed_configured_in_raw(&raw_args);
        }

        let cli = match self.parse_cli(&raw_args) {
            Ok(cli) => cli,
            Err(err) => {
                return match err.kind() {
                    ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
                        let _ = err.print();
                        0
                    }
                    _ => {
                        let cli_err = CliError::new(
                            "INVALID_INPUT",
                            err.to_string().trim().to_owned(),
                            None,
                            EXIT_INVALID_INPUT,
                        );
                        crate::emit_error(&cli_err, wants_json);
                        cli_err.exit_code
                    }
                };
            }
        };

        self = self.configured_for(&cli.conn);

        if cli.skill {
            let mut out = io::stdout().lock();
            let text = self.skill_text();
            if out.write_all(text.as_bytes()).is_err() || out.flush().is_err() {
                return EXIT_INTERNAL;
            }
            return 0;
        }

        let Some(command) = cli.command else {
            let err = CliError::invalid_input("missing subcommand; run with --help or --skill");
            crate::emit_error(&err, cli.conn.json);
            return err.exit_code;
        };

        if let Err(err) = self.gate_reindex(&cli.conn, &command) {
            crate::emit_error(&err, cli.conn.json);
            return err.exit_code;
        }

        if matches!(command, Command::Mcp) {
            #[cfg(feature = "embed")]
            if let Err(err) = crate::context::embed_config(&cli.conn) {
                crate::emit_error(&err, cli.conn.json);
                return err.exit_code;
            }
            let stdin = io::stdin();
            let stdout = io::stdout();
            let mut reader = stdin.lock();
            let mut writer = stdout.lock();
            return match self.serve_stdio(&mut reader, &mut writer, &cli.conn) {
                Ok(()) => 0,
                Err(err) => {
                    let cli_err = CliError::internal(format!("MCP stdio I/O error: {err}"));
                    crate::emit_error(&cli_err, true);
                    cli_err.exit_code
                }
            };
        }

        match self.runtime_for(&cli.conn) {
            Ok(runtime) => self = self.with_runtime(runtime),
            Err(err) => {
                crate::emit_error(&err, cli.conn.json);
                return err.exit_code;
            }
        }

        match self.execute(&cli.conn, command) {
            Ok(value) => {
                if let Err(io_err) = crate::emit_success(&value, cli.conn.json) {
                    let err =
                        CliError::internal(format!("failed to write output to stdout: {io_err}"));
                    crate::emit_error(&err, cli.conn.json);
                    return err.exit_code;
                }
                0
            }
            Err(err) => {
                crate::emit_error(&err, cli.conn.json);
                err.exit_code
            }
        }
    }

    #[cfg(feature = "embed")]
    fn embed_configured_in_raw(raw_args: &[String]) -> bool {
        use crate::meta::{ENV_EMBED_ENDPOINT, ENV_EMBED_MODEL};
        fn present(value: Option<&str>) -> bool {
            value.is_some_and(|val| !val.trim().is_empty())
        }
        let mut endpoint = std::env::var(ENV_EMBED_ENDPOINT).ok();
        let mut model = std::env::var(ENV_EMBED_MODEL).ok();
        let mut iter = raw_args.iter().skip(1);
        while let Some(arg) = iter.next() {
            if arg == "--embed-endpoint" {
                endpoint = iter.next().cloned();
            } else if let Some(value) = arg.strip_prefix("--embed-endpoint=") {
                endpoint = Some(value.to_owned());
            } else if arg == "--embed-model" {
                model = iter.next().cloned();
            } else if let Some(value) = arg.strip_prefix("--embed-model=") {
                model = Some(value.to_owned());
            }
        }
        present(endpoint.as_deref()) && present(model.as_deref())
    }

    fn parse_cli(&self, raw_args: &[String]) -> Result<Cli, clap::Error> {
        let mut cmd = Cli::command();
        if !self.installed_absorb() {
            cmd = cmd.mut_subcommand("absorb", |sub| sub.hide(true));
            cmd = cmd.mut_subcommand("absorb-pending", |sub| sub.hide(true));
            cmd = cmd.mut_subcommand("consolidate", |sub| sub.hide(true));
        }
        #[cfg(feature = "deliberation")]
        if !self.installed_deliberate() {
            cmd = cmd.mut_subcommand("deliberate", |sub| sub.hide(true));
        }
        #[cfg(feature = "embed")]
        if !self.installed_reindex() {
            cmd = cmd.mut_subcommand("reindex", |sub| sub.hide(true));
        }
        let matches = cmd.try_get_matches_from(raw_args)?;
        Cli::from_arg_matches(&matches)
    }
}
