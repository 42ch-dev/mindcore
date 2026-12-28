//! The private `viewer-embedder` Native Shell module: optional
//! OpenAI-compatible embeddings for Mind Viewer.
//!
//! The module installs a Rust embedder on a `MindcoreClient` before a Mind is
//! opened (`attach`), answers a vector query for the context preview (`embed`)
//! and probes an endpoint (`probe`). Every network, HTTP, parse, timeout and
//! shape failure becomes `SpiError::EmbeddingsUnavailable` or `null`/`false`,
//! so Mind retrieval falls back to lexical matching instead of rejecting.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use mindcore_nshm::MindcoreClient;
use mindcore_spi::{Embedder, EmbeddingIdentity, SpiError};
use nsh_core::element::{module, native_module, Instance, JsObject, Registry};
use nsh_core::JsonValue;

mod core;

const PROVIDER_ID: &str = "viewer-embedder";
const MODEL_ID: &str = "openai-compatible";
const MODEL_VERSION: &str = "1";

/// The one cached serving identity for the last endpoint that answered.
static IDENTITY_CACHE: Mutex<Option<(String, EmbeddingIdentity)>> = Mutex::new(None);

/// The optional semantic retrieval settings the application keeps.
#[derive(Debug, Clone, JsObject)]
pub struct EmbedderConfig {
    /// Whether optional semantic retrieval is enabled.
    pub enabled: bool,
    /// The OpenAI-compatible embeddings endpoint URL.
    pub endpoint: String,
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
    /// A disabled or invalid configuration clears the embedder. An enabled
    /// endpoint reuses its cached identity or performs one bounded probe to
    /// learn the dimension; a failed probe clears the embedder so retrieval
    /// stays lexical.
    #[overload(fn(client: JsonValue, config: EmbedderConfig))]
    pub fn attach(client: Instance<MindcoreClient>, config: EmbedderConfig) {
        if client.is_disposed() {
            return;
        }
        if !config.enabled {
            client.with_mut(|client| client.set_embedder(None));
            return;
        }
        let Some(endpoint) = core::validate_endpoint(&config.endpoint).ok() else {
            client.with_mut(|client| client.set_embedder(None));
            return;
        };
        let identity = match cached_identity(&endpoint) {
            Some(identity) => identity,
            None => match core::embed_one_blocking(&endpoint, core::PROBE_TEXT) {
                Ok(vector) if usable_vector(&vector) => {
                    let identity = identity_of(vector.len());
                    cache_identity(&endpoint, &identity);
                    identity
                }
                _ => {
                    client.with_mut(|client| client.set_embedder(None));
                    return;
                }
            },
        };
        client.with_mut(|client| {
            client.set_embedder(Some(Arc::new(OpenAiCompatibleEmbedder {
                endpoint,
                identity,
            })));
        });
    }

    /// Embeds `text` and answers the vector query, or `null` on any failure.
    pub async fn embed(config: EmbedderConfig, text: String) -> Option<FrameVectorQueryView> {
        if text.is_empty() {
            return None;
        }
        let endpoint = core::validate_endpoint(&config.endpoint).ok()?;
        let request_endpoint = endpoint.clone();
        let vector =
            match run_blocking(move || core::embed_one_blocking(&request_endpoint, &text)).await {
                Some(Ok(vector)) => vector,
                _ => return None,
            };
        if !usable_vector(&vector) {
            return None;
        }
        cache_identity(&endpoint, &identity_of(vector.len()));
        Some(view_of(vector))
    }

    /// Embeds a fixed short probe text; `true` on a valid vector and caches
    /// the learned identity, otherwise `false`.
    pub async fn probe(config: EmbedderConfig) -> bool {
        let Ok(endpoint) = core::validate_endpoint(&config.endpoint) else {
            return false;
        };
        let request_endpoint = endpoint.clone();
        let vector = match run_blocking(move || {
            core::embed_one_blocking(&request_endpoint, core::PROBE_TEXT)
        })
        .await
        {
            Some(Ok(vector)) => vector,
            _ => return false,
        };
        if !usable_vector(&vector) {
            return false;
        }
        cache_identity(&endpoint, &identity_of(vector.len()));
        true
    }
}

/// The OpenAI-compatible embedder installed on a Mindcore client.
struct OpenAiCompatibleEmbedder {
    endpoint: String,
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
        let input = texts.to_vec();
        let result =
            run_blocking(move || core::embed_batch_blocking(&endpoint, &input, Some(dim))).await;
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

fn identity_of(dim: usize) -> EmbeddingIdentity {
    EmbeddingIdentity {
        provider_id: PROVIDER_ID.to_owned(),
        model_id: MODEL_ID.to_owned(),
        model_version: MODEL_VERSION.to_owned(),
        dim,
    }
}

fn view_of(vector: Vec<f64>) -> FrameVectorQueryView {
    FrameVectorQueryView {
        identity: FrameEmbeddingIdentityView {
            provider_id: PROVIDER_ID.to_owned(),
            model_id: MODEL_ID.to_owned(),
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

fn cached_identity(endpoint: &str) -> Option<EmbeddingIdentity> {
    IDENTITY_CACHE.lock().ok().and_then(|cache| {
        cache
            .as_ref()
            .filter(|(cached_endpoint, _)| cached_endpoint == endpoint)
            .map(|(_, identity)| identity.clone())
    })
}

fn cache_identity(endpoint: &str, identity: &EmbeddingIdentity) {
    if let Ok(mut cache) = IDENTITY_CACHE.lock() {
        *cache = Some((endpoint.to_owned(), identity.clone()));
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
            "providerId: string;",
            "modelId: string;",
            "modelVersion: string;",
            "dim: number;",
            "vector: (number)[];",
            "identity: FrameEmbeddingIdentityView;",
        ] {
            assert!(
                dts.contains(expected),
                "missing `{expected}` in:\n{dts}"
            );
        }
    }
}
