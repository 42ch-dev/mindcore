//! Configuration, bounds, retry policy, and sanitized error types for the
//! System One HTTP judge adapter.
//!
//! This module stays free of HTTP/TLS dependencies so callers can build and
//! validate configs with `--no-default-features`.

use std::fmt;
use std::time::Duration;

use thiserror::Error;

/// Default TypeSafe System One endpoint URL.
pub const DEFAULT_ENDPOINT: &str = "https://api.typesafe.ai/v1/systemone";

/// Default maximum retry attempts for retryable `429`, `529`, and transient transport errors.
pub const DEFAULT_MAX_RETRIES: usize = 3;

/// Default initial exponential backoff delay when `Retry-After` is absent.
pub const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_millis(200);

/// Default upper bound on retry backoff (including `Retry-After` values).
pub const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(5);

/// Maximum serialized request payload accepted by the System One wire contract (32 MiB).
pub const MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;

/// Default request time and body-size bounds.
pub const DEFAULT_LIMITS: Limits = Limits {
    total: Duration::from_secs(30),
    connect: Duration::from_secs(5),
    max_response_bytes: 4 * 1024 * 1024,
};

/// Request bounds applied to one blocking System One HTTP call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Whole exchange duration, including reading the response body.
    pub total: Duration,
    /// Connect and TLS setup timeout.
    pub connect: Duration,
    /// Largest accepted response body in bytes.
    pub max_response_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        DEFAULT_LIMITS
    }
}

/// Bounded retry policy for `429`, `529`, and transient network errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Maximum number of retry attempts after the initial request (`0` disables retries).
    pub max_retries: usize,
    /// Base delay for exponential backoff when `Retry-After` is absent or invalid.
    pub initial_backoff: Duration,
    /// Maximum delay slept between retries (also clamps `Retry-After`).
    pub max_backoff: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: DEFAULT_MAX_RETRIES,
            initial_backoff: DEFAULT_INITIAL_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
        }
    }
}

impl RetryPolicy {
    /// Compute the bounded backoff duration for zero-based `attempt`.
    pub fn backoff_for(&self, attempt: usize, retry_after_secs: Option<u64>) -> Duration {
        let candidate = match retry_after_secs {
            Some(secs) => Duration::from_secs(secs),
            None => {
                let shift = attempt.min(16) as u32;
                let multiplier = 1u32 << shift;
                self.initial_backoff.saturating_mul(multiplier)
            }
        };
        candidate.min(self.max_backoff)
    }
}

/// A sanitized failure category; display text never includes endpoints or API keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum HttpJudgeError {
    /// The endpoint is not an absolute `http://` or `https://` URL with a host.
    #[error("invalid system one judge endpoint")]
    InvalidEndpoint,
    /// A config field, API key, limit, or serialized request was invalid or oversized.
    #[error("invalid system one judge input")]
    InvalidInput,
    /// Query `?model=`, `default_model`, and/or `request.model` disagreed.
    #[error("conflicting system one judge model selection")]
    ModelConflict,
    /// The server refused authentication or authorization (`401` / `403`).
    #[error("system one judge authentication failed")]
    Unauthorized,
    /// The server rejected the request shape (`400` / `422`).
    #[error("system one judge request rejected")]
    BadRequest,
    /// Rate limit (`429`) persisted through all configured retry attempts.
    #[error("system one judge rate limited")]
    RateLimited,
    /// Server overload (`529`) persisted through all configured retry attempts.
    #[error("system one judge overloaded")]
    Overloaded,
    /// The request or response read elapsed past its bound.
    #[error("system one judge request timed out")]
    Timeout,
    /// DNS, connect, TLS, or transport failed.
    #[error("system one judge network failure")]
    Network,
    /// The server answered another non-2xx HTTP status.
    #[error("system one judge returned a non-success status")]
    Status,
    /// The response body exceeded `limits.max_response_bytes`.
    #[error("system one judge response exceeded the size limit")]
    TooLarge,
    /// The response body was not valid System One JSON.
    #[error("system one judge response was malformed")]
    Malformed,
    /// The parsed response failed `mindcore_spi::validate_judge_response`.
    #[error("system one judge response failed schema validation")]
    InvalidOutput,
}

/// Builder input for one [`crate::http::SystemOneHttpJudge`].
#[derive(Clone)]
pub struct SystemOneHttpConfig {
    /// System One endpoint URL (defaults to [`DEFAULT_ENDPOINT`]).
    pub endpoint: String,
    /// Optional default versioned model pin applied when `request.model` is `None`.
    pub default_model: Option<String>,
    /// Optional explicit Bearer API key; never logged or shown in `Debug`.
    pub api_key: Option<String>,
    /// Request time and body-size bounds.
    pub limits: Limits,
    /// Bounded retry policy for `429`, `529`, and transient transport failures.
    pub retry: RetryPolicy,
    /// Opt-in header `TypeSafe-Danger-Zone-Images: true`.
    pub enable_danger_zone_images: bool,
    /// Opt-in header `TypeSafe-Danger-Zone-Long-Context: true`.
    pub enable_danger_zone_long_context: bool,
}

impl Default for SystemOneHttpConfig {
    fn default() -> Self {
        Self {
            endpoint: DEFAULT_ENDPOINT.to_owned(),
            default_model: None,
            api_key: None,
            limits: DEFAULT_LIMITS,
            retry: RetryPolicy::default(),
            enable_danger_zone_images: false,
            enable_danger_zone_long_context: false,
        }
    }
}

impl fmt::Debug for SystemOneHttpConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SystemOneHttpConfig")
            .field("endpoint", &self.endpoint)
            .field("default_model", &self.default_model)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("limits", &self.limits)
            .field("retry", &self.retry)
            .field("enable_danger_zone_images", &self.enable_danger_zone_images)
            .field(
                "enable_danger_zone_long_context",
                &self.enable_danger_zone_long_context,
            )
            .finish()
    }
}

impl SystemOneHttpConfig {
    /// Validates basic non-network configuration invariants without touching any HTTP crate.
    pub fn validate_basic(&self) -> Result<(), HttpJudgeError> {
        if self.endpoint.chars().any(char::is_control) {
            return Err(HttpJudgeError::InvalidEndpoint);
        }
        let endpoint = self.endpoint.trim();
        let rest = endpoint
            .strip_prefix("http://")
            .or_else(|| endpoint.strip_prefix("https://"))
            .ok_or(HttpJudgeError::InvalidEndpoint)?;
        if endpoint.chars().any(char::is_whitespace) {
            return Err(HttpJudgeError::InvalidEndpoint);
        }
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if authority.is_empty() || authority.contains('@') {
            return Err(HttpJudgeError::InvalidEndpoint);
        }
        let host = if let Some(ipv6) = authority.strip_prefix('[') {
            let (addr, tail) = ipv6
                .split_once(']')
                .ok_or(HttpJudgeError::InvalidEndpoint)?;
            if !tail.is_empty() && !tail.starts_with(':') {
                return Err(HttpJudgeError::InvalidEndpoint);
            }
            addr
        } else {
            authority.split(':').next().unwrap_or_default()
        };
        if host.is_empty() {
            return Err(HttpJudgeError::InvalidEndpoint);
        }
        if let Some(model) = self.default_model.as_deref() {
            validate_identifier(model)?;
        }
        if let Some(api_key) = self.api_key.as_deref() {
            validate_api_key(api_key)?;
        }
        if self.limits.total.is_zero()
            || self.limits.connect.is_zero()
            || self.limits.max_response_bytes == 0
        {
            return Err(HttpJudgeError::InvalidInput);
        }
        Ok(())
    }
}

pub(crate) fn validate_identifier(value: &str) -> Result<String, HttpJudgeError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(HttpJudgeError::InvalidInput);
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn validate_api_key(raw: &str) -> Result<String, HttpJudgeError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(HttpJudgeError::InvalidInput);
    }
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_api_key() {
        let secret = "ts-super-secret-value-12345";
        let cfg = SystemOneHttpConfig {
            api_key: Some(secret.to_owned()),
            ..SystemOneHttpConfig::default()
        };
        let rendered = format!("{cfg:?}");
        assert!(!rendered.contains(secret));
        assert!(rendered.contains("<redacted>"));
    }

    #[test]
    fn retry_backoff_respects_cap_and_retry_after() {
        let policy = RetryPolicy {
            max_retries: 3,
            initial_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_secs(2),
        };
        assert_eq!(policy.backoff_for(0, None), Duration::from_millis(100));
        assert_eq!(policy.backoff_for(1, None), Duration::from_millis(200));
        assert_eq!(policy.backoff_for(10, None), Duration::from_secs(2));
        assert_eq!(policy.backoff_for(0, Some(1)), Duration::from_secs(1));
        assert_eq!(policy.backoff_for(0, Some(99)), Duration::from_secs(2));
    }

    #[test]
    fn validate_basic_rejects_missing_host_and_credentials() {
        for bad in [
            "https://",
            "http://?model=jev-1.16.0",
            "https:///v1/systemone",
            "http://:8080/v1/systemone",
            "https://user:pass@example.com/v1/systemone",
            "https://[::1/v1/systemone",
        ] {
            let cfg = SystemOneHttpConfig {
                endpoint: bad.to_owned(),
                ..SystemOneHttpConfig::default()
            };
            assert_eq!(
                cfg.validate_basic(),
                Err(HttpJudgeError::InvalidEndpoint),
                "expected InvalidEndpoint for {bad}"
            );
        }
        for good in [
            "https://api.typesafe.ai/v1/systemone",
            "http://127.0.0.1:8080/v1/systemone",
            "http://[::1]:8080/v1/systemone",
        ] {
            let cfg = SystemOneHttpConfig {
                endpoint: good.to_owned(),
                ..SystemOneHttpConfig::default()
            };
            assert_eq!(cfg.validate_basic(), Ok(()), "expected Ok for {good}");
        }
    }
}
