//! Shared embedding identity and layered embedding adapters for Mindcore consumers.
//!
//! The crate is an outer runtime-adapter crate: it depends on `mindcore-spi` and never feeds
//! back into the core crates. Each layer is behind an explicit Cargo feature:
//!
//! - `http` (default, Layer 1): blocking OpenAI-compatible embeddings over `ureq` + rustls.
//! - `local-discover` (default, Layer 2): explicit opt-in loopback discovery of Ollama and
//!   LM Studio.
//! - `local-embedded` (non-default, Layer 3): the [`LocalEmbedder`] extension seam with no
//!   heavy dependency in the default build.

pub mod identity;

#[cfg(feature = "http")]
pub mod http;

#[cfg(feature = "local-discover")]
pub mod discover;

pub use identity::{
    identity_for, identity_for_provider, IdentityError, ProviderPreset, DEFAULT_MODEL_VERSION,
};

#[cfg(feature = "http")]
pub use http::{
    HttpEmbedder, HttpEmbedderConfig, HttpEmbedderError, Limits, DEFAULT_BATCH_SIZE,
    DEFAULT_LIMITS, PROBE_TEXT,
};

#[cfg(feature = "local-discover")]
pub use discover::{discover_local, DiscoveredLocal};

/// Layer 3 extension seam for an in-process local embedder; implementations live outside the
/// default build so no heavy ML dependency enters the default workspace graph.
#[cfg(feature = "local-embedded")]
pub trait LocalEmbedder: mindcore_spi::Embedder {}
