//! The blocking OpenAI-compatible embeddings client, with no Native Shell
//! dependency and no ambient credential or proxy use.

use std::time::Duration;

/// The fixed short probe text used to learn a serving identity and check connectivity.
pub const PROBE_TEXT: &str = "probe";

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

/// A sanitized failure category; callers never show these details to JS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// The endpoint is not an absolute `http://` or `https://` URL with a host.
    InvalidEndpoint,
    /// An input text or expected dimension was empty or zero.
    InvalidInput,
    /// The request or response read elapsed past its bound.
    Timeout,
    /// DNS, connect, TLS or transport failed.
    Network,
    /// The server answered a non-2xx status.
    Status,
    /// The response body crossed the byte cap.
    TooLarge,
    /// The response was not JSON or did not carry `data[].embedding`.
    Malformed,
    /// The returned vectors did not match count, shape, finiteness or dimension.
    Shape,
}

/// Trims and validates the endpoint: only absolute `http://` or `https://`
/// URLs with a host and without user credentials are accepted.
pub fn validate_endpoint(endpoint: &str) -> Result<String, Failure> {
    let trimmed = endpoint.trim();
    if trimmed.is_empty()
        || !(trimmed.starts_with("http://") || trimmed.starts_with("https://"))
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(Failure::InvalidEndpoint);
    }
    let uri: ureq::http::Uri = trimmed.parse().map_err(|_| Failure::InvalidEndpoint)?;
    let scheme = uri.scheme_str().ok_or(Failure::InvalidEndpoint)?;
    if scheme != "http" && scheme != "https" {
        return Err(Failure::InvalidEndpoint);
    }
    let authority = uri.authority().ok_or(Failure::InvalidEndpoint)?;
    if authority.host().is_empty() || authority.as_str().contains('@') {
        return Err(Failure::InvalidEndpoint);
    }
    if uri.host().map(str::is_empty).unwrap_or(true) {
        return Err(Failure::InvalidEndpoint);
    }
    Ok(trimmed.to_owned())
}

/// Trims and validates the embedding model name: no model name is refused.
pub fn validate_model(model: &str) -> Result<String, Failure> {
    let trimmed = model.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return Err(Failure::InvalidInput);
    }
    Ok(trimmed.to_owned())
}

/// Embeds a batch of texts under the production bounds.
pub fn embed_batch_blocking(
    endpoint: &str,
    model: &str,
    texts: &[String],
    expected_dim: Option<usize>,
) -> Result<Vec<Vec<f64>>, Failure> {
    embed_batch_with(endpoint, model, texts, expected_dim, DEFAULT_LIMITS)
}

/// Embeds one non-empty text under the production bounds.
pub fn embed_one_blocking(endpoint: &str, model: &str, text: &str) -> Result<Vec<f64>, Failure> {
    if text.is_empty() {
        return Err(Failure::InvalidInput);
    }
    let mut vectors = embed_batch_with(endpoint, model, &[text.to_owned()], None, DEFAULT_LIMITS)?;
    vectors.pop().ok_or(Failure::Shape)
}

/// Embeds a batch of texts under explicit bounds, used by the production
/// callers and the deterministic loopback tests.
pub(crate) fn embed_batch_with(
    endpoint: &str,
    model: &str,
    texts: &[String],
    expected_dim: Option<usize>,
    limits: Limits,
) -> Result<Vec<Vec<f64>>, Failure> {
    let endpoint = validate_endpoint(endpoint)?;
    let model = validate_model(model)?;
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    if texts.iter().any(|text| text.is_empty()) {
        return Err(Failure::InvalidInput);
    }
    if matches!(expected_dim, Some(0)) {
        return Err(Failure::InvalidInput);
    }
    let body = serde_json::to_vec(&serde_json::json!({ "model": model, "input": texts }))
        .map_err(|_| Failure::Malformed)?;
    let config = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(true)
        .accept_encoding("")
        .timeout_global(Some(limits.total))
        .timeout_connect(Some(limits.connect))
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let response = agent
        .post(endpoint.as_str())
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .send(body)
        .map_err(map_error)?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(Failure::Status);
    }
    let mut response = response;
    let bytes = response
        .body_mut()
        .with_config()
        .limit(limits.max_response_bytes as u64)
        .read_to_vec()
        .map_err(map_error)?;
    parse_response(&bytes, texts.len(), expected_dim)
}

fn map_error(error: ureq::Error) -> Failure {
    match error {
        ureq::Error::Timeout(_) => Failure::Timeout,
        ureq::Error::BodyExceedsLimit(_) => Failure::TooLarge,
        ureq::Error::Io(io) => {
            let exceeds_limit = io
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<ureq::Error>())
                .map(|inner| matches!(inner, ureq::Error::BodyExceedsLimit(_)))
                .unwrap_or(false);
            if exceeds_limit {
                Failure::TooLarge
            } else if matches!(
                io.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) {
                Failure::Timeout
            } else {
                Failure::Network
            }
        }
        _ => Failure::Network,
    }
}

pub(crate) fn parse_response(
    bytes: &[u8],
    expected_count: usize,
    expected_dim: Option<usize>,
) -> Result<Vec<Vec<f64>>, Failure> {
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| Failure::Malformed)?;
    let data = value
        .get("data")
        .and_then(serde_json::Value::as_array)
        .ok_or(Failure::Malformed)?;
    let mut vectors = Vec::with_capacity(data.len());
    for item in data {
        let embedding = item
            .get("embedding")
            .and_then(serde_json::Value::as_array)
            .ok_or(Failure::Malformed)?;
        let mut vector = Vec::with_capacity(embedding.len());
        for value in embedding {
            vector.push(value.as_f64().ok_or(Failure::Malformed)?);
        }
        vectors.push(vector);
    }
    validate_vectors(vectors, expected_count, expected_dim)
}

pub(crate) fn validate_vectors(
    vectors: Vec<Vec<f64>>,
    expected_count: usize,
    expected_dim: Option<usize>,
) -> Result<Vec<Vec<f64>>, Failure> {
    if vectors.len() != expected_count || matches!(expected_dim, Some(0)) {
        return Err(Failure::Shape);
    }
    let mut dim = expected_dim;
    for vector in &vectors {
        if vector.is_empty()
            || vector.iter().any(|value| !value.is_finite())
            || vector.iter().all(|value| *value == 0.0)
        {
            return Err(Failure::Shape);
        }
        match dim {
            Some(expected) if vector.len() != expected => return Err(Failure::Shape),
            Some(_) => {}
            None => dim = Some(vector.len()),
        }
    }
    Ok(vectors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::thread;

    static TEST_LOCK: Mutex<()> = Mutex::new(());
    const MODEL: &str = "nomic-embed-text";

    fn lock_tests() -> MutexGuard<'static, ()> {
        TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    #[derive(Debug, Clone)]
    struct CapturedRequest {
        request_line: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl CapturedRequest {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        }
    }

    struct Reply {
        status: &'static str,
        body: Vec<u8>,
        delay: Duration,
        send: bool,
    }

    impl Reply {
        fn ok(body: &str) -> Self {
            Self {
                status: "200 OK",
                body: body.as_bytes().to_vec(),
                delay: Duration::ZERO,
                send: true,
            }
        }

        fn status(status: &'static str) -> Self {
            Self {
                status,
                body: Vec::new(),
                delay: Duration::ZERO,
                send: true,
            }
        }
    }

    fn spawn_server(
        reply: Reply,
    ) -> (
        String,
        Arc<Mutex<Option<CapturedRequest>>>,
        thread::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let address = listener.local_addr().expect("local address");
        let captured = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&captured);
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .expect("read timeout");
            let mut reader = BufReader::new(stream);
            let mut request_line = String::new();
            let _ = reader.read_line(&mut request_line);
            let mut headers = Vec::new();
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                let read = reader.read_line(&mut line).unwrap_or(0);
                if read == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if let Some((name, value)) = trimmed.split_once(':') {
                    let name = name.trim();
                    let value = value.trim();
                    if name.eq_ignore_ascii_case("content-length") {
                        content_length = value.parse().unwrap_or(0);
                    }
                    headers.push((name.to_owned(), value.to_owned()));
                }
            }
            let mut body = vec![0u8; content_length];
            if content_length > 0 {
                let _ = reader.read_exact(&mut body);
            }
            *slot.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(CapturedRequest {
                request_line: request_line.trim_end_matches(['\r', '\n']).to_owned(),
                headers,
                body,
            });
            if !reply.delay.is_zero() {
                thread::sleep(reply.delay);
            }
            if reply.send {
                let response = format!(
                    "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    reply.status,
                    reply.body.len()
                );
                let mut stream = reader.into_inner();
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.write_all(&reply.body);
                let _ = stream.flush();
            }
        });
        (format!("http://{address}/v1/embeddings"), captured, handle)
    }

    fn test_limits() -> Limits {
        Limits {
            total: Duration::from_secs(2),
            connect: Duration::from_secs(1),
            max_response_bytes: 1024,
        }
    }

    #[test]
    fn default_bounds_are_bounded() {
        assert_eq!(DEFAULT_LIMITS.total, Duration::from_secs(10));
        assert_eq!(DEFAULT_LIMITS.connect, Duration::from_secs(3));
        assert_eq!(DEFAULT_LIMITS.max_response_bytes, 4 * 1024 * 1024);
    }

    #[test]
    fn success_parse_posts_input_as_json() {
        let _guard = lock_tests();
        let (endpoint, captured, server) =
            spawn_server(Reply::ok(r#"{"data":[{"embedding":[0.25,-0.5,1.5]}]}"#));
        let vectors = embed_batch_blocking(&endpoint, MODEL, &["hello".to_owned()], None)
            .expect("one embedding");
        assert_eq!(vectors, vec![vec![0.25, -0.5, 1.5]]);
        server.join().expect("server");
        let request = captured
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
            .expect("captured");
        assert_eq!(request.request_line, "POST /v1/embeddings HTTP/1.1");
        assert_eq!(request.header("content-type"), Some("application/json"));
        assert_eq!(request.header("accept"), Some("application/json"));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&request.body).expect("json body"),
            serde_json::json!({ "model": "nomic-embed-text", "input": ["hello"] })
        );

        let (endpoint, captured, server) =
            spawn_server(Reply::ok(r#"{"data":[{"embedding":[1.0,2.0]}]}"#));
        let vector = embed_one_blocking(&endpoint, MODEL, "probe").expect("one vector");
        assert_eq!(vector, vec![1.0, 2.0]);
        server.join().expect("server");
        let request = captured
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
            .expect("captured");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&request.body).expect("json body"),
            serde_json::json!({ "model": "nomic-embed-text", "input": ["probe"] })
        );
    }

    #[test]
    fn missing_or_empty_model_is_refused_before_network() {
        let _guard = lock_tests();
        for model in ["", "   ", "bad\nmodel"] {
            assert_eq!(validate_model(model), Err(Failure::InvalidInput));
            assert_eq!(
                embed_batch_with(
                    "http://127.0.0.1:9/v1/embeddings",
                    model,
                    &["hello".to_owned()],
                    None,
                    DEFAULT_LIMITS
                ),
                Err(Failure::InvalidInput)
            );
        }
        assert_eq!(
            validate_model("  nomic-embed-text  ").as_deref(),
            Ok("nomic-embed-text")
        );
    }

    #[test]
    fn non_2xx_status_fails() {
        let _guard = lock_tests();
        let (endpoint, _captured, server) = spawn_server(Reply::status("503 Service Unavailable"));
        let result = embed_batch_with(&endpoint, MODEL, &["hello".to_owned()], None, test_limits());
        assert_eq!(result, Err(Failure::Status));
        server.join().expect("server");
    }

    #[test]
    fn timeout_fails() {
        let _guard = lock_tests();
        let (endpoint, _captured, server) = spawn_server(Reply {
            status: "200 OK",
            body: Vec::new(),
            delay: Duration::from_millis(300),
            send: false,
        });
        let limits = Limits {
            total: Duration::from_millis(100),
            connect: Duration::from_millis(100),
            max_response_bytes: 1024,
        };
        let result = embed_batch_with(&endpoint, MODEL, &["hello".to_owned()], None, limits);
        assert_eq!(result, Err(Failure::Timeout));
        server.join().expect("server");
    }

    #[test]
    fn oversized_body_fails() {
        let _guard = lock_tests();
        let (endpoint, _captured, server) = spawn_server(Reply {
            status: "200 OK",
            body: vec![b'x'; 256],
            delay: Duration::ZERO,
            send: true,
        });
        let limits = Limits {
            total: Duration::from_secs(2),
            connect: Duration::from_secs(1),
            max_response_bytes: 64,
        };
        let result = embed_batch_with(&endpoint, MODEL, &["hello".to_owned()], None, limits);
        assert_eq!(result, Err(Failure::TooLarge));
        server.join().expect("server");
    }

    #[test]
    fn non_json_response_fails() {
        let _guard = lock_tests();
        let (endpoint, _captured, server) = spawn_server(Reply::ok("not json"));
        let result = embed_batch_with(&endpoint, MODEL, &["hello".to_owned()], None, test_limits());
        assert_eq!(result, Err(Failure::Malformed));
        server.join().expect("server");
    }

    #[test]
    fn wrong_count_dimension_and_non_finite_fail() {
        let _guard = lock_tests();
        let (endpoint, _captured, server) =
            spawn_server(Reply::ok(r#"{"data":[{"embedding":[1.0,2.0]}]}"#));
        let result = embed_batch_with(
            &endpoint,
            MODEL,
            &["one".to_owned(), "two".to_owned()],
            None,
            test_limits(),
        );
        assert_eq!(result, Err(Failure::Shape));
        server.join().expect("server");

        let (endpoint, _captured, server) =
            spawn_server(Reply::ok(r#"{"data":[{"embedding":[1.0,2.0]}]}"#));
        let result = embed_batch_with(
            &endpoint,
            MODEL,
            &["one".to_owned()],
            Some(3),
            test_limits(),
        );
        assert_eq!(result, Err(Failure::Shape));
        server.join().expect("server");

        assert_eq!(
            validate_vectors(vec![vec![f64::NAN, 1.0]], 1, None),
            Err(Failure::Shape)
        );
        assert_eq!(
            validate_vectors(vec![vec![f64::INFINITY]], 1, None),
            Err(Failure::Shape)
        );
        assert_eq!(validate_vectors(vec![vec![]], 1, None), Err(Failure::Shape));
        assert_eq!(
            validate_vectors(vec![vec![0.0, 0.0]], 1, None),
            Err(Failure::Shape)
        );
    }

    #[test]
    fn invalid_scheme_is_refused() {
        for endpoint in [
            "",
            "   ",
            "ftp://127.0.0.1/x",
            "file:///etc/passwd",
            "data:text/plain,hi",
            "127.0.0.1:11434/v1/embeddings",
            "http:/missing-host",
            "http://",
            "http:///path",
            "http://user:secret@127.0.0.1/x",
            "https://exa mple.com/x",
            "HTTP://127.0.0.1/x",
        ] {
            assert_eq!(
                validate_endpoint(endpoint),
                Err(Failure::InvalidEndpoint),
                "expected refusal for {endpoint:?}"
            );
        }
        assert_eq!(
            embed_batch_with(
                "file:///etc/passwd",
                MODEL,
                &["hello".to_owned()],
                None,
                DEFAULT_LIMITS
            ),
            Err(Failure::InvalidEndpoint)
        );
        assert_eq!(
            validate_endpoint("http://127.0.0.1:11434/v1/embeddings").as_deref(),
            Ok("http://127.0.0.1:11434/v1/embeddings")
        );
        assert_eq!(
            validate_endpoint(" https://example.invalid/v1/embeddings ").as_deref(),
            Ok("https://example.invalid/v1/embeddings")
        );
    }

    struct EnvRestore(Vec<(&'static str, Option<String>)>);

    impl EnvRestore {
        fn set(variables: &[(&'static str, &str)]) -> Self {
            let mut saved = Vec::new();
            for (key, value) in variables {
                saved.push((*key, std::env::var(key).ok()));
                std::env::set_var(key, value);
            }
            Self(saved)
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    #[test]
    fn no_ambient_credentials_or_proxy_are_used() {
        let _guard = lock_tests();
        let _env = EnvRestore::set(&[
            ("HTTP_PROXY", "http://127.0.0.1:9"),
            ("HTTPS_PROXY", "http://127.0.0.1:9"),
            ("ALL_PROXY", "http://127.0.0.1:9"),
            ("http_proxy", "http://127.0.0.1:9"),
            ("OPENAI_API_KEY", "test-sentinel-key"),
        ]);
        let (endpoint, captured, server) =
            spawn_server(Reply::ok(r#"{"data":[{"embedding":[0.5,0.5]}]}"#));
        let vectors =
            embed_batch_with(&endpoint, MODEL, &["hello".to_owned()], None, test_limits())
                .expect("embeddings");
        assert_eq!(vectors, vec![vec![0.5, 0.5]]);
        server.join().expect("server");
        let request = captured
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
            .expect("captured");
        for forbidden in [
            "authorization",
            "proxy-authorization",
            "api-key",
            "x-api-key",
            "cookie",
        ] {
            assert!(
                request.header(forbidden).is_none(),
                "unexpected credential header {forbidden}"
            );
        }
        let body = String::from_utf8_lossy(&request.body);
        assert!(!body.contains("test-sentinel-key"));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&request.body).expect("json body"),
            serde_json::json!({ "model": "nomic-embed-text", "input": ["hello"] })
        );
    }
}
