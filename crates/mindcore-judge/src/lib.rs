//! Optional HTTP adapter implementing [`mindcore_spi::Judge`] for System One
//! (`POST /v1/systemone`) compatible decision endpoints.
//!
//! This crate is an outer runtime adapter: it depends on `mindcore-spi` and never
//! feeds back into the zero-network core crates.
//!
//! Features:
//! - `http` (default): blocking System One HTTP client over `ureq` + rustls.

pub mod config;

#[cfg(feature = "http")]
pub mod http;

pub use config::{
    HttpJudgeError, Limits, RetryPolicy, SystemOneHttpConfig, DEFAULT_ENDPOINT,
    DEFAULT_INITIAL_BACKOFF, DEFAULT_LIMITS, DEFAULT_MAX_BACKOFF, DEFAULT_MAX_RETRIES,
    MAX_REQUEST_BYTES,
};

#[cfg(feature = "http")]
pub use http::SystemOneHttpJudge;
