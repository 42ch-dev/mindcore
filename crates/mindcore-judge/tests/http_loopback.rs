//! Deterministic loopback HTTP tests for `SystemOneHttpJudge`.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use mindcore_base::boundary::CallerId;
use mindcore_judge::{
    HttpJudgeError, Limits, RetryPolicy, SystemOneHttpConfig, SystemOneHttpJudge,
};
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    AbsorbCandidateOutcome, Capture, Mind, MindProviders, Recall, ABSORB_L2_CROSS_SCOPE_REDLINE,
    ABSORB_L2_SECRET_REDLINE, ABSORB_Q_CONTRADICTS, ABSORB_Q_DUPLICATE, ABSORB_Q_LASTING_FACT,
    ABSORB_Q_MULTI_FACT, ABSORB_Q_NOISE, ABSORB_Q_PROMPT_INJECTION, ABSORB_Q_SUPERSEDES,
};
use mindcore_spi::{Judge, JudgeAnswer, JudgeQuestion, JudgeRequest, SpiError};
use mindcore_sqlite::MindStore;
use serde_json::{json, Value};
use spoke_operations::SpokeResult;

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
    headers: Vec<(&'static str, &'static str)>,
    body: Vec<u8>,
}

impl Reply {
    fn ok(body: &str) -> Self {
        Self {
            status: "200 OK",
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
        }
    }

    fn status_with(status: &'static str, headers: Vec<(&'static str, &'static str)>) -> Self {
        Self {
            status,
            headers,
            body: Vec::new(),
        }
    }

    fn status_body(status: &'static str, body: &str) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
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
    let address = listener.local_addr().expect("local addr");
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
            let mut head = format!(
                "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
                reply.status,
                reply.body.len()
            );
            for (k, v) in reply.headers {
                head.push_str(&format!("{k}: {v}\r\n"));
            }
            head.push_str("Connection: close\r\n\r\n");
            let mut stream = reader.into_inner();
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&reply.body);
            let _ = stream.flush();
        }
    });
    (format!("http://{address}/v1/systemone"), captured, handle)
}

fn test_config(endpoint: &str) -> SystemOneHttpConfig {
    SystemOneHttpConfig {
        endpoint: endpoint.to_owned(),
        default_model: Some("jev-1.16.0".to_owned()),
        api_key: Some("ts-test-secret-key".to_owned()),
        limits: Limits {
            total: Duration::from_secs(3),
            connect: Duration::from_secs(1),
            max_response_bytes: 8 * 1024,
        },
        retry: RetryPolicy {
            max_retries: 2,
            initial_backoff: Duration::from_millis(5),
            max_backoff: Duration::from_millis(50),
        },
        enable_danger_zone_images: false,
        enable_danger_zone_long_context: false,
    }
}

fn bundled_request() -> JudgeRequest {
    let mut questions = BTreeMap::new();
    questions.insert(
        "is_fact".to_owned(),
        JudgeQuestion::Noul {
            instructions: Some(json!("Is candidate.text a lasting fact?")),
            criteria: None,
        },
    );
    let mut choice_criteria = BTreeMap::new();
    choice_criteria.insert("promote".to_owned(), json!("Keep the fact."));
    choice_criteria.insert("drop".to_owned(), json!("Discard noise."));
    questions.insert(
        "route".to_owned(),
        JudgeQuestion::Choice {
            instructions: Some(json!("Pick the matching route.")),
            criteria: choice_criteria,
        },
    );
    questions.insert(
        "salience".to_owned(),
        JudgeQuestion::Score {
            instructions: Some(json!("Rate durability.")),
            criteria: vec![json!("low"), json!("medium"), json!("high")],
        },
    );
    JudgeRequest {
        model: None,
        state: json!({ "candidate": { "text": "Workspace uses Rust 2021 edition." } }),
        questions,
        assets: None,
    }
}

fn valid_bundled_response_json() -> String {
    json!({
        "model": "jev-1.16.0",
        "answers": {
            "is_fact": { "type": "noul", "noul": 0.94 },
            "route": {
                "type": "choice",
                "choice": "promote",
                "confidence": 0.88,
                "probabilities": { "promote": 0.94, "drop": 0.06 }
            },
            "salience": {
                "type": "score",
                "score": 1.85,
                "confidence": 0.82,
                "legend": { "0": "low", "1": "medium", "2": "high" },
                "probabilities": { "0": 0.05, "1": 0.05, "2": 0.90 }
            }
        },
        "usage": { "input_tokens": 120, "output_tokens": 24 }
    })
    .to_string()
}

#[test]
fn handles_noul_choice_score_auth_and_danger_zone_headers() {
    let (endpoint, captured, server) =
        spawn_server(vec![Reply::ok(&valid_bundled_response_json())]);
    let mut cfg = test_config(&endpoint);
    cfg.enable_danger_zone_images = true;
    cfg.enable_danger_zone_long_context = true;
    let cfg_debug = format!("{cfg:?}");
    assert!(!cfg_debug.contains("ts-test-secret-key"));
    assert!(cfg_debug.contains("<redacted>"));

    let judge = SystemOneHttpJudge::new(cfg).expect("valid client");
    let judge_debug = format!("{judge:?}");
    assert!(!judge_debug.contains("ts-test-secret-key"));
    assert!(judge_debug.contains("<redacted>"));

    let resp = judge
        .evaluate_blocking(&bundled_request())
        .expect("valid bundled response");
    assert_eq!(resp.model, "jev-1.16.0");
    assert!(matches!(
        resp.answers.get("is_fact"),
        Some(JudgeAnswer::Noul { .. })
    ));
    assert!(matches!(
        resp.answers.get("route"),
        Some(JudgeAnswer::Choice { .. })
    ));
    assert!(matches!(
        resp.answers.get("salience"),
        Some(JudgeAnswer::Score { .. })
    ));
    assert_eq!(resp.usage.input_tokens, 120);
    assert_eq!(resp.usage.output_tokens, 24);

    server.join().expect("server");
    let reqs = captured.lock().unwrap_or_else(|p| p.into_inner());
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].request_line, "POST /v1/systemone HTTP/1.1");
    assert_eq!(
        reqs[0].header("authorization"),
        Some("Bearer ts-test-secret-key")
    );
    assert_eq!(reqs[0].header("typesafe-danger-zone-images"), Some("true"));
    assert_eq!(
        reqs[0].header("typesafe-danger-zone-long-context"),
        Some("true")
    );
    let sent: Value = serde_json::from_slice(&reqs[0].body).expect("json body");
    assert_eq!(sent["model"], "jev-1.16.0");
}

#[test]
fn retries_429_with_retry_after_and_succeeds() {
    let (endpoint, captured, server) = spawn_server(vec![
        Reply::status_with("429 Too Many Requests", vec![("Retry-After", "0")]),
        Reply::ok(&valid_bundled_response_json()),
    ]);
    let judge = SystemOneHttpJudge::new(test_config(&endpoint)).expect("valid client");
    let resp = judge
        .evaluate_blocking(&bundled_request())
        .expect("retry succeeds");
    assert_eq!(resp.model, "jev-1.16.0");
    server.join().expect("server");
    assert_eq!(captured.lock().unwrap_or_else(|p| p.into_inner()).len(), 2);
}

#[test]
fn returns_overloaded_when_529_exhausts_retries() {
    let (endpoint, captured, server) = spawn_server(vec![
        Reply::status_with("529 Overloaded", Vec::new()),
        Reply::status_with("529 Overloaded", Vec::new()),
        Reply::status_with("529 Overloaded", Vec::new()),
    ]);
    let judge = SystemOneHttpJudge::new(test_config(&endpoint)).expect("valid client");
    let err = judge
        .evaluate_blocking(&bundled_request())
        .expect_err("529 exhausted");
    assert_eq!(err, HttpJudgeError::Overloaded);
    server.join().expect("server");
    assert_eq!(captured.lock().unwrap_or_else(|p| p.into_inner()).len(), 3);
}

#[test]
fn rejects_401_400_422_malformed_and_invalid_probabilities_without_retry() {
    for (status, expected) in [
        ("401 Unauthorized", HttpJudgeError::Unauthorized),
        ("400 Bad Request", HttpJudgeError::BadRequest),
        ("422 Unprocessable Entity", HttpJudgeError::BadRequest),
    ] {
        let (endpoint, captured, server) =
            spawn_server(vec![Reply::status_with(status, Vec::new())]);
        let judge = SystemOneHttpJudge::new(test_config(&endpoint)).expect("valid client");
        let err = judge
            .evaluate_blocking(&bundled_request())
            .expect_err("typed error");
        assert_eq!(err, expected, "status {status}");
        server.join().expect("server");
        assert_eq!(
            captured.lock().unwrap_or_else(|p| p.into_inner()).len(),
            1,
            "{status} must not retry"
        );
    }

    let (endpoint, _, server) = spawn_server(vec![Reply::ok("{not-json")]);
    let judge = SystemOneHttpJudge::new(test_config(&endpoint)).expect("valid client");
    assert_eq!(
        judge.evaluate_blocking(&bundled_request()),
        Err(HttpJudgeError::Malformed)
    );
    server.join().expect("server");

    let bad_prob = json!({
        "model": "jev-1.16.0",
        "answers": {
            "is_fact": { "type": "noul", "noul": 1.42 },
            "route": {
                "type": "choice",
                "choice": "promote",
                "confidence": 0.9,
                "probabilities": { "promote": 0.9, "drop": 0.1 }
            },
            "salience": {
                "type": "score",
                "score": 1.0,
                "confidence": 0.9,
                "legend": { "0": "low", "1": "medium", "2": "high" },
                "probabilities": { "0": 0.2, "1": 0.6, "2": 0.2 }
            }
        },
        "usage": { "input_tokens": 10, "output_tokens": 2 }
    })
    .to_string();
    let (endpoint, _, server) = spawn_server(vec![Reply::ok(&bad_prob)]);
    let judge = SystemOneHttpJudge::new(test_config(&endpoint)).expect("valid client");
    assert_eq!(
        judge.evaluate_blocking(&bundled_request()),
        Err(HttpJudgeError::InvalidOutput)
    );
    server.join().expect("server");

    let huge = "x".repeat(16 * 1024);
    let (endpoint, _, server) = spawn_server(vec![Reply::status_body("200 OK", &huge)]);
    let judge = SystemOneHttpJudge::new(test_config(&endpoint)).expect("valid client");
    assert_eq!(
        judge.evaluate_blocking(&bundled_request()),
        Err(HttpJudgeError::TooLarge)
    );
    server.join().expect("server");
}

#[tokio::test]
async fn async_trait_maps_errors_and_never_coerces_to_no_or_drop() {
    let (endpoint, _, server) =
        spawn_server(vec![Reply::status_with("401 Unauthorized", Vec::new())]);
    let judge = SystemOneHttpJudge::new(test_config(&endpoint)).expect("valid client");
    let err = judge
        .evaluate(&bundled_request())
        .await
        .expect_err("must return typed SpiError");
    assert!(matches!(err, SpiError::JudgeFailed(_)), "got {err:?}");
    server.join().expect("server");
}

#[test]
fn rejects_model_conflict_between_query_default_and_request() {
    let err = SystemOneHttpJudge::new(SystemOneHttpConfig {
        endpoint: "http://127.0.0.1:9/v1/systemone?model=jev-1.15.0".to_owned(),
        default_model: Some("jev-1.16.0".to_owned()),
        ..SystemOneHttpConfig::default()
    })
    .expect_err("query/default conflict");
    assert_eq!(err, HttpJudgeError::ModelConflict);

    let judge = SystemOneHttpJudge::new(test_config("http://127.0.0.1:9/v1/systemone"))
        .expect("valid client");
    let mut req = bundled_request();
    req.model = Some("jev-1.15.0".to_owned());
    assert_eq!(
        judge.evaluate_blocking(&req),
        Err(HttpJudgeError::ModelConflict)
    );
}

fn ok<T>(result: SpokeResult<T>, step: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => {
            panic!("{step} refused: {}: {}", reject.code, reject.message)
        }
    }
}

#[tokio::test]
async fn integrates_with_mind_with_providers_for_absorb() {
    let response_json = json!({
        "model": "jev-1.16.0",
        "answers": {
            ABSORB_Q_LASTING_FACT: { "type": "noul", "noul": 0.96 },
            ABSORB_Q_NOISE: { "type": "noul", "noul": 0.02 },
            ABSORB_Q_MULTI_FACT: { "type": "noul", "noul": 0.02 },
            ABSORB_Q_DUPLICATE: { "type": "noul", "noul": 0.02 },
            ABSORB_Q_SUPERSEDES: { "type": "noul", "noul": 0.02 },
            ABSORB_Q_CONTRADICTS: { "type": "noul", "noul": 0.02 },
            ABSORB_Q_PROMPT_INJECTION: { "type": "noul", "noul": 0.01 },
            ABSORB_L2_SECRET_REDLINE: { "type": "noul", "noul": 0.01 },
            ABSORB_L2_CROSS_SCOPE_REDLINE: { "type": "noul", "noul": 0.01 },
        },
        "usage": { "input_tokens": 110, "output_tokens": 21 }
    })
    .to_string();
    let (endpoint, captured, server) = spawn_server(vec![Reply::ok(&response_json)]);
    let judge = Arc::new(SystemOneHttpJudge::new(test_config(&endpoint)).expect("valid judge"));

    let dir = tempfile::TempDir::new().expect("tempdir");
    let store = MindStore::open(&dir.path().join("mind.db"))
        .await
        .expect("open store");
    let owner = CallerId::new("caller_http_judge");
    let subject = "subj_http_judge";
    let created = ok(
        minds::create(
            &store,
            &CreateMind {
                mind_id: None,
                display_name: Some("HTTP Judge Mind".to_owned()),
                owner: owner.clone(),
            },
        )
        .await,
        "create mind",
    );
    sqlx::query(
        "INSERT INTO memory_subjects (space_id, subject_id, status, revision, created_at) \
         VALUES (?, ?, 'active', 1, '2026-01-01T00:00:00.000Z')",
    )
    .bind(created.id.as_str())
    .bind(subject)
    .execute(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("provision subject");

    let mind = ok(Mind::open(&store, &owner, &created.id).await, "open mind")
        .with_providers(MindProviders::default().with_judge(judge));
    let fact = "MindCore core crates stay zero-network by default";
    let content = json!({ "text": fact });
    let ext = json!({
        "mindcore": { "source_id": "notes/1", "quote_span": { "start": 0, "end": fact.len() } }
    });
    let outcome = ok(
        mind.absorb(&Capture {
            subject,
            context: None,
            content: &content,
            occurred_at: None,
            kind_hint: Some("fact"),
            idempotency_key: "http-judge-absorb-1",
            extensions: Some(&ext),
        })
        .await,
        "absorb with http judge",
    );
    assert!(matches!(
        outcome.as_slice(),
        [AbsorbCandidateOutcome::Settled { .. }]
    ));
    let selection = json!({ "mode": "subject_all" });
    let recalled = ok(
        mind.recall(&Recall {
            subject,
            selection: &selection,
            max_items: 10,
            max_bytes: None,
            query: None,
            cursor: None,
        })
        .await,
        "recall promoted fact",
    );
    match recalled {
        mindcore_runtime::MemoryRecallResponse::Variant0 { records, .. } => {
            assert_eq!(records.len(), 1);
        }
        other => panic!("unexpected recall response: {other:?}"),
    }
    server.join().expect("server");
    assert_eq!(captured.lock().unwrap_or_else(|p| p.into_inner()).len(), 1);
}
