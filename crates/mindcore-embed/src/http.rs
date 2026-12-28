//! Layer 1: the blocking OpenAI-compatible embeddings client over `ureq` + rustls.
//!
//! No ambient environment variable or proxy is used, no redirect is followed, and no
//! credential is read unless the caller configures one explicitly. Every failure maps to a
//! typed [`HttpEmbedderError`] and fails closed at the [`mindcore_spi::Embedder`] boundary.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use mindcore_spi::{Embedder, EmbeddingIdentity, SpiError};
use thiserror::Error;

use crate::identity::{
    identity_for_provider, IdentityError, ProviderPreset, DEFAULT_MODEL_VERSION,
};

/// The fixed short probe text used to learn a serving identity and check connectivity.
pub const PROBE_TEXT: &str = "probe";

/// The default number of texts sent in one request when a config leaves `batch_size` at zero.
pub const DEFAULT_BATCH_SIZE: usize = 32;

/// The production request bounds: a bounded total time, connect time and response body.
pub const DEFAULT_LIMITS: Limits = Limits {
    total: Duration::from_secs(10),
    connect: Duration::from_secs(3),
    max_response_bytes: 4 * 1024 * 1024,
};

/// Request bounds applied to one blocking embeddings call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The whole exchange, including reading the response body.
    pub total: Duration,
    /// Connect and TLS setup only.
    pub connect: Duration,
    /// Largest accepted response body in bytes.
    pub max_response_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        DEFAULT_LIMITS
    }
}

/// A sanitized failure category; details include neither the endpoint nor any API key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum HttpEmbedderError {
    /// The endpoint is not an absolute `http://` or `https://` URL with a host.
    #[error("invalid embeddings endpoint")]
    InvalidEndpoint,
    /// An input text, model, provider, version, limit or batch size was invalid or empty.
    #[error("invalid embedding input")]
    InvalidInput,
    /// The request or response read elapsed past its bound.
    #[error("embedding request timed out")]
    Timeout,
    /// DNS, connect, TLS or transport failed.
    #[error("embedding network failure")]
    Network,
    /// The server answered a non-2xx status.
    #[error("embedding provider returned a non-success status")]
    Status,
    /// The response body crossed the byte cap.
    #[error("embedding response exceeded the size limit")]
    TooLarge,
    /// The response was not JSON or did not carry `data[].embedding`.
    #[error("embedding response was malformed")]
    Malformed,
    /// The returned vectors did not match count, shape, finiteness or dimension.
    #[error("embedding response had an invalid vector shape")]
    Shape,
}

/// Builder input for one [`HttpEmbedder`].
#[derive(Clone)]
pub struct HttpEmbedderConfig {
    /// The OpenAI-compatible embeddings endpoint URL.
    pub endpoint: String,
    /// The embedding model name sent in each request.
    pub model: String,
    /// The provider preset the canonical identity is derived from.
    pub provider: ProviderPreset,
    /// Optional explicit provider id override (trimmed and non-empty).
    pub provider_id_override: Option<String>,
    /// The model version pin; empty defaults to `"1"`.
    pub model_version: String,
    /// Optional pre-known dimension, allowing use without a probe.
    pub dim: Option<usize>,
    /// Optional explicit Bearer API key; never logged or shown in `Debug`.
    pub api_key: Option<String>,
    /// Request bounds.
    pub limits: Limits,
    /// Texts per request; zero selects [`DEFAULT_BATCH_SIZE`].
    pub batch_size: usize,
}

impl fmt::Debug for HttpEmbedderConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpEmbedderConfig")
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("provider", &self.provider)
            .field("provider_id_override", &self.provider_id_override)
            .field("model_version", &self.model_version)
            .field("dim", &self.dim)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("limits", &self.limits)
            .field("batch_size", &self.batch_size)
            .finish()
    }
}

/// The blocking OpenAI-compatible embedder with its validated configuration.
#[derive(Clone)]
pub struct HttpEmbedder {
    endpoint: String,
    model: String,
    provider_id: String,
    model_version: String,
    api_key: Option<String>,
    limits: Limits,
    batch_size: usize,
    identity: Option<EmbeddingIdentity>,
    agent: ureq::Agent,
}

impl fmt::Debug for HttpEmbedder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpEmbedder")
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("provider_id", &self.provider_id)
            .field("model_version", &self.model_version)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("limits", &self.limits)
            .field("batch_size", &self.batch_size)
            .field("identity", &self.identity)
            .finish()
    }
}

impl HttpEmbedder {
    /// Validates the config and builds the embedder without performing any network I/O.
    pub fn new(config: HttpEmbedderConfig) -> Result<Self, HttpEmbedderError> {
        let endpoint = validate_endpoint(&config.endpoint)?;
        let model = validate_identifier(&config.model, HttpEmbedderError::InvalidInput)?;
        let provider_id = match config.provider_id_override.as_deref() {
            Some(raw) => validate_identifier(raw, HttpEmbedderError::InvalidInput)?,
            None => config.provider.provider_id().to_owned(),
        };
        let model_version = if config.model_version.trim().is_empty() {
            DEFAULT_MODEL_VERSION.to_owned()
        } else {
            validate_identifier(&config.model_version, HttpEmbedderError::InvalidInput)?
        };
        let api_key = match config.api_key.as_deref() {
            Some(raw) => Some(validate_api_key(raw)?),
            None => None,
        };
        let limits = config.limits;
        if limits.total.is_zero() || limits.connect.is_zero() || limits.max_response_bytes == 0 {
            return Err(HttpEmbedderError::InvalidInput);
        }
        let batch_size = if config.batch_size == 0 {
            DEFAULT_BATCH_SIZE
        } else {
            config.batch_size
        };
        let identity = match config.dim {
            Some(0) => return Err(HttpEmbedderError::InvalidInput),
            Some(dim) => Some(
                identity_for_provider(&provider_id, &model, &model_version, dim)
                    .map_err(identity_error)?,
            ),
            None => None,
        };
        let agent = agent_for(limits);
        Ok(Self {
            endpoint,
            model,
            provider_id,
            model_version,
            api_key,
            limits,
            batch_size,
            identity,
            agent,
        })
    }

    /// Sends the fixed `"probe"` text and answers the canonical identity with the learned dimension.
    pub fn probe(&self) -> Result<EmbeddingIdentity, HttpEmbedderError> {
        let vectors = self.embed_blocking(&[PROBE_TEXT.to_owned()])?;
        let dim = vectors.first().ok_or(HttpEmbedderError::Shape)?.len();
        if let Some(known) = &self.identity {
            if known.dim != dim {
                return Err(HttpEmbedderError::Shape);
            }
        }
        identity_for_provider(&self.provider_id, &self.model, &self.model_version, dim)
            .map_err(identity_error)
    }

    /// The pre-known serving identity from `dim: Some(n)`, if the caller configured one.
    pub fn identity(&self) -> Option<&EmbeddingIdentity> {
        self.identity.as_ref()
    }

    /// Embeds `texts` in ordered `batch_size` chunks and concatenates the vectors in input order.
    pub fn embed_blocking(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, HttpEmbedderError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        if texts.iter().any(|text| text.is_empty()) {
            return Err(HttpEmbedderError::InvalidInput);
        }
        let mut learned_dim = self.identity.as_ref().map(|identity| identity.dim);
        let mut vectors = Vec::with_capacity(texts.len());
        for chunk in texts.chunks(self.batch_size) {
            let chunk_vectors = self.post_embeddings(chunk, learned_dim)?;
            if learned_dim.is_none() {
                learned_dim = chunk_vectors.first().map(Vec::len);
            }
            vectors.extend(chunk_vectors);
        }
        if vectors.len() != texts.len() {
            return Err(HttpEmbedderError::Shape);
        }
        Ok(vectors)
    }

    fn post_embeddings(
        &self,
        chunk: &[String],
        expected_dim: Option<usize>,
    ) -> Result<Vec<Vec<f32>>, HttpEmbedderError> {
        let body = serde_json::to_vec(&serde_json::json!({
            "model": self.model,
            "input": chunk,
        }))
        .map_err(|_| HttpEmbedderError::Malformed)?;
        let mut request = self
            .agent
            .post(self.endpoint.as_str())
            .header("Content-Type", "application/json")
            .header("Accept", "application/json");
        if let Some(api_key) = &self.api_key {
            request = request.header("Authorization", format!("Bearer {api_key}"));
        }
        let mut response = request.send(body).map_err(map_ureq_error)?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(HttpEmbedderError::Status);
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(self.limits.max_response_bytes as u64)
            .read_to_vec()
            .map_err(map_ureq_error)?;
        parse_response(&bytes, chunk.len(), expected_dim)
    }
}

#[async_trait]
impl Embedder for HttpEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        self.identity.as_ref()
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        let embedder = self.clone();
        let texts = texts.to_vec();
        run_blocking(move || embedder.embed_blocking(&texts))
            .await
            .ok_or(SpiError::EmbeddingsUnavailable)?
            .map_err(|_| SpiError::EmbeddingsUnavailable)
    }
}

/// Runs blocking HTTP work off the async caller thread, preferring Tokio's blocking pool
/// and falling back to a short-lived thread where no runtime is active.
async fn run_blocking<T, F>(work: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle.spawn_blocking(work).await.ok(),
        Err(_) => std::thread::Builder::new()
            .name("mindcore-embed-http".to_owned())
            .spawn(work)
            .ok()?
            .join()
            .ok(),
    }
}

/// Trims and validates the endpoint: only absolute `http://` or `https://` URLs with a host and
/// without user credentials, whitespace or control characters are accepted.
pub(crate) fn validate_endpoint(endpoint: &str) -> Result<String, HttpEmbedderError> {
    let trimmed = endpoint.trim();
    if trimmed.is_empty()
        || !(trimmed.starts_with("http://") || trimmed.starts_with("https://"))
        || trimmed
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(HttpEmbedderError::InvalidEndpoint);
    }
    let uri: ureq::http::Uri = trimmed
        .parse()
        .map_err(|_| HttpEmbedderError::InvalidEndpoint)?;
    let scheme = uri.scheme_str().ok_or(HttpEmbedderError::InvalidEndpoint)?;
    if scheme != "http" && scheme != "https" {
        return Err(HttpEmbedderError::InvalidEndpoint);
    }
    let authority = uri.authority().ok_or(HttpEmbedderError::InvalidEndpoint)?;
    if authority.host().is_empty() || authority.as_str().contains('@') {
        return Err(HttpEmbedderError::InvalidEndpoint);
    }
    if uri.host().map(str::is_empty).unwrap_or(true) {
        return Err(HttpEmbedderError::InvalidEndpoint);
    }
    Ok(trimmed.to_owned())
}

fn validate_identifier(value: &str, error: HttpEmbedderError) -> Result<String, HttpEmbedderError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(error);
    }
    Ok(trimmed.to_owned())
}

fn validate_api_key(raw: &str) -> Result<String, HttpEmbedderError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(HttpEmbedderError::InvalidInput);
    }
    Ok(trimmed.to_owned())
}

fn identity_error(error: IdentityError) -> HttpEmbedderError {
    match error {
        IdentityError::ZeroDimension => HttpEmbedderError::InvalidInput,
        IdentityError::InvalidProvider
        | IdentityError::InvalidModel
        | IdentityError::InvalidModelVersion => HttpEmbedderError::InvalidInput,
    }
}

/// Builds a bounded, direct, no-redirect, no-compression HTTP agent for `limits`.
///
/// `proxy(None)` overrides ureq's config-default proxy lookup so the request never follows an
/// ambient proxy variable, and `max_redirects(0)` refuses any redirect.
pub(crate) fn agent_for(limits: Limits) -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(true)
        .accept_encoding("")
        .timeout_global(Some(limits.total))
        .timeout_connect(Some(limits.connect))
        .build();
    ureq::Agent::new_with_config(config)
}

pub(crate) fn map_ureq_error(error: ureq::Error) -> HttpEmbedderError {
    match error {
        ureq::Error::Timeout(_) => HttpEmbedderError::Timeout,
        ureq::Error::BodyExceedsLimit(_) => HttpEmbedderError::TooLarge,
        ureq::Error::Io(io) => {
            let exceeds_limit = io
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<ureq::Error>())
                .map(|inner| matches!(inner, ureq::Error::BodyExceedsLimit(_)))
                .unwrap_or(false);
            if exceeds_limit {
                HttpEmbedderError::TooLarge
            } else if matches!(
                io.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) {
                HttpEmbedderError::Timeout
            } else {
                HttpEmbedderError::Network
            }
        }
        _ => HttpEmbedderError::Network,
    }
}

pub(crate) fn parse_response(
    bytes: &[u8],
    expected_count: usize,
    expected_dim: Option<usize>,
) -> Result<Vec<Vec<f32>>, HttpEmbedderError> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| HttpEmbedderError::Malformed)?;
    let data = value
        .get("data")
        .and_then(serde_json::Value::as_array)
        .ok_or(HttpEmbedderError::Malformed)?;
    let mut vectors = Vec::with_capacity(data.len());
    for item in data {
        let embedding = item
            .get("embedding")
            .and_then(serde_json::Value::as_array)
            .ok_or(HttpEmbedderError::Malformed)?;
        let mut vector = Vec::with_capacity(embedding.len());
        for component in embedding {
            let component = component.as_f64().ok_or(HttpEmbedderError::Malformed)? as f32;
            if !component.is_finite() {
                return Err(HttpEmbedderError::Shape);
            }
            vector.push(component);
        }
        vectors.push(vector);
    }
    validate_vectors(vectors, expected_count, expected_dim)
}

pub(crate) fn validate_vectors(
    vectors: Vec<Vec<f32>>,
    expected_count: usize,
    expected_dim: Option<usize>,
) -> Result<Vec<Vec<f32>>, HttpEmbedderError> {
    if vectors.len() != expected_count || matches!(expected_dim, Some(0)) {
        return Err(HttpEmbedderError::Shape);
    }
    let mut dim = expected_dim;
    for vector in &vectors {
        if vector.is_empty()
            || vector.iter().any(|value| !value.is_finite())
            || vector.iter().all(|value| *value == 0.0)
        {
            return Err(HttpEmbedderError::Shape);
        }
        match dim {
            Some(expected) if vector.len() != expected => return Err(HttpEmbedderError::Shape),
            Some(_) => {}
            None => dim = Some(vector.len()),
        }
    }
    Ok(vectors)
}
