//! Deterministic loopback tests for the `mindcore-embed` Native Shell module.

use std::future::Future;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use mindcore_embed_nshm::{EmbedderConfig, MindcoreEmbed};

static TEST_LOCK: Mutex<()> = Mutex::new(());
const MODEL: &str = "nomic-embed-text";

fn lock_tests() -> MutexGuard<'static, ()> {
    TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("a current-thread runtime")
        .block_on(future)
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
}

impl Reply {
    fn ok(body: &str) -> Self {
        Self {
            status: "200 OK",
            body: body.as_bytes().to_vec(),
        }
    }

    fn status(status: &'static str) -> Self {
        Self {
            status,
            body: Vec::new(),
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
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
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

#[test]
fn probe_learns_identity_and_embed_returns_canonical_vector_view() {
    let _guard = lock_tests();
    let (endpoint, captured, server) = spawn_server(vec![
        Reply::ok(r#"{"data":[{"embedding":[0.25,-0.5,1.5]}]}"#),
        Reply::ok(r#"{"data":[{"embedding":[1.0,2.0,3.0]}]}"#),
    ]);
    let mut cfg = config(&endpoint);
    cfg.preset = Some("ollama".to_owned());
    assert!(block_on(MindcoreEmbed::probe(cfg.clone())));
    let view = block_on(MindcoreEmbed::embed(cfg, "hello".to_owned())).expect("embedding view");
    server.join().expect("server");

    assert_eq!(view.vector, vec![1.0, 2.0, 3.0]);
    assert_eq!(view.identity.provider_id, "ollama");
    assert_eq!(view.identity.model_id, MODEL);
    assert_eq!(view.identity.model_version, "1");
    assert_eq!(view.identity.dim, 3);

    let requests = captured.lock().unwrap_or_else(|poison| poison.into_inner());
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].request_line, "POST /v1/embeddings HTTP/1.1");
    assert_eq!(requests[0].header("content-type"), Some("application/json"));
    assert_eq!(requests[0].header("accept"), Some("application/json"));
    assert_eq!(requests[0].header("authorization"), None);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&requests[0].body).expect("json body"),
        serde_json::json!({ "model": MODEL, "input": ["probe"] })
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&requests[1].body).expect("json body"),
        serde_json::json!({ "model": MODEL, "input": ["hello"] })
    );
}

#[test]
fn default_preset_is_openai_compat_and_provider_override_wins() {
    let _guard = lock_tests();
    let (endpoint, _captured, server) =
        spawn_server(vec![Reply::ok(r#"{"data":[{"embedding":[0.5,0.5]}]}"#)]);
    let view = block_on(MindcoreEmbed::embed(config(&endpoint), "query".to_owned()))
        .expect("default preset view");
    server.join().expect("server");
    assert_eq!(view.identity.provider_id, "openai-compat");
    assert_eq!(view.identity.model_id, MODEL);
    assert_eq!(view.identity.dim, 2);

    let (endpoint, _captured, server) =
        spawn_server(vec![Reply::ok(r#"{"data":[{"embedding":[0.5,0.5]}]}"#)]);
    let mut cfg = config(&endpoint);
    cfg.preset = Some("ollama".to_owned());
    cfg.provider_id = Some("custom-provider".to_owned());
    let view =
        block_on(MindcoreEmbed::embed(cfg, "query".to_owned())).expect("provider override view");
    server.join().expect("server");
    assert_eq!(view.identity.provider_id, "custom-provider");
}

#[test]
fn explicit_api_key_is_sent_as_bearer_and_never_logged() {
    let _guard = lock_tests();
    let (endpoint, captured, server) = spawn_server(vec![
        Reply::ok(r#"{"data":[{"embedding":[1.0,2.0]}]}"#),
        Reply::ok(r#"{"data":[{"embedding":[3.0,4.0]}]}"#),
    ]);
    let mut cfg = config(&endpoint);
    cfg.api_key = Some("sk-loopback-secret".to_owned());
    let debug = format!("{cfg:?}");
    assert!(!debug.contains("sk-loopback-secret"));
    assert!(block_on(MindcoreEmbed::probe(cfg.clone())));
    let view = block_on(MindcoreEmbed::embed(cfg, "query".to_owned())).expect("embedding view");
    server.join().expect("server");
    assert_eq!(view.vector, vec![3.0, 4.0]);
    assert_eq!(view.identity.dim, 2);

    let requests = captured.lock().unwrap_or_else(|poison| poison.into_inner());
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        assert_eq!(
            request.header("authorization"),
            Some("Bearer sk-loopback-secret")
        );
    }
}

#[test]
fn transport_http_and_shape_failures_degrade_to_false_and_none() {
    let _guard = lock_tests();
    let (endpoint, _captured, server) = spawn_server(vec![
        Reply::status("503 Service Unavailable"),
        Reply::ok("not json"),
        Reply::ok(r#"{"data":[{"embedding":[]}]}"#),
    ]);
    assert!(!block_on(MindcoreEmbed::probe(config(&endpoint))));
    assert!(block_on(MindcoreEmbed::embed(config(&endpoint), "query".to_owned())).is_none());
    assert!(block_on(MindcoreEmbed::embed(config(&endpoint), "query".to_owned())).is_none());
    server.join().expect("server");

    // A refused connection degrades the same way as any transport failure.
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.local_addr().expect("local address")
    };
    let endpoint = format!("http://{closed}/v1/embeddings");
    assert!(!block_on(MindcoreEmbed::probe(config(&endpoint))));
    assert!(block_on(MindcoreEmbed::embed(config(&endpoint), "query".to_owned())).is_none());
}

#[test]
fn disabled_empty_and_invalid_configs_never_touch_the_network() {
    let _guard = lock_tests();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let address = listener.local_addr().expect("local address");
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let endpoint = format!("http://{address}/v1/embeddings");

    let mut disabled = config(&endpoint);
    disabled.enabled = false;
    assert!(block_on(MindcoreEmbed::embed(disabled, "query".to_owned())).is_none());

    assert!(block_on(MindcoreEmbed::embed(config(&endpoint), String::new())).is_none());

    let mut invalid_preset = config(&endpoint);
    invalid_preset.preset = Some("unknown".to_owned());
    assert!(!block_on(MindcoreEmbed::probe(invalid_preset.clone())));
    assert!(block_on(MindcoreEmbed::embed(invalid_preset, "query".to_owned())).is_none());

    let mut invalid_provider = config(&endpoint);
    invalid_provider.provider_id = Some("   ".to_owned());
    assert!(!block_on(MindcoreEmbed::probe(invalid_provider.clone())));
    assert!(block_on(MindcoreEmbed::embed(invalid_provider, "query".to_owned())).is_none());

    let invalid_endpoint = config("ftp://127.0.0.1/v1/embeddings");
    assert!(!block_on(MindcoreEmbed::probe(invalid_endpoint.clone())));
    assert!(block_on(MindcoreEmbed::embed(invalid_endpoint, "query".to_owned())).is_none());

    assert_eq!(
        listener.accept().expect_err("no connection arrives").kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn probe_still_checks_connectivity_while_semantic_retrieval_is_disabled() {
    let _guard = lock_tests();
    let (endpoint, _captured, server) =
        spawn_server(vec![Reply::ok(r#"{"data":[{"embedding":[0.5,0.5]}]}"#)]);
    let mut cfg = config(&endpoint);
    cfg.enabled = false;
    assert!(block_on(MindcoreEmbed::probe(cfg)));
    server.join().expect("server");
}

#[test]
fn discover_local_returns_only_loopback_servers() {
    let _guard = lock_tests();
    let discovered = block_on(MindcoreEmbed::discover_local());
    for entry in &discovered {
        assert!(
            entry.endpoint.starts_with("http://127.0.0.1:")
                || entry.endpoint.starts_with("http://localhost:"),
            "non-loopback endpoint discovered: {}",
            entry.endpoint
        );
        assert!(matches!(entry.provider_id.as_str(), "ollama" | "lm-studio"));
        assert_eq!(entry.preset, entry.provider_id);
        assert!(!entry.models.is_empty());
    }
}
