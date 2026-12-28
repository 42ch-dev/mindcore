//! Cross-consumer shared-Mind proof: two independent `HttpEmbedder` instances configured
//! through the canonical identity write and read the same SQLite vector partition.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread;

use mindcore_embed::{HttpEmbedder, HttpEmbedderConfig, Limits, ProviderPreset};
use mindcore_spi::Embedder;
use mindcore_sqlite::vectors::{identity_hash, read_record_vectors, upsert_record_vector};
use mindcore_sqlite::MindStore;
use spoke_operations::SpokeResult;
use tempfile::TempDir;

const MODEL: &str = "nomic-embed-text";

fn spawn_embeddings_server(body: &'static str) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let address = listener.local_addr().expect("local address");
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .expect("read timeout");
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let _ = reader.read_line(&mut line);
        let mut content_length = 0usize;
        loop {
            let mut header = String::new();
            let read = reader.read_line(&mut header).unwrap_or(0);
            if read == 0 || header == "\r\n" || header == "\n" {
                break;
            }
            if let Some((name, value)) = header.trim_end_matches(['\r', '\n']).split_once(':') {
                if name.trim().eq_ignore_ascii_case("content-length") {
                    content_length = value.trim().parse().unwrap_or(0);
                }
            }
        }
        let mut request_body = vec![0u8; content_length];
        if content_length > 0 {
            let _ = reader.read_exact(&mut request_body);
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let mut stream = reader.into_inner();
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.write_all(body.as_bytes());
        let _ = stream.flush();
    });
    (format!("http://{address}/v1/embeddings"), handle)
}

fn embedder(endpoint: &str) -> HttpEmbedder {
    HttpEmbedder::new(HttpEmbedderConfig {
        endpoint: endpoint.to_owned(),
        model: MODEL.to_owned(),
        provider: ProviderPreset::Ollama,
        provider_id_override: None,
        model_version: "1".to_owned(),
        dim: Some(2),
        api_key: None,
        limits: Limits {
            total: std::time::Duration::from_secs(2),
            connect: std::time::Duration::from_secs(1),
            max_response_bytes: 1024,
        },
        batch_size: 32,
    })
    .expect("valid embedder config")
}

#[tokio::test]
async fn two_consumers_with_the_same_canonical_identity_share_one_vector_partition() {
    let temp = TempDir::new().expect("temporary root");
    let store = MindStore::open(&temp.path().join("shared.db"))
        .await
        .expect("open shared store");

    // Two independent consumers construct their own embedder with the same canonical identity.
    let (endpoint_a, server_a) = spawn_embeddings_server(r#"{"data":[{"embedding":[1.0,0.0]}]}"#);
    let (endpoint_b, server_b) = spawn_embeddings_server(r#"{"data":[{"embedding":[0.0,1.0]}]}"#);
    let consumer_a = embedder(&endpoint_a);
    let consumer_b = embedder(&endpoint_b);
    let identity_a = consumer_a.identity().expect("consumer A identity").clone();
    let identity_b = consumer_b.identity().expect("consumer B identity").clone();
    assert_eq!(identity_a, identity_b);
    assert_eq!(identity_a.provider_id, "ollama");
    assert_eq!(identity_a.model_id, MODEL);

    // Consumer A embeds a live record and writes its vector under the canonical identity hash.
    let vector_a = consumer_a
        .embed_batch(&["north gate".to_owned()])
        .await
        .expect("consumer A embed")
        .remove(0);
    server_a.join().expect("server A");
    let hash_a = expect_ok(
        identity_hash(
            &identity_a.provider_id,
            &identity_a.model_id,
            &identity_a.model_version,
            identity_a.dim,
        ),
        "identity hash A",
    );
    {
        let mut lease = store
            .connection()
            .acquire()
            .await
            .expect("store connection");
        expect_ok(
            upsert_record_vector(&mut *lease, "rec_shared", &hash_a, 1, &vector_a).await,
            "write consumer A vector",
        );
    }

    // Consumer B derives the same hash independently and reads the same record partition.
    let hash_b = expect_ok(
        identity_hash(
            &identity_b.provider_id,
            &identity_b.model_id,
            &identity_b.model_version,
            identity_b.dim,
        ),
        "identity hash B",
    );
    assert_eq!(hash_a, hash_b);
    let read = {
        let mut lease = store
            .connection()
            .acquire()
            .await
            .expect("store connection");
        expect_ok(
            read_record_vectors(&mut *lease, &hash_b, &[("rec_shared", 1)], identity_b.dim).await,
            "read shared partition",
        )
    };
    assert_eq!(read, vec![Some(vector_a.clone())]);

    // Consumer B's own embedding is a different vector, but shares the same partition key.
    let vector_b = consumer_b
        .embed_batch(&["north gate".to_owned()])
        .await
        .expect("consumer B embed")
        .remove(0);
    server_b.join().expect("server B");
    {
        let mut lease = store
            .connection()
            .acquire()
            .await
            .expect("store connection");
        expect_ok(
            upsert_record_vector(&mut *lease, "rec_shared_b", &hash_b, 1, &vector_b).await,
            "write consumer B vector",
        );
        let page = expect_ok(
            read_record_vectors(
                &mut *lease,
                &hash_a,
                &[("rec_shared", 1), ("rec_shared_b", 1)],
                identity_a.dim,
            )
            .await,
            "consumer A reads both rows",
        );
        assert_eq!(page, vec![Some(vector_a), Some(vector_b)]);
    }

    store.close().await;
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}
