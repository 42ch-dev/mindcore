//! The private `viewer-embedder` Native Shell module: optional
//! OpenAI-compatible embeddings for Mind Viewer.
//!
//! The module installs a Rust embedder on a `MindcoreClient` before a Mind is
//! opened (`attach`), answers a vector query for the context preview (`embed`)
//! and probes an endpoint (`probe`). `attach` is synchronous and never performs
//! network I/O: it installs the embedder only when the enabled endpoint has a
//! cached serving identity learned earlier by `probe` or `embed`, which run off
//! the engine thread. Every network, HTTP, parse, timeout and shape failure
//! becomes `SpiError::EmbeddingsUnavailable` or `null`/`false`, so Mind
//! retrieval falls back to lexical matching instead of rejecting.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use mindcore_nshm::MindcoreClient;
use mindcore_spi::{Embedder, EmbeddingIdentity, SpiError};
use nsh_core::element::{module, native_module, Instance, JsObject, Registry};
use nsh_core::JsonValue;

mod core;

const PROVIDER_ID: &str = "viewer-embedder";
const MODEL_VERSION: &str = "1";

/// The one cached serving identity for the last endpoint and model that answered.
static IDENTITY_CACHE: Mutex<Option<(CacheKey, EmbeddingIdentity)>> = Mutex::new(None);

type CacheKey = (String, String);

/// The optional semantic retrieval settings the application keeps.
#[derive(Debug, Clone, JsObject)]
pub struct EmbedderConfig {
    /// Whether optional semantic retrieval is enabled.
    pub enabled: bool,
    /// The OpenAI-compatible embeddings endpoint URL.
    pub endpoint: String,
    /// The embedding model name sent in each request.
    pub model: String,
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

/// One query embedding and its serving identity for frame assembly.
#[derive(Debug, Clone, JsObject)]
pub struct FrameVectorQueryView {
    /// Dense query embedding vector of finite numbers.
    pub vector: Vec<f64>,
    /// Embedding identity verifying vector compatibility.
    pub identity: FrameEmbeddingIdentityView,
}

/// The `viewer-embedder` Native Shell module.
#[module]
pub struct ViewerEmbedder;

#[module(flat)]
impl ViewerEmbedder {
    /// Installs the optional embedder on `client` before `openMind()` runs.
    ///
    /// Never performs network I/O on the engine thread. A disabled or invalid
    /// configuration, or an endpoint without a cached serving identity, clears
    /// the embedder so retrieval stays lexical. `probe` and `embed` learn and
    /// cache the identity off the engine thread before a later attach uses it.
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
        let (endpoint, model) = validate_config(&config)?;
        let request_endpoint = endpoint.clone();
        let request_model = model.clone();
        let vector = match run_blocking(move || {
            core::embed_one_blocking(&request_endpoint, &request_model, &text)
        })
        .await
        {
            Some(Ok(vector)) => vector,
            _ => return None,
        };
        if !usable_vector(&vector) {
            return None;
        }
        cache_identity(&endpoint, &model, &identity_of(&model, vector.len()));
        Some(view_of(&model, vector))
    }

    /// Embeds a fixed short probe text; `true` on a valid vector and caches
    /// the learned identity, otherwise `false`. Runs off the engine thread and
    /// still probes while semantic retrieval is disabled (`检查连接`).
    pub async fn probe(config: EmbedderConfig) -> bool {
        let Some((endpoint, model)) = validate_config(&config) else {
            return false;
        };
        let request_endpoint = endpoint.clone();
        let request_model = model.clone();
        let vector = match run_blocking(move || {
            core::embed_one_blocking(&request_endpoint, &request_model, core::PROBE_TEXT)
        })
        .await
        {
            Some(Ok(vector)) => vector,
            _ => return false,
        };
        if !usable_vector(&vector) {
            return false;
        }
        cache_identity(&endpoint, &model, &identity_of(&model, vector.len()));
        true
    }
}

/// Validates the endpoint and model of a config, returning both trimmed.
fn validate_config(config: &EmbedderConfig) -> Option<(String, String)> {
    let endpoint = core::validate_endpoint(&config.endpoint).ok()?;
    let model = core::validate_model(&config.model).ok()?;
    Some((endpoint, model))
}

/// The embedder `attach` installs: only an enabled, valid endpoint and model
/// with a cached serving identity, so the engine thread never touches the network.
fn embedder_for_attach(config: &EmbedderConfig) -> Option<Arc<dyn Embedder>> {
    if !config.enabled {
        return None;
    }
    let (endpoint, model) = validate_config(config)?;
    let identity = cached_identity(&endpoint, &model)?;
    Some(Arc::new(OpenAiCompatibleEmbedder {
        endpoint,
        model,
        identity,
    }))
}

/// The OpenAI-compatible embedder installed on a Mindcore client.
struct OpenAiCompatibleEmbedder {
    endpoint: String,
    model: String,
    identity: EmbeddingIdentity,
}

#[async_trait]
impl Embedder for OpenAiCompatibleEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let count = texts.len();
        let dim = self.identity.dim;
        let endpoint = self.endpoint.clone();
        let model = self.model.clone();
        let input = texts.to_vec();
        let result =
            run_blocking(move || core::embed_batch_blocking(&endpoint, &model, &input, Some(dim)))
                .await;
        let vectors = match result {
            Some(Ok(vectors)) => vectors,
            _ => return Err(SpiError::EmbeddingsUnavailable),
        };
        if vectors.len() != count {
            return Err(SpiError::EmbeddingsUnavailable);
        }
        let mut out = Vec::with_capacity(count);
        for vector in vectors {
            if vector.len() != dim {
                return Err(SpiError::EmbeddingsUnavailable);
            }
            let mut converted = Vec::with_capacity(dim);
            for value in vector {
                let value = value as f32;
                if !value.is_finite() {
                    return Err(SpiError::EmbeddingsUnavailable);
                }
                converted.push(value);
            }
            if converted.iter().all(|value| *value == 0.0) {
                return Err(SpiError::EmbeddingsUnavailable);
            }
            out.push(converted);
        }
        Ok(out)
    }
}

fn identity_of(model: &str, dim: usize) -> EmbeddingIdentity {
    EmbeddingIdentity {
        provider_id: PROVIDER_ID.to_owned(),
        model_id: model.to_owned(),
        model_version: MODEL_VERSION.to_owned(),
        dim,
    }
}

fn view_of(model: &str, vector: Vec<f64>) -> FrameVectorQueryView {
    FrameVectorQueryView {
        identity: FrameEmbeddingIdentityView {
            provider_id: PROVIDER_ID.to_owned(),
            model_id: model.to_owned(),
            model_version: MODEL_VERSION.to_owned(),
            dim: vector.len() as u32,
        },
        vector,
    }
}

fn usable_vector(vector: &[f64]) -> bool {
    !vector.is_empty()
        && vector.len() <= u32::MAX as usize
        && vector.iter().all(|value| value.is_finite())
        && vector.iter().any(|value| *value != 0.0)
}

fn cached_identity(endpoint: &str, model: &str) -> Option<EmbeddingIdentity> {
    let key = (endpoint.to_owned(), model.to_owned());
    IDENTITY_CACHE.lock().ok().and_then(|cache| {
        cache
            .as_ref()
            .filter(|(cached_key, _)| *cached_key == key)
            .map(|(_, identity)| identity.clone())
    })
}

fn cache_identity(endpoint: &str, model: &str, identity: &EmbeddingIdentity) {
    if let Ok(mut cache) = IDENTITY_CACHE.lock() {
        *cache = Some(((endpoint.to_owned(), model.to_owned()), identity.clone()));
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
            .name("viewer-embedder".to_owned())
            .spawn(work)
            .ok()?
            .join()
            .ok(),
    }
}

/// `native` registers the module's flat export set: the single entry `"viewer-embedder"`.
#[native_module("viewer-embedder")]
fn native(registry: &mut Registry) {
    registry.module::<ViewerEmbedder>();
}

#[cfg(test)]
mod tests {
    use nsh_core::element::description::{ExportKind, SetDescription};

    use super::*;

    #[test]
    fn the_module_exports_the_flat_surface() {
        let set = SetDescription::of(&registry()).expect("the module registers one specifier");
        assert_eq!(set.specifier, "viewer-embedder");
        assert_eq!(set.undocumented, Vec::<String>::new());
        let functions: Vec<&str> = set.exports_of(ExportKind::Function).collect();
        assert_eq!(functions, ["attach", "embed", "probe"]);
    }

    static CACHE_LOCK: Mutex<()> = Mutex::new(());

    const MODEL: &str = "nomic-embed-text";

    fn config(enabled: bool, endpoint: &str) -> EmbedderConfig {
        EmbedderConfig {
            enabled,
            endpoint: endpoint.to_owned(),
            model: MODEL.to_owned(),
        }
    }

    #[test]
    fn attach_installs_nothing_without_a_cached_identity() {
        let _guard = CACHE_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let endpoint = "http://127.0.0.1:9/uncached-attach-test/v1/embeddings";
        assert!(embedder_for_attach(&config(true, endpoint)).is_none());
    }

    #[test]
    fn attach_installs_the_embedder_for_a_cached_identity() {
        let _guard = CACHE_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let endpoint = "http://127.0.0.1:9/cached-attach-test/v1/embeddings";
        cache_identity(endpoint, MODEL, &identity_of(MODEL, 4));
        let embedder =
            embedder_for_attach(&config(true, endpoint)).expect("a cached identity installs");
        assert_eq!(embedder.identity().map(|identity| identity.dim), Some(4));
        assert_eq!(
            embedder
                .identity()
                .map(|identity| identity.model_id.as_str()),
            Some(MODEL)
        );
        // A different model under the same endpoint has no cached identity yet.
        let mut other = config(true, endpoint);
        other.model = "other-model".to_owned();
        assert!(embedder_for_attach(&other).is_none());
    }

    #[test]
    fn attach_clears_the_embedder_while_disabled_or_invalid() {
        let _guard = CACHE_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let endpoint = "http://127.0.0.1:9/disabled-attach-test/v1/embeddings";
        cache_identity(endpoint, MODEL, &identity_of(MODEL, 4));
        assert!(embedder_for_attach(&config(false, endpoint)).is_none());
        assert!(embedder_for_attach(&config(true, "ftp://127.0.0.1/e")).is_none());
        assert!(embedder_for_attach(&config(true, "")).is_none());
        let mut no_model = config(true, endpoint);
        no_model.model = "   ".to_owned();
        assert!(embedder_for_attach(&no_model).is_none());
    }

    #[test]
    fn disabled_embed_returns_none_without_network() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let address = listener.local_addr().expect("local address");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let endpoint = format!("http://{address}/v1/embeddings");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a current-thread runtime");
        let answer = runtime.block_on(ViewerEmbedder::embed(
            config(false, &endpoint),
            "query".to_owned(),
        ));
        assert!(answer.is_none());
        assert_eq!(
            listener.accept().expect_err("no connection arrives").kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn the_generated_declarations_are_the_bound_surface() {
        let set = SetDescription::of(&registry()).expect("the module registers one specifier");
        let dts = &set.declarations;
        for expected in [
            "export declare function attach(client: unknown, config: EmbedderConfig): void;",
            "export declare function embed(config: EmbedderConfig, text: string): Promise<FrameVectorQueryView | null>;",
            "export declare function probe(config: EmbedderConfig): Promise<boolean>;",
            "export interface EmbedderConfig {",
            "export interface FrameEmbeddingIdentityView {",
            "export interface FrameVectorQueryView {",
            "enabled: boolean;",
            "endpoint: string;",
            "model: string;",
            "providerId: string;",
            "modelId: string;",
            "modelVersion: string;",
            "dim: number;",
            "vector: (number)[];",
            "identity: FrameEmbeddingIdentityView;",
        ] {
            assert!(dts.contains(expected), "missing `{expected}` in:\n{dts}");
        }
    }
}
