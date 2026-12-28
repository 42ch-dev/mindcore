//! Deterministic loopback tests for the Layer 1 HTTP client and Layer 2 discovery.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use mindcore_embed::{
    discover_local, HttpEmbedder, HttpEmbedderConfig, HttpEmbedderError, Limits, ProviderPreset,
};
use mindcore_spi::{Embedder, SpiError};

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
    replies: Vec<Reply>,
) -> (
    String,
    Arc<Mutex<Vec<CapturedRequest>>>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let address = listener.local_addr().expect("local address");
    let captured = Arc::new(Mutex::new(Vec::new()));
    let slot = Arc::clone(&captured);
    let handle = thread::spawn(move || {
        for reply in replies {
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
            slot.lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .push(CapturedRequest {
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

fn config(endpoint: &str) -> HttpEmbedderConfig {
    HttpEmbedderConfig {
        endpoint: endpoint.to_owned(),
        model: MODEL.to_owned(),
        provider: ProviderPreset::OpenAiCompat,
        provider_id_override: None,
        model_version: String::new(),
        dim: None,
        api_key: None,
        limits: test_limits(),
        batch_size: 32,
    }
}

#[test]
fn default_limits_are_bounded() {
    let limits = Limits::default();
    assert_eq!(limits.total, Duration::from_secs(10));
    assert_eq!(limits.connect, Duration::from_secs(3));
    assert_eq!(limits.max_response_bytes, 4 * 1024 * 1024);
}

#[test]
fn success_posts_json_and_learns_identity_on_probe() {
    let _guard = lock_tests();
    let (endpoint, captured, server) = spawn_server(vec![
        Reply::ok(r#"{"data":[{"embedding":[0.25,-0.5,1.5]}]}"#),
        Reply::ok(r#"{"data":[{"embedding":[1.0,2.0]}]}"#),
    ]);
    let embedder = HttpEmbedder::new(config(&endpoint)).expect("valid config");
    let vectors = embedder
        .embed_blocking(&["hello".to_owned()])
        .expect("one embedding");
    assert_eq!(vectors, vec![vec![0.25, -0.5, 1.5]]);
    let identity = embedder.probe().expect("probe identity");
    assert_eq!(identity.provider_id, "openai-compat");
    assert_eq!(identity.model_id, MODEL);
    assert_eq!(identity.model_version, "1");
    assert_eq!(identity.dim, 2);
    assert_eq!(embedder.identity(), None);
    server.join().expect("server");
    let requests = captured.lock().unwrap_or_else(|poison| poison.into_inner());
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].request_line, "POST /v1/embeddings HTTP/1.1");
    assert_eq!(requests[0].header("content-type"), Some("application/json"));
    assert_eq!(requests[0].header("accept"), Some("application/json"));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&requests[0].body).expect("json body"),
        serde_json::json!({ "model": MODEL, "input": ["hello"] })
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&requests[1].body).expect("json body"),
        serde_json::json!({ "model": MODEL, "input": ["probe"] })
    );
}

#[test]
fn known_dim_builder_serves_identity_without_probe() {
    let mut cfg = config("http://127.0.0.1:9/v1/embeddings");
    cfg.dim = Some(3);
    let embedder = HttpEmbedder::new(cfg).expect("known dim");
    let identity = embedder.identity().expect("identity from dim");
    assert_eq!(identity.dim, 3);
    assert_eq!(identity.provider_id, "openai-compat");
}

#[test]
fn invalid_endpoints_userinfo_and_control_chars_are_refused() {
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
        "http://127.0.0.1/x\u{0000}",
        "HTTP://127.0.0.1/x",
    ] {
        assert_eq!(
            HttpEmbedder::new(config(endpoint)).unwrap_err(),
            HttpEmbedderError::InvalidEndpoint,
            "expected refusal for {endpoint:?}"
        );
    }
    assert!(HttpEmbedder::new(config("http://127.0.0.1:11434/v1/embeddings")).is_ok());
    assert!(HttpEmbedder::new(config(" https://example.invalid/v1/embeddings ")).is_ok());
}

#[test]
fn non_2xx_status_fails() {
    let _guard = lock_tests();
    let (endpoint, _captured, server) =
        spawn_server(vec![Reply::status("503 Service Unavailable")]);
    let embedder = HttpEmbedder::new(config(&endpoint)).expect("valid config");
    let result = embedder.embed_blocking(&["hello".to_owned()]);
    assert_eq!(result, Err(HttpEmbedderError::Status));
    server.join().expect("server");
}

#[test]
fn timeout_fails() {
    let _guard = lock_tests();
    let (endpoint, _captured, server) = spawn_server(vec![Reply {
        status: "200 OK",
        body: Vec::new(),
        delay: Duration::from_millis(300),
        send: false,
    }]);
    let mut cfg = config(&endpoint);
    cfg.limits = Limits {
        total: Duration::from_millis(100),
        connect: Duration::from_millis(100),
        max_response_bytes: 1024,
    };
    let embedder = HttpEmbedder::new(cfg).expect("valid config");
    let result = embedder.embed_blocking(&["hello".to_owned()]);
    assert_eq!(result, Err(HttpEmbedderError::Timeout));
    server.join().expect("server");
}

#[test]
fn oversized_body_fails() {
    let _guard = lock_tests();
    let (endpoint, _captured, server) = spawn_server(vec![Reply {
        status: "200 OK",
        body: vec![b'x'; 256],
        delay: Duration::ZERO,
        send: true,
    }]);
    let mut cfg = config(&endpoint);
    cfg.limits = Limits {
        total: Duration::from_secs(2),
        connect: Duration::from_secs(1),
        max_response_bytes: 64,
    };
    let embedder = HttpEmbedder::new(cfg).expect("valid config");
    let result = embedder.embed_blocking(&["hello".to_owned()]);
    assert_eq!(result, Err(HttpEmbedderError::TooLarge));
    server.join().expect("server");
}

#[test]
fn malformed_and_shape_failures_are_typed() {
    let _guard = lock_tests();
    let (endpoint, _captured, server) = spawn_server(vec![Reply::ok("not json")]);
    let embedder = HttpEmbedder::new(config(&endpoint)).expect("valid config");
    assert_eq!(
        embedder.embed_blocking(&["hello".to_owned()]),
        Err(HttpEmbedderError::Malformed)
    );
    server.join().expect("server");

    let (endpoint, _captured, server) =
        spawn_server(vec![Reply::ok(r#"{"data":[{"embedding":[1.0,2.0]}]}"#)]);
    let embedder = HttpEmbedder::new(config(&endpoint)).expect("valid config");
    assert_eq!(
        embedder.embed_blocking(&["one".to_owned(), "two".to_owned()]),
        Err(HttpEmbedderError::Shape)
    );
    server.join().expect("server");

    let (endpoint, _captured, server) =
        spawn_server(vec![Reply::ok(r#"{"data":[{"embedding":[1.0,2.0]}]}"#)]);
    let mut cfg = config(&endpoint);
    cfg.dim = Some(3);
    let embedder = HttpEmbedder::new(cfg).expect("valid config");
    assert_eq!(
        embedder.embed_blocking(&["one".to_owned()]),
        Err(HttpEmbedderError::Shape)
    );
    server.join().expect("server");

    for body in [
        r#"{"data":[{"embedding":[0.0,0.0]}]}"#,
        r#"{"data":[{"embedding":[]}]}"#,
        r#"{"data":[{"embedding":[1e39,1.0]}]}"#,
    ] {
        let (endpoint, _captured, server) = spawn_server(vec![Reply::ok(body)]);
        let embedder = HttpEmbedder::new(config(&endpoint)).expect("valid config");
        assert_eq!(
            embedder.embed_blocking(&["one".to_owned()]),
            Err(HttpEmbedderError::Shape),
            "body {body}"
        );
        server.join().expect("server");
    }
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
fn ambient_env_and_proxy_are_ignored_and_no_key_is_sent_by_default() {
    let _guard = lock_tests();
    let _env = EnvRestore::set(&[
        ("HTTP_PROXY", "http://127.0.0.1:9"),
        ("HTTPS_PROXY", "http://127.0.0.1:9"),
        ("ALL_PROXY", "http://127.0.0.1:9"),
        ("http_proxy", "http://127.0.0.1:9"),
        ("OPENAI_API_KEY", "test-sentinel-key"),
    ]);
    let (endpoint, captured, server) =
        spawn_server(vec![Reply::ok(r#"{"data":[{"embedding":[0.5,0.5]}]}"#)]);
    let embedder = HttpEmbedder::new(config(&endpoint)).expect("valid config");
    let vectors = embedder
        .embed_blocking(&["hello".to_owned()])
        .expect("embeddings");
    assert_eq!(vectors, vec![vec![0.5, 0.5]]);
    server.join().expect("server");
    let requests = captured.lock().unwrap_or_else(|poison| poison.into_inner());
    let request = &requests[0];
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
}

#[test]
fn explicit_api_key_is_sent_and_redacted_from_debug() {
    let _guard = lock_tests();
    let (endpoint, captured, server) =
        spawn_server(vec![Reply::ok(r#"{"data":[{"embedding":[0.5,0.5]}]}"#)]);
    let mut cfg = config(&endpoint);
    cfg.api_key = Some("sk-explicit-secret".to_owned());
    let debug = format!("{:?}", cfg);
    let embedder = HttpEmbedder::new(cfg).expect("valid config");
    assert!(!debug.contains("sk-explicit-secret"));
    assert!(debug.contains("<redacted>"));
    let embedder_debug = format!("{embedder:?}");
    assert!(!embedder_debug.contains("sk-explicit-secret"));
    embedder
        .embed_blocking(&["hello".to_owned()])
        .expect("embeddings");
    server.join().expect("server");
    let requests = captured.lock().unwrap_or_else(|poison| poison.into_inner());
    assert_eq!(
        requests[0].header("authorization"),
        Some("Bearer sk-explicit-secret")
    );
    assert!(
        !format!("{embedder:?}").contains("sk-explicit-secret"),
        "debug output must never carry the key"
    );
}

#[test]
fn batch_split_preserves_order_and_count() {
    let _guard = lock_tests();
    let (endpoint, captured, server) = spawn_server(vec![
        Reply::ok(r#"{"data":[{"embedding":[1.0,0.0]},{"embedding":[0.0,1.0]}]}"#),
        Reply::ok(r#"{"data":[{"embedding":[0.5,0.5]}]}"#),
    ]);
    let mut cfg = config(&endpoint);
    cfg.batch_size = 2;
    let embedder = HttpEmbedder::new(cfg).expect("valid config");
    let vectors = embedder
        .embed_blocking(&["a".to_owned(), "b".to_owned(), "c".to_owned()])
        .expect("embeddings");
    assert_eq!(
        vectors,
        vec![vec![1.0, 0.0], vec![0.0, 1.0], vec![0.5, 0.5]]
    );
    server.join().expect("server");
    let requests = captured.lock().unwrap_or_else(|poison| poison.into_inner());
    assert_eq!(requests.len(), 2);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&requests[0].body).expect("json body"),
        serde_json::json!({ "model": MODEL, "input": ["a", "b"] })
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&requests[1].body).expect("json body"),
        serde_json::json!({ "model": MODEL, "input": ["c"] })
    );
}

#[test]
fn embedder_trait_fails_closed_on_failure() {
    let _guard = lock_tests();
    let mut cfg = config("http://127.0.0.1:9/v1/embeddings");
    cfg.dim = Some(2);
    let embedder = HttpEmbedder::new(cfg).expect("valid config");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("current-thread runtime");
    let result = runtime.block_on(embedder.embed_batch(&["hello".to_owned()]));
    assert!(matches!(result, Err(SpiError::EmbeddingsUnavailable)));
    // Invalid input (empty text) maps to the same lexical fallback signal as transport failures.
    let result = runtime.block_on(embedder.embed_batch(&[String::new()]));
    assert!(matches!(result, Err(SpiError::EmbeddingsUnavailable)));
    assert_eq!(embedder.identity().map(|identity| identity.dim), Some(2));
}

#[test]
fn local_discovery_only_returns_loopback_endpoints() {
    // Discovery is explicit and loopback-only: any server it finds must be canonical local
    // Ollama or LM Studio on a loopback address.
    let discovered = discover_local();
    for entry in discovered {
        assert!(
            entry.provider_id == "ollama" || entry.provider_id == "lm-studio",
            "discovery returns a canonical provider id: {}",
            entry.provider_id
        );
        assert!(
            entry.endpoint.starts_with("http://127.0.0.1:")
                || entry.endpoint.starts_with("http://localhost:"),
            "discovery never returns a non-loopback endpoint: {}",
            entry.endpoint
        );
    }
}
