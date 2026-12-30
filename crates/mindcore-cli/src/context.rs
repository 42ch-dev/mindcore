use std::path::PathBuf;
use std::sync::Arc;

use mindcore_runtime::ingest::IngestProviders;
use mindcore_runtime::{
    is_tenant_token, journal_dir, AccessMode, AdoptionRoute, CallerId, HostServices, Mind,
    MindProviders, MindStore, OpenMode, Principal, SpokeResult, TenantAuthorities, TenantDb,
    TenantRepos,
};
use serde_json::json;

use crate::cli::ConnectionArgs;
use crate::error::CliError;
use crate::meta::{ENV_AUTHORITY_ROOT, ENV_MIND_ID, ENV_PRINCIPAL_ID, ENV_TENANT};

/// The runtime seams a composed [`crate::MindcoreApp`] injects into every opened Mind.
///
/// The default composition is the runtime-free one: no providers, no ingest collaborators, no
/// adoption route, and `HostServices::single_threaded()`.
#[derive(Clone, Default)]
pub struct RuntimeComposition {
    pub providers: MindProviders,
    pub ingest_providers: Option<IngestProviders>,
    pub adoption_route: Option<AdoptionRoute>,
    /// Execution seams for the store, repositories, and workflow calls; `None` uses
    /// `HostServices::single_threaded()`.
    pub host_services: Option<HostServices>,
}

/// Validated tenant-level connection configuration (does not require `--mind-id`).
#[derive(Clone, Debug)]
pub struct TenantConfig {
    pub authority_root: PathBuf,
    pub journal_dir: Option<PathBuf>,
    pub tenant: String,
    pub principal_id: String,
    pub mode: OpenMode,
    pub allow_admin_writes: bool,
}

#[cfg(feature = "embed")]
fn embed_args(args: &ConnectionArgs) -> (Option<&str>, Option<&str>) {
    (
        args.embed_endpoint
            .as_deref()
            .filter(|raw| !raw.trim().is_empty()),
        args.embed_model
            .as_deref()
            .filter(|raw| !raw.trim().is_empty()),
    )
}

/// Resolve the non-credential embedder configuration from CLI flags/env.
///
/// Both values configure one OpenAI-compatible HTTP embedder with no API key; one without the
/// other is refused as invalid input.
#[cfg(feature = "embed")]
pub fn embed_config(args: &ConnectionArgs) -> Result<Option<(&str, &str)>, CliError> {
    match embed_args(args) {
        (Some(endpoint), Some(model)) => Ok(Some((endpoint, model))),
        (Some(_), None) => Err(CliError::invalid_input(
            "--embed-endpoint requires --embed-model (or MINDCORE_EMBED_MODEL)",
        )),
        (None, Some(_)) => Err(CliError::invalid_input(
            "--embed-model requires --embed-endpoint (or MINDCORE_EMBED_ENDPOINT)",
        )),
        (None, None) => Ok(None),
    }
}

/// Build the HTTP embedder when both endpoint and model are configured: probe once to learn the
/// serving dimension, then rebuild with `dim: Some(dim)` so the identity is complete.
#[cfg(feature = "embed")]
pub fn embedder_from_args(
    args: &ConnectionArgs,
) -> Result<Option<Arc<dyn mindcore_runtime::Embedder>>, CliError> {
    use mindcore_embed::{HttpEmbedder, HttpEmbedderConfig, Limits, ProviderPreset};

    let Some((endpoint, model)) = embed_config(args)? else {
        return Ok(None);
    };
    let config = |dim: Option<usize>| HttpEmbedderConfig {
        endpoint: endpoint.to_owned(),
        model: model.to_owned(),
        provider: ProviderPreset::OpenAiCompat,
        provider_id_override: None,
        model_version: String::new(),
        dim,
        api_key: None,
        limits: Limits::default(),
        batch_size: 0,
    };
    let probe =
        HttpEmbedder::new(config(None)).map_err(|err| CliError::invalid_input(err.to_string()))?;
    let identity = probe
        .probe()
        .map_err(|err| CliError::invalid_input(format!("embedding probe failed: {err}")))?;
    let embedder = HttpEmbedder::new(config(Some(identity.dim)))
        .map_err(|err| CliError::invalid_input(err.to_string()))?;
    Ok(Some(Arc::new(embedder)))
}

impl TenantConfig {
    pub fn from_args(args: &ConnectionArgs) -> Result<Self, CliError> {
        #[cfg(feature = "embed")]
        embed_config(args)?;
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
            principal_id,
            mode: args.mode.into(),
            allow_admin_writes: args.allow_admin_writes,
        })
    }
}

/// Validated, resolved connection configuration shared by Mind-scoped CLI subcommands and MCP tool calls.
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
        let tenant = TenantConfig::from_args(args)?;
        let mind_id = args.mind_id.clone().ok_or_else(|| {
            CliError::invalid_input(format!("missing required --mind-id (or {ENV_MIND_ID})"))
        })?;
        validate_mind_id(&mind_id)?;
        Ok(Self {
            authority_root: tenant.authority_root,
            journal_dir: tenant.journal_dir,
            tenant: tenant.tenant,
            mind_id,
            principal_id: tenant.principal_id,
            mode: tenant.mode,
            allow_admin_writes: tenant.allow_admin_writes,
        })
    }

    pub fn tenant_config(&self) -> TenantConfig {
        TenantConfig {
            authority_root: self.authority_root.clone(),
            journal_dir: self.journal_dir.clone(),
            tenant: self.tenant.clone(),
            principal_id: self.principal_id.clone(),
            mode: self.mode,
            allow_admin_writes: self.allow_admin_writes,
        }
    }
}

pub fn validate_mind_id(mind_id: &str) -> Result<(), CliError> {
    if mind_id.is_empty() || mind_id.chars().any(char::is_control) {
        return Err(CliError::invalid_input(
            "invalid --mind-id: must be non-empty with no control characters",
        ));
    }
    Ok(())
}

/// An opened tenant authority and store handle used by tenant-level lifecycle operations.
pub struct OpenedTenant {
    pub _authorities: Arc<TenantAuthorities>,
    pub db: Arc<TenantDb>,
    pub repos: Arc<TenantRepos>,
    pub store: MindStore,
    pub caller: CallerId,
}

impl OpenedTenant {
    /// Drop derived handles and await closure of the SQLite worker so any OS writer lock is
    /// released before returning to the caller.
    pub async fn close(self) {
        let Self {
            _authorities,
            db,
            repos,
            store,
            caller: _,
        } = self;
        drop(repos);
        drop(store);
        let _ = db.connection.close().await;
        drop(db);
        drop(_authorities);
    }
}

/// An opened tenant authority paired with an authenticated `Mind` handle.
pub struct OpenedMind {
    pub tenant: OpenedTenant,
    pub mind: Mind,
}

impl OpenedMind {
    /// Drop the `Mind` handle and await closure of the underlying SQLite worker so any OS writer
    /// lock is released before the next CLI/MCP operation opens the store.
    pub async fn close(self) {
        let Self { tenant, mind } = self;
        drop(mind);
        tenant.close().await;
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

/// Open the configured tenant authority and `MindStore` without requiring a pre-existing Mind.
pub async fn open_store(config: &TenantConfig) -> Result<OpenedTenant, CliError> {
    open_store_with(config, &RuntimeComposition::default()).await
}

/// [`open_store`] with the composed host services.
pub async fn open_store_with(
    config: &TenantConfig,
    runtime: &RuntimeComposition,
) -> Result<OpenedTenant, CliError> {
    let authorities =
        match TenantAuthorities::open_with_mode(config.authority_root.clone(), config.mode).await {
            SpokeResult::Ok(auth) => Arc::new(auth),
            SpokeResult::Reject(reject) => return Err(CliError::from_reject(reject)),
        };

    let db = match authorities.for_tenant(&config.tenant).await {
        SpokeResult::Ok(db) => db,
        SpokeResult::Reject(reject) => {
            authorities.close_all().await;
            return Err(CliError::from_reject(reject));
        }
    };

    let services = runtime
        .host_services
        .clone()
        .unwrap_or_else(HostServices::single_threaded);
    let repos =
        Arc::new(TenantRepos::new(Arc::clone(&authorities)).with_host_services(services.clone()));
    let store = MindStore::from_tenant(&db, services);
    let caller = CallerId::new(&config.principal_id);

    Ok(OpenedTenant {
        _authorities: authorities,
        db,
        repos,
        store,
        caller,
    })
}

/// Open the configured tenant authority and authenticated `Mind` handle.
///
/// Connections are opened per invocation (or lazily per MCP tool call) and never cache grants:
/// every operation re-reads live SQLite grants and handles read-only secondary fallback cleanly.
/// Callers must await [`OpenedMind::close`] on both success and error paths before opening the
/// same authority again.
pub async fn open_mind(config: &MindConfig) -> Result<OpenedMind, CliError> {
    open_mind_with(config, &RuntimeComposition::default()).await
}

/// [`open_mind`] with the composed providers, ingest collaborators, adoption route, and host
/// services applied to the opened handle.
pub async fn open_mind_with(
    config: &MindConfig,
    runtime: &RuntimeComposition,
) -> Result<OpenedMind, CliError> {
    let opened = open_store_with(&config.tenant_config(), runtime).await?;

    let principal: Principal = match serde_json::from_value(json!({
        "principal_id": config.principal_id,
        "extensions": {
            "mindcore": {
                "tenant": config.tenant,
            }
        }
    })) {
        Ok(principal) => principal,
        Err(err) => {
            opened.close().await;
            return Err(CliError::internal(format!(
                "failed to construct principal: {err}"
            )));
        }
    };

    let mut mind =
        match Mind::open_authenticated(&opened.store, principal, &config.mind_id, &opened.repos)
            .await
        {
            SpokeResult::Ok(mind) => mind,
            SpokeResult::Reject(reject) => {
                opened.close().await;
                return Err(CliError::from_reject(reject));
            }
        };

    mind = mind.with_providers(runtime.providers.clone());
    if let Some(ingest) = &runtime.ingest_providers {
        mind = mind.with_ingest_providers(ingest.clone());
    }
    if let Some(route) = &runtime.adoption_route {
        mind = mind.with_adoption_route(route.clone());
    }
    if let Some(dir) = &config.journal_dir {
        mind = mind.with_journal_publisher(journal_dir(dir.clone()));
    }

    Ok(OpenedMind {
        tenant: opened,
        mind,
    })
}

/// Run an async operation on a lightweight single-threaded executor (zero Tokio).
pub fn block_on<F: std::future::Future>(future: F) -> F::Output {
    futures_executor::block_on(future)
}
