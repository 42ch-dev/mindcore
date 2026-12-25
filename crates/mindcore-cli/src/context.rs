use std::path::PathBuf;
use std::sync::Arc;

use mindcore_runtime::{
    is_tenant_token, journal_dir, AccessMode, HostServices, Mind, MindStore, OpenMode, Principal,
    SpokeResult, TenantAuthorities, TenantRepos,
};
use serde_json::json;

use crate::cli::ConnectionArgs;
use crate::error::CliError;
use crate::meta::{ENV_AUTHORITY_ROOT, ENV_MIND_ID, ENV_PRINCIPAL_ID, ENV_TENANT};

/// Validated, resolved connection configuration shared by CLI subcommands and MCP tool calls.
#[derive(Clone, Debug)]
pub struct MindConfig {
    pub authority_root: PathBuf,
    pub journal_dir: Option<PathBuf>,
    pub tenant: String,
    pub mind_id: String,
    pub principal_id: String,
    pub mode: OpenMode,
    pub allow_admin_writes: bool,
}

impl MindConfig {
    pub fn from_args(args: &ConnectionArgs) -> Result<Self, CliError> {
        let authority_root = args.authority_root.clone().ok_or_else(|| {
            CliError::invalid_input(format!(
                "missing required --authority-root (or {ENV_AUTHORITY_ROOT})"
            ))
        })?;
        let tenant = args.tenant.clone().ok_or_else(|| {
            CliError::invalid_input(format!("missing required --tenant (or {ENV_TENANT})"))
        })?;
        if !is_tenant_token(&tenant) {
            return Err(CliError::invalid_input(format!(
                "invalid tenant '{tenant}': must match ^[a-z0-9][a-z0-9_-]{{0,62}}$"
            )));
        }
        let mind_id = args.mind_id.clone().ok_or_else(|| {
            CliError::invalid_input(format!("missing required --mind-id (or {ENV_MIND_ID})"))
        })?;
        if mind_id.is_empty() || mind_id.chars().any(char::is_control) {
            return Err(CliError::invalid_input(
                "invalid --mind-id: must be non-empty with no control characters",
            ));
        }
        let principal_id = args.principal_id.clone().ok_or_else(|| {
            CliError::invalid_input(format!(
                "missing required --principal-id (or {ENV_PRINCIPAL_ID})"
            ))
        })?;
        if principal_id.is_empty() || principal_id.chars().any(char::is_control) {
            return Err(CliError::invalid_input(
                "invalid --principal-id: must be non-empty with no control characters",
            ));
        }
        Ok(Self {
            authority_root,
            journal_dir: args.journal_dir.clone(),
            tenant,
            mind_id,
            principal_id,
            mode: args.mode.into(),
            allow_admin_writes: args.allow_admin_writes,
        })
    }
}

/// Format an effective SQLite [`AccessMode`] for CLI/MCP JSON responses.
pub fn access_mode_str(mode: AccessMode) -> &'static str {
    match mode {
        AccessMode::ReadWrite => "read_write",
        AccessMode::SharedSqlite => "shared_sqlite",
        AccessMode::ReadOnly => "read_only",
    }
}

/// Open the configured tenant authority and authenticated `Mind` handle.
///
/// Connections are opened per invocation (or lazily per MCP tool call) and never cache grants:
/// every operation re-reads live SQLite grants and handles read-only secondary fallback cleanly.
pub async fn open_mind(config: &MindConfig) -> Result<Mind, CliError> {
    let authorities =
        match TenantAuthorities::open_with_mode(config.authority_root.clone(), config.mode).await {
            SpokeResult::Ok(auth) => Arc::new(auth),
            SpokeResult::Reject(reject) => return Err(CliError::from_reject(reject)),
        };

    let db = match authorities.for_tenant(&config.tenant).await {
        SpokeResult::Ok(db) => db,
        SpokeResult::Reject(reject) => return Err(CliError::from_reject(reject)),
    };

    let services = HostServices::single_threaded();
    let repos =
        Arc::new(TenantRepos::new(Arc::clone(&authorities)).with_host_services(services.clone()));
    let store = MindStore::from_tenant(&db, services);

    let principal: Principal = serde_json::from_value(json!({
        "principal_id": config.principal_id,
        "extensions": {
            "mindcore": {
                "tenant": config.tenant,
            }
        }
    }))
    .map_err(|err| CliError::internal(format!("failed to construct principal: {err}")))?;

    let mut mind = match Mind::open_authenticated(&store, principal, &config.mind_id, &repos).await
    {
        SpokeResult::Ok(mind) => mind,
        SpokeResult::Reject(reject) => return Err(CliError::from_reject(reject)),
    };

    if let Some(dir) = &config.journal_dir {
        mind = mind.with_journal_publisher(journal_dir(dir.clone()));
    }

    Ok(mind)
}

/// Run an async operation on a lightweight single-threaded executor (zero Tokio).
pub fn block_on<F: std::future::Future>(future: F) -> F::Output {
    futures_executor::block_on(future)
}
