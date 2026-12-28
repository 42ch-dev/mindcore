//! Layer 2: explicit opt-in discovery of local Ollama and LM Studio servers.
//!
//! Discovery only ever probes loopback literals `127.0.0.1` and `localhost`; it never runs
//! implicitly and never contacts a non-loopback host.

use std::time::{Duration, Instant};

use crate::http::{agent_for, validate_endpoint, Limits};
use crate::identity::ProviderPreset;

const OLLAMA_PORT: u16 = 11434;
const LM_STUDIO_PORT: u16 = 1234;
const DISCOVERY_LIMITS: Limits = Limits {
    total: Duration::from_secs(2),
    connect: Duration::from_millis(500),
    max_response_bytes: 1024 * 1024,
};
const LOOPBACK_HOSTS: [&str; 2] = ["127.0.0.1", "localhost"];
/// Caps the embeddings probes issued per host/family on top of the per-request limits.
const MAX_DISCOVERY_PROBES: usize = 8;

/// One discovered local embedding server and the models its embeddings probe validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredLocal {
    /// The provider preset matching the discovered server family.
    pub preset: ProviderPreset,
    /// The canonical provider id for that family.
    pub provider_id: &'static str,
    /// The discovered OpenAI-compatible embeddings endpoint URL.
    pub endpoint: String,
    /// Model ids from the server's listing endpoint validated by an embeddings probe.
    pub models: Vec<String>,
}

/// Probes loopback Ollama and LM Studio servers and returns the ones that answer a valid
/// embeddings probe. Never probes a non-loopback address and never runs implicitly.
pub fn discover_local() -> Vec<DiscoveredLocal> {
    let mut discovered = Vec::new();
    for host in LOOPBACK_HOSTS {
        if let Some(ollama) = probe_host(ProviderPreset::Ollama, host, OLLAMA_PORT) {
            discovered.push(ollama);
            break;
        }
    }
    for host in LOOPBACK_HOSTS {
        if let Some(lm_studio) = probe_host(ProviderPreset::LmStudio, host, LM_STUDIO_PORT) {
            discovered.push(lm_studio);
            break;
        }
    }
    discovered
}

fn is_loopback_host(host: &str) -> bool {
    host == "127.0.0.1" || host == "localhost"
}

fn probe_host(preset: ProviderPreset, host: &str, port: u16) -> Option<DiscoveredLocal> {
    if !is_loopback_host(host) {
        return None;
    }
    let base = format!("http://{host}:{port}");
    if validate_endpoint(&base).is_err() {
        return None;
    }
    let agent = agent_for(DISCOVERY_LIMITS);
    let models = match preset {
        ProviderPreset::Ollama => list_ollama_models(&agent, &base)?,
        ProviderPreset::LmStudio => list_lm_studio_models(&agent, &base)?,
        _ => return None,
    };
    let endpoint = format!("{base}/v1/embeddings");
    let deadline = Instant::now() + DISCOVERY_LIMITS.total;
    // Stable sort keeps listing order within the embedding-likely and remaining groups.
    let mut models = models;
    models.sort_by_key(|model| !is_embedding_like_model(model));
    let validated: Vec<String> = models
        .into_iter()
        .take(MAX_DISCOVERY_PROBES)
        .take_while(|_| Instant::now() < deadline)
        .filter(|model| validates_embeddings(&agent, &endpoint, model))
        .collect();
    if validated.is_empty() {
        return None;
    }
    Some(DiscoveredLocal {
        preset,
        provider_id: preset.provider_id(),
        endpoint,
        models: validated,
    })
}

fn is_embedding_like_model(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    ["embed", "bge", "e5", "nomic", "minilm", "mxbai"]
        .iter()
        .any(|needle| lower.contains(needle))
}

fn get_json(agent: &ureq::Agent, url: &str) -> Option<serde_json::Value> {
    let mut response = agent
        .get(url)
        .header("Accept", "application/json")
        .call()
        .ok()?;
    if !(200..300).contains(&response.status().as_u16()) {
        return None;
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(DISCOVERY_LIMITS.max_response_bytes as u64)
        .read_to_vec()
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn list_ollama_models(agent: &ureq::Agent, base: &str) -> Option<Vec<String>> {
    let value = get_json(agent, &format!("{base}/api/tags"))?;
    let models = value.get("models")?.as_array()?;
    let names: Vec<String> = models
        .iter()
        .filter_map(|model| {
            model
                .get("name")
                .or_else(|| model.get("model"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
        })
        .collect();
    (!names.is_empty()).then_some(names)
}

fn list_lm_studio_models(agent: &ureq::Agent, base: &str) -> Option<Vec<String>> {
    let value = get_json(agent, &format!("{base}/v1/models"))?;
    let models = value.get("data")?.as_array()?;
    let names: Vec<String> = models
        .iter()
        .filter_map(|model| {
            model
                .get("id")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
        })
        .collect();
    (!names.is_empty()).then_some(names)
}

fn validates_embeddings(agent: &ureq::Agent, endpoint: &str, model: &str) -> bool {
    let body = match serde_json::to_vec(&serde_json::json!({
        "model": model,
        "input": ["probe"],
    })) {
        Ok(body) => body,
        Err(_) => return false,
    };
    let mut response = match agent
        .post(endpoint)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .send(body)
    {
        Ok(response) => response,
        Err(_) => return false,
    };
    if !(200..300).contains(&response.status().as_u16()) {
        return false;
    }
    let bytes = match response
        .body_mut()
        .with_config()
        .limit(DISCOVERY_LIMITS.max_response_bytes as u64)
        .read_to_vec()
    {
        Ok(bytes) => bytes,
        Err(_) => return false,
    };
    crate::http::parse_response(&bytes, 1, None).is_ok()
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    use super::*;

    #[derive(Clone, Copy)]
    enum Family {
        Ollama,
        LmStudio,
    }

    type RequestLog = Arc<Mutex<Vec<(String, String)>>>;

    fn spawn_local_server(
        family: Family,
        models: &[&str],
        count: usize,
    ) -> (u16, RequestLog, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("local address").port();
        let requests = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let logged_requests = Arc::clone(&requests);
        let listing = match family {
            Family::Ollama => serde_json::json!({
                "models": models.iter().map(|name| serde_json::json!({ "name": name })).collect::<Vec<_>>()
            }),
            Family::LmStudio => serde_json::json!({
                "data": models.iter().map(|id| serde_json::json!({ "id": id })).collect::<Vec<_>>()
            }),
        }
        .to_string();
        let handle = thread::spawn(move || {
            for _ in 0..count {
                let (stream, _) = listener.accept().expect("accept");
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .expect("read timeout");
                let mut reader = BufReader::new(stream);
                let mut request_line = String::new();
                let _ = reader.read_line(&mut request_line);
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    let read = reader.read_line(&mut line).unwrap_or(0);
                    if read == 0 || line == "\r\n" || line == "\n" {
                        break;
                    }
                    if let Some((name, value)) = line.trim_end_matches(['\r', '\n']).split_once(':')
                    {
                        if name.trim().eq_ignore_ascii_case("content-length") {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut body = vec![0u8; content_length];
                if content_length > 0 {
                    let _ = reader.read_exact(&mut body);
                }
                let request_line = request_line.trim_end_matches(['\r', '\n']).to_owned();
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_owned();
                requests
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .push((request_line, path.clone()));
                let response_body = match (family, path.as_str()) {
                    (Family::Ollama, "/api/tags") | (Family::LmStudio, "/v1/models") => {
                        listing.clone()
                    }
                    (_, "/v1/embeddings") => {
                        let body = serde_json::from_slice::<serde_json::Value>(&body).ok();
                        let model = body
                            .as_ref()
                            .and_then(|body| body.get("model"))
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("");
                        if model.contains("embed-text") {
                            r#"{"data":[{"embedding":[0.25,-0.5,1.0]}]}"#.to_owned()
                        } else {
                            r#"{"error":"not an embedding model"}"#.to_owned()
                        }
                    }
                    _ => r#"{"error":"not found"}"#.to_owned(),
                };
                let status = if response_body.starts_with(r#"{"error"#) {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let mut stream = reader.into_inner();
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    response_body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.write_all(response_body.as_bytes());
                let _ = stream.flush();
            }
        });
        (port, logged_requests, handle)
    }

    #[test]
    fn discovery_probes_only_loopback_and_returns_canonical_identity_fields() {
        let (ollama_port, _requests, ollama_server) = spawn_local_server(
            Family::Ollama,
            &["chat-model", "nomic-embed-text", "bge-large-embed-text"],
            4,
        );
        let discovered = probe_host(ProviderPreset::Ollama, "127.0.0.1", ollama_port)
            .expect("loopback ollama is discovered");
        ollama_server.join().expect("ollama server");
        assert_eq!(discovered.preset, ProviderPreset::Ollama);
        assert_eq!(discovered.provider_id, "ollama");
        assert_eq!(
            discovered.endpoint,
            format!("http://127.0.0.1:{ollama_port}/v1/embeddings")
        );
        // The server lists a chat model first; every model is probed and every validated
        // embedding model is returned.
        assert_eq!(
            discovered.models,
            vec![
                "nomic-embed-text".to_string(),
                "bge-large-embed-text".to_string()
            ]
        );

        let (lm_port, _requests, lm_server) = spawn_local_server(
            Family::LmStudio,
            &["text-embedding-nomic-embed-text-v1.5"],
            2,
        );
        let discovered = probe_host(ProviderPreset::LmStudio, "127.0.0.1", lm_port)
            .expect("loopback lm studio is discovered");
        lm_server.join().expect("lm studio server");
        assert_eq!(discovered.preset, ProviderPreset::LmStudio);
        assert_eq!(discovered.provider_id, "lm-studio");
        assert_eq!(
            discovered.models,
            vec!["text-embedding-nomic-embed-text-v1.5".to_string()]
        );
    }

    #[test]
    fn discovery_probe_count_is_capped_and_keeps_validated_models() {
        let mut models = vec!["nomic-embed-text", "bge-large-embed-text"];
        let extra = vec![
            "chat-1", "chat-2", "chat-3", "chat-4", "chat-5", "chat-6", "chat-7", "chat-8",
            "chat-9", "chat-10",
        ];
        models.extend(extra);
        let (port, requests, server) =
            spawn_local_server(Family::Ollama, &models, 1 + MAX_DISCOVERY_PROBES);
        let discovered = probe_host(ProviderPreset::Ollama, "127.0.0.1", port)
            .expect("loopback ollama is discovered");
        server.join().expect("ollama server");
        let requests = requests.lock().unwrap_or_else(|poison| poison.into_inner());
        assert_eq!(requests.len(), 1 + MAX_DISCOVERY_PROBES);
        assert_eq!(
            requests
                .iter()
                .filter(|(_, path)| path == "/v1/embeddings")
                .count(),
            MAX_DISCOVERY_PROBES
        );
        assert_eq!(
            discovered.models,
            vec![
                "nomic-embed-text".to_string(),
                "bge-large-embed-text".to_string()
            ]
        );
    }

    #[test]
    fn embedding_model_after_probe_cap_is_discovered() {
        let models = vec![
            "chat-1",
            "chat-2",
            "chat-3",
            "chat-4",
            "chat-5",
            "chat-6",
            "chat-7",
            "chat-8",
            "chat-9",
            "chat-10",
            "nomic-embed-text",
        ];
        let (port, requests, server) =
            spawn_local_server(Family::Ollama, &models, 1 + MAX_DISCOVERY_PROBES);
        let discovered = probe_host(ProviderPreset::Ollama, "127.0.0.1", port)
            .expect("loopback ollama is discovered");
        server.join().expect("ollama server");
        let requests = requests.lock().unwrap_or_else(|poison| poison.into_inner());
        assert_eq!(requests.len(), 1 + MAX_DISCOVERY_PROBES);
        assert_eq!(
            requests
                .iter()
                .filter(|(_, path)| path == "/v1/embeddings")
                .count(),
            MAX_DISCOVERY_PROBES
        );
        assert_eq!(discovered.models, vec!["nomic-embed-text".to_string()]);
    }

    #[test]
    fn non_loopback_hosts_and_unrelated_presets_are_refused() {
        assert_eq!(
            probe_host(ProviderPreset::Ollama, "192.0.2.10", OLLAMA_PORT),
            None
        );
        assert_eq!(
            probe_host(ProviderPreset::LmStudio, "example.invalid", LM_STUDIO_PORT),
            None
        );
        assert_eq!(
            probe_host(ProviderPreset::OpenAi, "127.0.0.1", OLLAMA_PORT),
            None
        );
        for host in LOOPBACK_HOSTS {
            assert!(is_loopback_host(host));
        }
        assert!(!is_loopback_host("0.0.0.0"));
        assert!(!is_loopback_host("::1"));
    }
}
