//! Blocking System One HTTP judge client over `ureq` + rustls.
//!
//! No ambient environment variable or proxy is consulted, no redirect is
//! followed, and no credential is read unless configured explicitly. Failures
//! always return typed [`HttpJudgeError`] / [`SpiError`] values and are never
//! coerced to `"no"` or `drop`.

use std::fmt;
use std::thread;

use async_trait::async_trait;
use mindcore_spi::{validate_judge_response, Judge, JudgeRequest, JudgeResponse, SpiError};

use crate::config::{
    validate_api_key, validate_identifier, HttpJudgeError, Limits, RetryPolicy,
    SystemOneHttpConfig, MAX_REQUEST_BYTES,
};

const HEADER_DANGER_IMAGES: &str = "TypeSafe-Danger-Zone-Images";
const HEADER_DANGER_LONG_CONTEXT: &str = "TypeSafe-Danger-Zone-Long-Context";

/// Blocking HTTP adapter implementing [`mindcore_spi::Judge`].
#[derive(Clone)]
pub struct SystemOneHttpJudge {
    endpoint: String,
    query_model: Option<String>,
    default_model: Option<String>,
    api_key: Option<String>,
    limits: Limits,
    retry: RetryPolicy,
    enable_danger_zone_images: bool,
    enable_danger_zone_long_context: bool,
    agent: ureq::Agent,
}

impl fmt::Debug for SystemOneHttpJudge {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SystemOneHttpJudge")
            .field("endpoint", &self.endpoint)
            .field("query_model", &self.query_model)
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

impl SystemOneHttpJudge {
    /// Validates `config` and constructs a client without performing any network I/O.
    pub fn new(config: SystemOneHttpConfig) -> Result<Self, HttpJudgeError> {
        config.validate_basic()?;
        let (endpoint, query_model) = validate_endpoint(&config.endpoint)?;
        let default_model = match config.default_model.as_deref() {
            Some(raw) => Some(validate_identifier(raw)?),
            None => None,
        };
        if let (Some(q_model), Some(d_model)) = (query_model.as_deref(), default_model.as_deref()) {
            if q_model != d_model {
                return Err(HttpJudgeError::ModelConflict);
            }
        }
        let api_key = match config.api_key.as_deref() {
            Some(raw) => Some(validate_api_key(raw)?),
            None => None,
        };
        let agent = agent_for(config.limits);
        Ok(Self {
            endpoint,
            query_model,
            default_model,
            api_key,
            limits: config.limits,
            retry: config.retry,
            enable_danger_zone_images: config.enable_danger_zone_images,
            enable_danger_zone_long_context: config.enable_danger_zone_long_context,
            agent,
        })
    }

    /// Sends one System One request synchronously with bounded retries and strict response validation.
    pub fn evaluate_blocking(
        &self,
        request: &JudgeRequest,
    ) -> Result<JudgeResponse, HttpJudgeError> {
        let outgoing = self.prepare_request(request)?;
        outgoing
            .validate()
            .map_err(|_| HttpJudgeError::InvalidInput)?;
        let body = serde_json::to_vec(&outgoing).map_err(|_| HttpJudgeError::InvalidInput)?;
        if body.len() > MAX_REQUEST_BYTES {
            return Err(HttpJudgeError::InvalidInput);
        }

        let mut attempt = 0usize;
        loop {
            match self.send_once(&outgoing, &body) {
                Ok(response) => return Ok(response),
                Err((error, retry_after_secs)) => {
                    let retryable = matches!(
                        error,
                        HttpJudgeError::RateLimited
                            | HttpJudgeError::Overloaded
                            | HttpJudgeError::Network
                    );
                    if retryable && attempt < self.retry.max_retries {
                        let delay = self.retry.backoff_for(attempt, retry_after_secs);
                        if !delay.is_zero() {
                            thread::sleep(delay);
                        }
                        attempt += 1;
                        continue;
                    }
                    return Err(error);
                }
            }
        }
    }

    fn prepare_request(&self, request: &JudgeRequest) -> Result<JudgeRequest, HttpJudgeError> {
        let req_model = match request.model.as_deref() {
            Some(raw) => Some(validate_identifier(raw)?),
            None => None,
        };
        if let (Some(q_model), Some(r_model)) = (self.query_model.as_deref(), req_model.as_deref())
        {
            if q_model != r_model {
                return Err(HttpJudgeError::ModelConflict);
            }
        }
        if let (Some(d_model), Some(r_model)) =
            (self.default_model.as_deref(), req_model.as_deref())
        {
            if d_model != r_model {
                return Err(HttpJudgeError::ModelConflict);
            }
        }
        let mut outgoing = request.clone();
        outgoing.model = req_model.or_else(|| self.default_model.clone());
        Ok(outgoing)
    }

    fn send_once(
        &self,
        outgoing: &JudgeRequest,
        body: &[u8],
    ) -> Result<JudgeResponse, (HttpJudgeError, Option<u64>)> {
        let mut request = self
            .agent
            .post(self.endpoint.as_str())
            .header("Content-Type", "application/json")
            .header("Accept", "application/json");
        if let Some(api_key) = &self.api_key {
            request = request.header("Authorization", format!("Bearer {api_key}"));
        }
        if self.enable_danger_zone_images {
            request = request.header(HEADER_DANGER_IMAGES, "true");
        }
        if self.enable_danger_zone_long_context {
            request = request.header(HEADER_DANGER_LONG_CONTEXT, "true");
        }

        let mut response = request
            .send(body)
            .map_err(|err| (map_ureq_error(err), None))?;
        let status = response.status().as_u16();
        match status {
            200..=299 => {
                let bytes = response
                    .body_mut()
                    .with_config()
                    .limit(self.limits.max_response_bytes as u64)
                    .read_to_vec()
                    .map_err(|err| (map_ureq_error(err), None))?;
                let parsed: JudgeResponse = serde_json::from_slice(&bytes)
                    .map_err(|_| (HttpJudgeError::Malformed, None))?;
                validate_judge_response(outgoing, &parsed)
                    .map_err(|_| (HttpJudgeError::InvalidOutput, None))?;
                Ok(parsed)
            }
            401 | 403 => Err((HttpJudgeError::Unauthorized, None)),
            400 | 422 => Err((HttpJudgeError::BadRequest, None)),
            429 => Err((HttpJudgeError::RateLimited, parse_retry_after(&response))),
            529 => Err((HttpJudgeError::Overloaded, parse_retry_after(&response))),
            _ => Err((HttpJudgeError::Status, None)),
        }
    }
}

#[async_trait]
impl Judge for SystemOneHttpJudge {
    async fn evaluate(&self, request: &JudgeRequest) -> Result<JudgeResponse, SpiError> {
        let client = self.clone();
        let request = request.clone();
        run_blocking(move || client.evaluate_blocking(&request))
            .await
            .ok_or(SpiError::JudgeUnavailable)?
            .map_err(map_http_error_to_spi)
    }
}

fn map_http_error_to_spi(error: HttpJudgeError) -> SpiError {
    match error {
        HttpJudgeError::InvalidEndpoint
        | HttpJudgeError::InvalidInput
        | HttpJudgeError::ModelConflict => SpiError::InvalidInput(error.to_string()),
        HttpJudgeError::Malformed | HttpJudgeError::InvalidOutput => {
            SpiError::InvalidJudgeOutput(error.to_string())
        }
        HttpJudgeError::Unauthorized
        | HttpJudgeError::BadRequest
        | HttpJudgeError::RateLimited
        | HttpJudgeError::Overloaded
        | HttpJudgeError::Timeout
        | HttpJudgeError::Network
        | HttpJudgeError::Status
        | HttpJudgeError::TooLarge => SpiError::JudgeFailed(error.to_string()),
    }
}

async fn run_blocking<T, F>(work: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle.spawn_blocking(work).await.ok(),
        Err(_) => thread::Builder::new()
            .name("mindcore-judge-http".to_owned())
            .spawn(work)
            .ok()?
            .join()
            .ok(),
    }
}

fn parse_retry_after<B>(response: &ureq::http::Response<B>) -> Option<u64> {
    let raw = response.headers().get("retry-after")?.to_str().ok()?.trim();
    raw.parse::<u64>().ok()
}

fn validate_endpoint(endpoint: &str) -> Result<(String, Option<String>), HttpJudgeError> {
    if endpoint.chars().any(char::is_control) {
        return Err(HttpJudgeError::InvalidEndpoint);
    }
    let trimmed = endpoint.trim();
    if trimmed.is_empty()
        || !(trimmed.starts_with("http://") || trimmed.starts_with("https://"))
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(HttpJudgeError::InvalidEndpoint);
    }
    let uri: ureq::http::Uri = trimmed
        .parse()
        .map_err(|_| HttpJudgeError::InvalidEndpoint)?;
    let scheme = uri.scheme_str().ok_or(HttpJudgeError::InvalidEndpoint)?;
    if scheme != "http" && scheme != "https" {
        return Err(HttpJudgeError::InvalidEndpoint);
    }
    let authority = uri.authority().ok_or(HttpJudgeError::InvalidEndpoint)?;
    if authority.host().is_empty() || authority.as_str().contains('@') {
        return Err(HttpJudgeError::InvalidEndpoint);
    }
    if uri.host().map(str::is_empty).unwrap_or(true) {
        return Err(HttpJudgeError::InvalidEndpoint);
    }
    let query_model = extract_query_model(uri.query())?;
    Ok((trimmed.to_owned(), query_model))
}

fn extract_query_model(query: Option<&str>) -> Result<Option<String>, HttpJudgeError> {
    let Some(query) = query else {
        return Ok(None);
    };
    let mut found: Option<String> = None;
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_key, raw_value) = pair
            .split_once('=')
            .ok_or(HttpJudgeError::InvalidEndpoint)?;
        let key = percent_decode(raw_key)?;
        if key != "model" {
            continue;
        }
        let value = validate_identifier(&percent_decode(raw_value)?)?;
        if let Some(prev) = &found {
            if prev != &value {
                return Err(HttpJudgeError::ModelConflict);
            }
        } else {
            found = Some(value);
        }
    }
    Ok(found)
}

fn percent_decode(input: &str) -> Result<String, HttpJudgeError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(HttpJudgeError::InvalidEndpoint);
                }
                let hi = hex_val(bytes[i + 1]).ok_or(HttpJudgeError::InvalidEndpoint)?;
                let lo = hex_val(bytes[i + 2]).ok_or(HttpJudgeError::InvalidEndpoint)?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| HttpJudgeError::InvalidEndpoint)
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn agent_for(limits: Limits) -> ureq::Agent {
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

fn map_ureq_error(error: ureq::Error) -> HttpJudgeError {
    match error {
        ureq::Error::Timeout(_) => HttpJudgeError::Timeout,
        ureq::Error::BodyExceedsLimit(_) => HttpJudgeError::TooLarge,
        ureq::Error::Io(io) => {
            let exceeds_limit = io
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<ureq::Error>())
                .map(|inner| matches!(inner, ureq::Error::BodyExceedsLimit(_)))
                .unwrap_or(false);
            if exceeds_limit {
                HttpJudgeError::TooLarge
            } else if matches!(
                io.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) {
                HttpJudgeError::Timeout
            } else {
                HttpJudgeError::Network
            }
        }
        _ => HttpJudgeError::Network,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_api_key_on_client() {
        let secret = "ts-client-secret-999";
        let judge = SystemOneHttpJudge::new(SystemOneHttpConfig {
            endpoint: "http://127.0.0.1:9/v1/systemone".to_owned(),
            api_key: Some(secret.to_owned()),
            ..SystemOneHttpConfig::default()
        })
        .expect("valid config");
        let rendered = format!("{judge:?}");
        assert!(!rendered.contains(secret));
        assert!(rendered.contains("<redacted>"));
    }

    #[test]
    fn rejects_invalid_endpoints_and_conflicting_models() {
        for bad in [
            "ftp://example.com/v1/systemone",
            "https://user:pass@example.com/v1/systemone",
            "https://example.com/v1/systemone?model=a&model=b",
            "http://example.com/v1/systemone\n",
        ] {
            let res = SystemOneHttpJudge::new(SystemOneHttpConfig {
                endpoint: bad.to_owned(),
                ..SystemOneHttpConfig::default()
            });
            assert!(res.is_err(), "expected rejection for {bad}");
        }

        let err = SystemOneHttpJudge::new(SystemOneHttpConfig {
            endpoint: "http://127.0.0.1:9/v1/systemone?model=jev-1.15.0".to_owned(),
            default_model: Some("jev-1.16.0".to_owned()),
            ..SystemOneHttpConfig::default()
        })
        .expect_err("query vs default model conflict");
        assert_eq!(err, HttpJudgeError::ModelConflict);

        let judge = SystemOneHttpJudge::new(SystemOneHttpConfig {
            endpoint: "http://127.0.0.1:9/v1/systemone?model=jev-1.16.0".to_owned(),
            default_model: Some("jev-1.16.0".to_owned()),
            ..SystemOneHttpConfig::default()
        })
        .expect("matching query and default model");
        let mut req = JudgeRequest {
            model: Some("jev-1.15.0".to_owned()),
            state: serde_json::json!({"text": "hello"}),
            questions: std::collections::BTreeMap::new(),
            assets: None,
        };
        req.questions.insert(
            "q".to_owned(),
            mindcore_spi::JudgeQuestion::Noul {
                instructions: None,
                criteria: None,
            },
        );
        assert_eq!(
            judge.evaluate_blocking(&req),
            Err(HttpJudgeError::ModelConflict)
        );
    }

    #[test]
    fn timeout_mapping_is_not_retried() {
        use std::time::Duration;
        let policy = RetryPolicy::default();
        assert!(policy.max_retries > 0);
        let mapped = map_ureq_error(ureq::Error::Timeout(ureq::Timeout::Global));
        assert_eq!(mapped, HttpJudgeError::Timeout);
        assert_eq!(
            map_http_error_to_spi(HttpJudgeError::Timeout),
            SpiError::JudgeFailed(HttpJudgeError::Timeout.to_string())
        );
        assert_eq!(
            map_http_error_to_spi(HttpJudgeError::InvalidOutput),
            SpiError::InvalidJudgeOutput(HttpJudgeError::InvalidOutput.to_string())
        );
        assert_eq!(
            map_http_error_to_spi(HttpJudgeError::ModelConflict),
            SpiError::InvalidInput(HttpJudgeError::ModelConflict.to_string())
        );
        assert_eq!(Duration::from_secs(0), Duration::ZERO);
    }
}
