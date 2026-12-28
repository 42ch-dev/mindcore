//! The `mindcore-embed` Native Shell module: optional OpenAI-compatible
//! embeddings for Mindcore hosts.
//!
//! The module installs a Rust embedder on a `MindcoreClient` before a Mind is
//! opened (`attach`), answers a vector query for frame assembly (`embed`),
//! probes an endpoint (`probe`) and discovers loopback embedding servers
//! (`discoverLocal`). `attach` is synchronous and never performs network I/O:
//! it installs the embedder only when the enabled endpoint has a cached
//! canonical serving identity learned earlier by `probe` or `embed`, which run
//! off the engine thread. Every network, HTTP, parse, timeout and shape failure
//! becomes `null`, `false`, or a cleared embedder, so Mind retrieval falls back
//! to lexical matching instead of rejecting.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, LazyLock, Mutex};

use mindcore_embed::{
    DEFAULT_BATCH_SIZE, DEFAULT_LIMITS, DEFAULT_MODEL_VERSION, DiscoveredLocal, HttpEmbedder,
    HttpEmbedderConfig, ProviderPreset, identity_for_provider,
};
use mindcore_nshm::MindcoreClient;
use mindcore_spi::{Embedder, EmbeddingIdentity};
use nsh_core::JsonValue;
use nsh_core::element::{Instance, JsObject, Registry, module, native_module};

/// Cached serving identities keyed by endpoint, canonical provider id and model.
static IDENTITY_CACHE: LazyLock<Mutex<HashMap<CacheKey, EmbeddingIdentity>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The endpoint, canonical provider id and model that identify one cached
/// serving identity.
type CacheKey = (String, String, String);

/// The optional semantic retrieval settings the application keeps.
#[derive(Clone, JsObject)]
pub struct EmbedderConfig {
    /// Whether optional semantic retrieval is enabled.
    pub enabled: bool,
    /// The OpenAI-compatible embeddings endpoint URL.
    pub endpoint: String,
    /// The embedding model name sent in each request.
    pub model: String,
    /// The provider preset id; absent uses `openai-compat`.
    pub preset: Option<String>,
    /// An explicit provider id override; absent uses the preset's canonical id.
    pub provider_id: Option<String>,
    /// An explicit Bearer API key; never logged or shown in `Debug`.
    pub api_key: Option<String>,
}

impl fmt::Debug for EmbedderConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EmbedderConfig")
            .field("enabled", &self.enabled)
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("preset", &self.preset)
            .field("provider_id", &self.provider_id)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// The embedding serving identity attached to a vector query.
#[derive(Debug, Clone, JsObject)]
pub struct FrameEmbeddingIdentityView {
    /// Embedding provider identifier.
    pub provider_id: String,
    /// Embedding model identifier.
    pub model_id: String,
    /// Embedding model version string.
    pub model_version: String,
    /// Expected vector dimensionality.
    pub dim: u32,
}

impl FrameEmbeddingIdentityView {
    fn from_identity(identity: &EmbeddingIdentity) -> Option<Self> {
        Some(Self {
            provider_id: identity.provider_id.clone(),
            model_id: identity.model_id.clone(),
            model_version: identity.model_version.clone(),
            dim: u32::try_from(identity.dim).ok()?,
        })
    }
}

/// One query embedding and its serving identity for frame assembly.
#[derive(Debug, Clone, JsObject)]
pub struct FrameVectorQueryView {
    /// Dense query embedding vector of finite numbers.
    pub vector: Vec<f64>,
    /// Embedding identity verifying vector compatibility.
    pub identity: FrameEmbeddingIdentityView,
}

/// One discovered local embedding server and the models its embeddings probe validated.
#[derive(Debug, Clone, JsObject)]
pub struct DiscoveredLocalView {
    /// The provider preset id matching the discovered server family.
    pub preset: String,
    /// The canonical provider identifier for that family.
    pub provider_id: String,
    /// The discovered OpenAI-compatible embeddings endpoint URL.
    pub endpoint: String,
    /// Model identifiers listed by the server's listing endpoint that the embeddings probe validated.
    pub models: Vec<String>,
}

impl From<DiscoveredLocal> for DiscoveredLocalView {
    fn from(local: DiscoveredLocal) -> Self {
        Self {
            preset: local.preset.provider_id().to_owned(),
            provider_id: local.provider_id.to_owned(),
            endpoint: local.endpoint,
            models: local.models,
        }
    }
}

/// The `mindcore-embed` Native Shell module.
#[module]
pub struct MindcoreEmbed;

#[module(flat)]
impl MindcoreEmbed {
    /// Installs the optional embedder on `client` before `openMind()` runs.
    ///
    /// Never performs network I/O on the engine thread. A disabled or invalid
    /// configuration, or an endpoint without a cached canonical serving
    /// identity, clears the embedder so retrieval stays lexical. `probe` and
    /// `embed` learn and cache the identity off the engine thread before a
    /// later attach uses it.
    #[overload(fn(client: JsonValue, config: EmbedderConfig))]
    pub fn attach(client: Instance<MindcoreClient>, config: EmbedderConfig) {
        if client.is_disposed() {
            return;
        }
        client.with_mut(|client| client.set_embedder(embedder_for_attach(&config)));
    }

    /// Embeds `text` and answers the vector query, or `null` on any failure or
    /// when semantic retrieval is disabled. Runs off the engine thread.
    pub async fn embed(config: EmbedderConfig, text: String) -> Option<FrameVectorQueryView> {
        if !config.enabled || text.is_empty() {
            return None;
        }
        let resolved = Resolved::parse(&config)?;
        let key = resolved.key();
        let provider_id = resolved.provider_id.clone();
        let model = resolved.model.clone();
        let embedder_config = resolved.http_config(config.api_key, None);
        let produced = run_blocking(move || -> Option<(Vec<f32>, EmbeddingIdentity)> {
            let embedder = HttpEmbedder::new(embedder_config).ok()?;
            let vector = embedder
                .embed_blocking(std::slice::from_ref(&text))
                .ok()?
                .into_iter()
                .next()?;
            let identity =
                identity_for_provider(&provider_id, &model, DEFAULT_MODEL_VERSION, vector.len())
                    .ok()?;
            Some((vector, identity))
        })
        .await;
        let (vector, identity) = produced.flatten()?;
        cache_identity(&key, &identity);
        Some(FrameVectorQueryView {
            vector: vector.into_iter().map(f64::from).collect(),
            identity: FrameEmbeddingIdentityView::from_identity(&identity)?,
        })
    }

    /// Embeds a fixed short probe text; `true` on a valid vector and caches
    /// the learned identity, otherwise `false`. Runs off the engine thread and
    /// still probes while semantic retrieval is disabled.
    pub async fn probe(config: EmbedderConfig) -> bool {
        let Some(resolved) = Resolved::parse(&config) else {
            return false;
        };
        let key = resolved.key();
        let embedder_config = resolved.http_config(config.api_key, None);
        let learned = run_blocking(move || -> Option<EmbeddingIdentity> {
            let embedder = HttpEmbedder::new(embedder_config).ok()?;
            embedder.probe().ok()
        })
        .await
        .flatten();
        let Some(identity) = learned else {
            return false;
        };
        cache_identity(&key, &identity);
        true
    }

    /// Probes loopback Ollama and LM Studio servers and returns the ones that
    /// answer a valid embeddings probe. Runs off the engine thread.
    pub async fn discover_local() -> Vec<DiscoveredLocalView> {
        run_blocking(|| {
            mindcore_embed::discover_local()
                .into_iter()
                .map(DiscoveredLocalView::from)
                .collect()
        })
        .await
        .unwrap_or_default()
    }
}

/// The validated embedding settings shared by attach, probe and embed.
struct Resolved {
    preset: ProviderPreset,
    provider_id: String,
    provider_id_override: Option<String>,
    endpoint: String,
    model: String,
}

impl Resolved {
    fn parse(config: &EmbedderConfig) -> Option<Self> {
        let preset = preset_for(config.preset.as_deref())?;
        let provider_id_override = match config.provider_id.as_deref() {
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
                    return None;
                }
                Some(trimmed.to_owned())
            }
            None => None,
        };
        let provider_id = provider_id_override
            .clone()
            .unwrap_or_else(|| preset.provider_id().to_owned());
        Some(Self {
            preset,
            provider_id,
            provider_id_override,
            endpoint: config.endpoint.trim().to_owned(),
            model: config.model.trim().to_owned(),
        })
    }

    fn key(&self) -> CacheKey {
        (
            self.endpoint.clone(),
            self.provider_id.clone(),
            self.model.clone(),
        )
    }

    fn http_config(&self, api_key: Option<String>, dim: Option<usize>) -> HttpEmbedderConfig {
        HttpEmbedderConfig {
            endpoint: self.endpoint.clone(),
            model: self.model.clone(),
            provider: self.preset,
            provider_id_override: self.provider_id_override.clone(),
            model_version: DEFAULT_MODEL_VERSION.to_owned(),
            dim,
            api_key,
            limits: DEFAULT_LIMITS,
            batch_size: DEFAULT_BATCH_SIZE,
        }
    }
}

fn preset_for(raw: Option<&str>) -> Option<ProviderPreset> {
    match raw {
        None => Some(ProviderPreset::OpenAiCompat),
        Some(value) => ProviderPreset::from_id(value),
    }
}

/// The embedder `attach` installs: only an enabled, valid endpoint and model
/// with a cached canonical serving identity, so the engine thread never touches
/// the network.
fn embedder_for_attach(config: &EmbedderConfig) -> Option<Arc<dyn Embedder>> {
    if !config.enabled {
        return None;
    }
    let resolved = Resolved::parse(config)?;
    let identity = cached_identity(&resolved.key())?;
    let http_config = resolved.http_config(config.api_key.clone(), Some(identity.dim));
    let embedder = HttpEmbedder::new(http_config).ok()?;
    if embedder.identity() != Some(&identity) {
        return None;
    }
    let embedder: Arc<dyn Embedder> = Arc::new(embedder);
    Some(embedder)
}

fn cached_identity(key: &CacheKey) -> Option<EmbeddingIdentity> {
    IDENTITY_CACHE
        .lock()
        .ok()
        .and_then(|cache| cache.get(key).cloned())
}

fn cache_identity(key: &CacheKey, identity: &EmbeddingIdentity) {
    if let Ok(mut cache) = IDENTITY_CACHE.lock() {
        cache.insert(key.clone(), identity.clone());
    }
}

/// Runs blocking HTTP work off the engine thread, preferring Tokio's blocking
/// pool and falling back to a short-lived thread where no runtime is active.
async fn run_blocking<T, F>(work: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle.spawn_blocking(work).await.ok(),
        Err(_) => std::thread::Builder::new()
            .name("mindcore-embed".to_owned())
            .spawn(work)
            .ok()?
            .join()
            .ok(),
    }
}

/// `native` registers the module's flat export set: the single entry `"mindcore-embed"`.
#[native_module("mindcore-embed")]
fn native(registry: &mut Registry) {
    registry.module::<MindcoreEmbed>();
}

#[cfg(test)]
mod tests {
    use nsh_core::element::description::{ExportKind, SetDescription};

    use super::*;

    static CACHE_LOCK: Mutex<()> = Mutex::new(());
    const MODEL: &str = "nomic-embed-text";

    fn lock_cache() -> std::sync::MutexGuard<'static, ()> {
        CACHE_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn config(endpoint: &str) -> EmbedderConfig {
        EmbedderConfig {
            enabled: true,
            endpoint: endpoint.to_owned(),
            model: MODEL.to_owned(),
            preset: None,
            provider_id: None,
            api_key: None,
        }
    }

    fn seed_identity(
        endpoint: &str,
        provider_id: &str,
        model: &str,
        dim: usize,
    ) -> EmbeddingIdentity {
        let identity = identity_for_provider(provider_id, model, DEFAULT_MODEL_VERSION, dim)
            .expect("identity");
        cache_identity(
            &(
                endpoint.to_owned(),
                provider_id.to_owned(),
                model.to_owned(),
            ),
            &identity,
        );
        identity
    }

    #[test]
    fn the_module_exports_the_flat_surface() {
        let set = SetDescription::of(&registry()).expect("the module registers one specifier");
        assert_eq!(set.specifier, "mindcore-embed");
        assert_eq!(set.undocumented, Vec::<String>::new());
        let mut functions: Vec<&str> = set.exports_of(ExportKind::Function).collect();
        functions.sort_unstable();
        assert_eq!(functions, ["attach", "discoverLocal", "embed", "probe"]);
        // The module's `attach` signature names `MindcoreClient`, so nsh registers it and
        // the classes its signatures name for JS.
        let classes: Vec<&str> = set.exports_of(ExportKind::Class).collect();
        assert_eq!(classes, ["MindHandle", "MindcoreClient"]);
        assert_eq!(set.exports_of(ExportKind::Module).count(), 0);
        assert_eq!(set.exports_of(ExportKind::Component).count(), 0);
        assert_eq!(set.exports_of(ExportKind::Value).count(), 0);
    }

    #[test]
    fn preset_defaults_to_openai_compat_and_explicit_ids_parse() {
        assert_eq!(preset_for(None), Some(ProviderPreset::OpenAiCompat));
        assert_eq!(preset_for(Some("openai")), Some(ProviderPreset::OpenAi));
        assert_eq!(preset_for(Some("ollama")), Some(ProviderPreset::Ollama));
        assert_eq!(
            preset_for(Some("lm-studio")),
            Some(ProviderPreset::LmStudio)
        );
        assert_eq!(
            preset_for(Some("openai-compat")),
            Some(ProviderPreset::OpenAiCompat)
        );
        assert_eq!(preset_for(Some("unknown")), None);
        assert_eq!(preset_for(Some("")), None);
    }

    #[test]
    fn debug_redacts_the_api_key() {
        let mut cfg = config("http://127.0.0.1:9/v1/embeddings");
        cfg.api_key = Some("sk-loopback-secret".to_owned());
        let debug = format!("{cfg:?}");
        assert!(!debug.contains("sk-loopback-secret"));
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn attach_installs_nothing_without_a_cached_identity() {
        let _guard = lock_cache();
        let endpoint = "http://127.0.0.1:9/uncached-attach-test/v1/embeddings";
        assert!(embedder_for_attach(&config(endpoint)).is_none());
    }

    #[test]
    fn attach_installs_the_embedder_for_a_cached_identity() {
        let _guard = lock_cache();
        let endpoint = "http://127.0.0.1:9/cached-attach-test/v1/embeddings";
        seed_identity(endpoint, "openai-compat", MODEL, 4);
        let embedder = embedder_for_attach(&config(endpoint)).expect("a cached identity installs");
        let identity = embedder
            .identity()
            .expect("identity on the installed embedder");
        assert_eq!(identity.provider_id, "openai-compat");
        assert_eq!(identity.model_id, MODEL);
        assert_eq!(identity.model_version, "1");
        assert_eq!(identity.dim, 4);

        // A different preset, provider override or model has no cached identity yet.
        let mut other_preset = config(endpoint);
        other_preset.preset = Some("ollama".to_owned());
        assert!(embedder_for_attach(&other_preset).is_none());
        let mut other_model = config(endpoint);
        other_model.model = "other-model".to_owned();
        assert!(embedder_for_attach(&other_model).is_none());
        let mut override_provider = config(endpoint);
        override_provider.preset = Some("ollama".to_owned());
        override_provider.provider_id = Some("custom-provider".to_owned());
        assert!(embedder_for_attach(&override_provider).is_none());

        // Cached identities key on the canonical provider id, preset or override.
        seed_identity(endpoint, "ollama", MODEL, 3);
        let embedder =
            embedder_for_attach(&other_preset).expect("the ollama preset identity installs");
        assert_eq!(embedder.identity().map(|identity| identity.dim), Some(3));
        assert_eq!(
            embedder
                .identity()
                .map(|identity| identity.provider_id.as_str()),
            Some("ollama")
        );
        seed_identity(endpoint, "custom-provider", MODEL, 2);
        override_provider.provider_id = Some(" custom-provider ".to_owned());
        let embedder =
            embedder_for_attach(&override_provider).expect("the explicit override installs");
        let identity = embedder.identity().expect("override identity");
        assert_eq!(identity.provider_id, "custom-provider");
        assert_eq!(identity.dim, 2);
    }

    #[test]
    fn attach_installs_each_cached_identity_for_its_own_key() {
        let _guard = lock_cache();
        let endpoint = "http://127.0.0.1:9/multi-key-attach-test/v1/embeddings";
        seed_identity(endpoint, "openai-compat", MODEL, 4);
        seed_identity(endpoint, "ollama", "other-model", 3);

        let first = embedder_for_attach(&config(endpoint)).expect("openai-compat identity");
        assert_eq!(first.identity().map(|identity| identity.dim), Some(4));
        assert_eq!(
            first
                .identity()
                .map(|identity| identity.provider_id.as_str()),
            Some("openai-compat")
        );

        let mut second_config = config(endpoint);
        second_config.preset = Some("ollama".to_owned());
        second_config.model = "other-model".to_owned();
        let second = embedder_for_attach(&second_config).expect("ollama identity");
        assert_eq!(second.identity().map(|identity| identity.dim), Some(3));
        assert_eq!(
            second
                .identity()
                .map(|identity| identity.provider_id.as_str()),
            Some("ollama")
        );

        // Updating one key leaves the other key intact.
        seed_identity(endpoint, "ollama", "other-model", 5);
        let first = embedder_for_attach(&config(endpoint)).expect("openai-compat still cached");
        assert_eq!(first.identity().map(|identity| identity.dim), Some(4));
        let second = embedder_for_attach(&second_config).expect("ollama updated");
        assert_eq!(second.identity().map(|identity| identity.dim), Some(5));
    }

    #[test]
    fn attach_clears_the_embedder_while_disabled_or_invalid() {
        let _guard = lock_cache();
        let endpoint = "http://127.0.0.1:9/disabled-attach-test/v1/embeddings";
        seed_identity(endpoint, "openai-compat", MODEL, 4);
        let mut disabled = config(endpoint);
        disabled.enabled = false;
        assert!(embedder_for_attach(&disabled).is_none());
        assert!(embedder_for_attach(&config("ftp://127.0.0.1/e")).is_none());
        assert!(embedder_for_attach(&config("")).is_none());
        let mut no_model = config(endpoint);
        no_model.model = "   ".to_owned();
        assert!(embedder_for_attach(&no_model).is_none());
        let mut bad_preset = config(endpoint);
        bad_preset.preset = Some("not-a-preset".to_owned());
        assert!(embedder_for_attach(&bad_preset).is_none());
        let mut blank_override = config(endpoint);
        blank_override.provider_id = Some("  ".to_owned());
        assert!(embedder_for_attach(&blank_override).is_none());
        let mut bad_key = config(endpoint);
        bad_key.api_key = Some("has space".to_owned());
        assert!(embedder_for_attach(&bad_key).is_none());
    }

    #[test]
    fn discovered_local_view_maps_canonical_fields() {
        let view = DiscoveredLocalView::from(DiscoveredLocal {
            preset: ProviderPreset::Ollama,
            provider_id: "ollama",
            endpoint: "http://127.0.0.1:11434/v1/embeddings".to_owned(),
            models: vec![MODEL.to_owned()],
        });
        assert_eq!(view.preset, "ollama");
        assert_eq!(view.provider_id, "ollama");
        assert_eq!(view.endpoint, "http://127.0.0.1:11434/v1/embeddings");
        assert_eq!(view.models, vec![MODEL.to_owned()]);
    }
}
