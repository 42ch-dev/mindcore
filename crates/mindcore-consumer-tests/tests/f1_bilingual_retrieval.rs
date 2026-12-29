//! F1: 20-case EN/ZH/mixed bilingual retrieval through real public APIs and a loopback
//! OpenAI-compatible embeddings server.
//!
//! The test proves the deterministic pipeline, not real-model recall quality: a loopback
//! `HttpEmbedder` maps concept words and their translations to shared basis axes, the corpus is
//! written through documents, knowledge and memory APIs, `Mind::reindex_vectors` fills the
//! identity-partitioned vector caches, and 20 bilingual queries are ranked with hybrid retrieval.
//! Every vector comes from the public embedder/reindex path; this file contains no direct vector
//! storage writes.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use mindcore_embed::{identity_for, HttpEmbedder, HttpEmbedderConfig, Limits, ProviderPreset};
use mindcore_runtime::ingest::SourceDocument;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    activation, journal_dir, CallerId, Capture, Embedder, HostServices, KnowledgeEntry,
    MemoryCandidatesReviewDecision, MemorySubjectsEnsureRequest, Mind, MindProviders, MindStore,
    Principal, Recall, RetainedRecord, SpokeResult, TenantAuthorities, TenantRepos,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const OWNER: &str = "caller_f1";
const TENANT: &str = "acme";
const SUBJECT: &str = "subj_f1";
const MODEL: &str = "f1-concept-axes";
const MODEL_VERSION: &str = "1";
const DIM: usize = 24;
const FRAME_BUDGET: usize = 131_072;

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

/// One concept axis and the English/Chinese keywords that map to it.
const CONCEPTS: &[(&str, &[&str])] = &[
    ("lighthouse", &["lighthouse", "beacon", "灯塔"]),
    ("glacier", &["glacier", "icefield", "冰川"]),
    ("orchard", &["orchard", "grove", "果园"]),
    ("compass", &["compass", "navigator", "指南针"]),
    ("lantern", &["lantern", "lamplight", "灯笼"]),
    ("telescope", &["telescope", "observatory", "望远镜"]),
    ("pottery", &["pottery", "ceramic", "陶器"]),
    ("waterfall", &["waterfall", "cascade", "瀑布"]),
    ("peacock", &["peacock", "plumage", "孔雀"]),
    ("avalanche", &["avalanche", "snowslide", "雪崩"]),
    ("mosaic", &["mosaic", "tessera", "马赛克"]),
    ("vineyard", &["vineyard", "grapevine", "葡萄园"]),
    ("dragonfly", &["dragonfly", "damselfly", "蜻蜓"]),
    ("cathedral", &["cathedral", "nave", "大教堂"]),
    ("sundial", &["sundial", "gnomon", "日晷"]),
    ("coral", &["coral", "reef", "珊瑚"]),
    ("cinnamon", &["cinnamon", "spicebark", "肉桂"]),
    ("bazaar", &["bazaar", "marketplace", "集市"]),
    ("canyon", &["canyon", "gorge", "峡谷"]),
    ("obsidian", &["obsidian", "tektite", "黑曜石"]),
];

/// Deterministic concept-axis vector: matching concept keywords set their shared axes; text
/// without a concept falls back to a stable signed vector near-orthogonal to every basis axis.
fn embed_text(text: &str) -> Vec<f32> {
    let lower = text.to_lowercase();
    let mut vector = vec![0.0f32; DIM];
    let mut matched = false;
    for (axis, (_, keywords)) in CONCEPTS.iter().enumerate() {
        if keywords.iter().any(|keyword| lower.contains(keyword)) {
            vector[axis] = 1.0;
            matched = true;
        }
    }
    if !matched {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for byte in lower.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        for (axis, slot) in vector.iter_mut().enumerate() {
            let mut mixed = hash ^ (axis as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            mixed ^= mixed >> 33;
            mixed = mixed.wrapping_mul(0xff51_afd7_ed55_8ccd);
            mixed ^= mixed >> 33;
            let sign = if mixed & 1 == 0 { 1.0 } else { -1.0 };
            let magnitude = 0.25 + ((mixed >> 8) & 0x7f) as f32 / 256.0;
            *slot = sign * magnitude;
        }
    }
    vector
}

fn find_header_end(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|position| position + 4)
}

fn parse_content_length(headers: &[u8]) -> usize {
    let text = String::from_utf8_lossy(headers);
    for line in text.split("\r\n") {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                return value.trim().parse().unwrap_or(0);
            }
        }
    }
    0
}

/// Spawn the loopback OpenAI-compatible embeddings server on `127.0.0.1:0`.
fn spawn_embedding_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback embeddings server");
    let addr = listener.local_addr().expect("loopback address");
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            let header_end = loop {
                match stream.read(&mut buffer) {
                    Ok(0) => break None,
                    Ok(read) => {
                        request.extend_from_slice(&buffer[..read]);
                        if let Some(end) = find_header_end(&request) {
                            break Some(end);
                        }
                    }
                    Err(_) => break None,
                }
            };
            let Some(header_end) = header_end else {
                continue;
            };
            let content_length = parse_content_length(&request[..header_end]);
            while request.len() < header_end + content_length {
                match stream.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => request.extend_from_slice(&buffer[..read]),
                    Err(_) => break,
                }
            }
            let body_end = request.len().min(header_end + content_length);
            let body = &request[header_end..body_end];
            let payload: Value = match serde_json::from_slice(body) {
                Ok(payload) => payload,
                Err(_) => continue,
            };
            let inputs = payload
                .get("input")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let data: Vec<Value> = inputs
                .iter()
                .filter_map(Value::as_str)
                .map(|text| json!({ "embedding": embed_text(text) }))
                .collect();
            let response_body =
                serde_json::to_vec(&json!({ "data": data })).expect("encode embeddings");
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                response_body.len()
            );
            let _ = stream.write_all(headers.as_bytes());
            let _ = stream.write_all(&response_body);
            let _ = stream.flush();
            let _ = stream.shutdown(Shutdown::Write);
        }
    });
    format!("http://{addr}/v1/embeddings")
}

struct Host {
    store: MindStore,
    repos: Arc<TenantRepos>,
    principal: Principal,
    mind: String,
    journal: PathBuf,
    _dir: TempDir,
}

async fn host() -> Host {
    let dir = TempDir::new().expect("temporary root");
    let authorities = Arc::new(ok(TenantAuthorities::open(dir.path().join("root")).await));
    let tenant = ok(authorities.for_tenant(TENANT).await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant(TENANT).await);
    ok(activation::activate(&tenant.connection).await);
    let store = MindStore::from_tenant(&tenant, HostServices::single_threaded());
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("F1 Bilingual".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let principal: Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": {"mindcore": {"tenant": TENANT}},
    }))
    .expect("principal");
    let journal = dir.path().join("journal");
    std::fs::create_dir_all(&journal).expect("journal root");
    Host {
        store,
        repos,
        principal,
        mind: created.id.as_str().to_owned(),
        journal,
        _dir: dir,
    }
}

impl Host {
    async fn handle(&self, providers: MindProviders) -> Mind {
        ok(
            Mind::open_authenticated(&self.store, self.principal.clone(), &self.mind, &self.repos)
                .await,
        )
        .with_journal_publisher(journal_dir(self.journal.clone()))
        .with_providers(providers)
    }

    async fn close(self) {
        self.store.close().await;
    }
}

async fn ensure_subject(handle: &Mind, space: &str, subject: &str) {
    let request: MemorySubjectsEnsureRequest =
        serde_json::from_value(json!({ "space_id": space, "subject_id": subject }))
            .expect("ensure subject request");
    ok(handle.ensure_subject(&request).await);
}

async fn write_document(handle: &Mind, entry_id: &str, text: &str, key: &str) {
    let written = ok(handle
        .write_document(
            &SourceDocument {
                entry_id: entry_id.to_owned(),
                bytes: text.to_owned(),
            },
            None,
            key,
        )
        .await);
    assert_eq!(written.entry_id, entry_id);
}

fn fact_entry(entry_id: &str, canonical_name: &str, summary: &str) -> KnowledgeEntry {
    serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": "fact",
        "canonical_name": canonical_name,
        "status": "confirmed",
        "body": { "summary": summary },
        "extensions": {},
        "revision": 1,
        "source_anchor": {
            "schema_version": 1,
            "source_id": format!("docs/{entry_id}.md"),
            "extensions": {"mindcore": {}},
        },
    }))
    .expect("valid fact entry")
}

async fn capture_and_promote(handle: &Mind, subject: &str, key: &str, text: &str) -> String {
    let content = json!({ "text": text });
    let extensions = json!({
        "mindcore": {
            "provenance_kind": "manual_note",
            "author_id": OWNER,
            "note": text,
        }
    });
    let response = ok(handle
        .capture(&Capture {
            subject,
            context: None,
            content: &content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: key,
            extensions: Some(&extensions),
        })
        .await);
    let captured = serde_json::to_value(&response).expect("capture response prints");
    let candidate_id = captured["result"]["candidate_ids"][0]
        .as_str()
        .expect("capture candidate id")
        .to_owned();
    let decision: MemoryCandidatesReviewDecision =
        serde_json::from_value(json!({ "action": "promote" })).expect("promote decision");
    let reviewed = ok(handle
        .review(&candidate_id, &decision, &format!("{key}-review"))
        .await);
    let reviewed = serde_json::to_value(&reviewed).expect("review response prints");
    reviewed["result"]["record_ids"][0]
        .as_str()
        .expect("promoted record id")
        .to_owned()
}

#[derive(Clone, Copy, Debug)]
enum Layer {
    Document,
    Knowledge,
    Memory,
}

struct Case {
    name: &'static str,
    layer: Layer,
    query: &'static str,
    target_id: String,
    target_text: &'static str,
    topic: usize,
    vector_only: bool,
}

fn case(
    name: &'static str,
    layer: Layer,
    query: &'static str,
    target_id: impl Into<String>,
    target_text: &'static str,
    topic: usize,
    vector_only: bool,
) -> Case {
    Case {
        name,
        layer,
        query,
        target_id: target_id.into(),
        target_text,
        topic,
        vector_only,
    }
}

#[tokio::test]
async fn f1_20_case_bilingual_retrieval_uses_served_hybrid_pipeline() {
    let document_texts = [
        "The lighthouse beacon guides vessels near the rocky shore.",
        "冰川在寒冷山谷中缓慢移动。",
        "The orchard grove grows apple trees each season.",
        "指南针帮助旅行者辨认方向。",
        "A brass lantern lights the path at night.",
        "望远镜架设在安静的山顶。",
        "Ancient pottery ceramic bowls were found here.",
        "瀑布从高处的岩壁落下。",
        "The peacock displays bright plumage in spring.",
        "雪崩封锁了北边的山口。",
    ];
    let fact_summaries = [
        "马赛克拼出几何图案。",
        "The vineyard grapevine needs warm sunlight.",
        "蜻蜓掠过池塘表面。",
        "The cathedral nave holds stone arches.",
        "日晷用影子标记时间。",
    ];
    let memory_texts = [
        "Coral reef fish swim in clear water.",
        "肉桂散发温暖的香气。",
        "The bazaar marketplace opens before sunrise.",
        "峡谷两侧是高耸的岩壁。",
        "Obsidian tektite forms from cooling lava.",
    ];

    let endpoint = spawn_embedding_server();
    let embedder = Arc::new(
        HttpEmbedder::new(HttpEmbedderConfig {
            endpoint,
            model: MODEL.to_owned(),
            provider: ProviderPreset::OpenAiCompat,
            provider_id_override: None,
            model_version: MODEL_VERSION.to_owned(),
            dim: Some(DIM),
            api_key: None,
            limits: Limits::default(),
            batch_size: 0,
        })
        .expect("loopback embedder config"),
    );
    let identity = embedder.identity().expect("configured identity").clone();
    assert_eq!(
        identity,
        identity_for(ProviderPreset::OpenAiCompat, MODEL, MODEL_VERSION, DIM)
            .expect("canonical identity")
    );
    assert_eq!(
        embedder.probe().expect("loopback probe"),
        identity,
        "the loopback server answers the configured dimension"
    );

    let host = host().await;
    let embedded: Arc<dyn Embedder> = embedder.clone();
    let handle = host
        .handle(MindProviders {
            embedder: Some(embedded),
            ..MindProviders::default()
        })
        .await;
    let mind_id = host.mind.clone();
    ensure_subject(&handle, &mind_id, SUBJECT).await;

    for (index, text) in document_texts.iter().enumerate() {
        write_document(
            &handle,
            &format!("spec.f1_doc_{index}"),
            text,
            &format!("f1-doc-{index}"),
        )
        .await;
    }
    for (index, summary) in fact_summaries.iter().enumerate() {
        ok(handle
            .knowledge_put(
                fact_entry(
                    &format!("fact.f1_{index}"),
                    &format!("f1 fact {index} concept"),
                    summary,
                ),
                None,
                &format!("f1-fact-{index}"),
            )
            .await);
    }
    let mut memory_ids = Vec::new();
    for (index, text) in memory_texts.iter().enumerate() {
        let record_id =
            capture_and_promote(&handle, SUBJECT, &format!("f1-mem-{index}"), text).await;
        memory_ids.push(record_id);
    }

    // Project every written document before the explicit reindex, then assert the real API filled
    // all three vector partitions under the configured identity.
    ok(handle.search("f1-warmup-absent", 1).await);
    let report = ok(handle.reindex_vectors().await);
    assert!(
        report.document_sections >= document_texts.len(),
        "reindex embedded document sections: {report:?}"
    );
    assert!(
        report.knowledge_entries >= fact_summaries.len() + 1,
        "reindex embedded knowledge entries including the carrier: {report:?}"
    );
    assert_eq!(
        report.memory_records,
        memory_texts.len(),
        "reindex embedded every live memory record: {report:?}"
    );
    assert!(report.batches >= 1, "reindex used the batched embedder");

    let cases = vec![
        case(
            "lighthouse_zh",
            Layer::Document,
            "灯塔",
            "spec.f1_doc_0",
            document_texts[0],
            0,
            true,
        ),
        case(
            "glacier_en",
            Layer::Document,
            "glacier",
            "spec.f1_doc_1",
            document_texts[1],
            1,
            true,
        ),
        case(
            "orchard_mixed",
            Layer::Document,
            "orchard 果园",
            "spec.f1_doc_2",
            document_texts[2],
            2,
            false,
        ),
        case(
            "compass_en",
            Layer::Document,
            "compass navigator",
            "spec.f1_doc_3",
            document_texts[3],
            3,
            true,
        ),
        case(
            "lantern_zh",
            Layer::Document,
            "灯笼",
            "spec.f1_doc_4",
            document_texts[4],
            4,
            true,
        ),
        case(
            "telescope_en",
            Layer::Document,
            "telescope observatory",
            "spec.f1_doc_5",
            document_texts[5],
            5,
            true,
        ),
        case(
            "pottery_mixed",
            Layer::Document,
            "pottery 陶器",
            "spec.f1_doc_6",
            document_texts[6],
            6,
            false,
        ),
        case(
            "waterfall_en",
            Layer::Document,
            "waterfall cascade",
            "spec.f1_doc_7",
            document_texts[7],
            7,
            true,
        ),
        case(
            "peacock_zh",
            Layer::Document,
            "孔雀",
            "spec.f1_doc_8",
            document_texts[8],
            8,
            true,
        ),
        case(
            "avalanche_en",
            Layer::Document,
            "avalanche snowslide",
            "spec.f1_doc_9",
            document_texts[9],
            9,
            true,
        ),
        case(
            "mosaic_en",
            Layer::Knowledge,
            "mosaic tessera",
            "fact.f1_0",
            fact_summaries[0],
            10,
            true,
        ),
        case(
            "vineyard_zh",
            Layer::Knowledge,
            "葡萄园",
            "fact.f1_1",
            fact_summaries[1],
            11,
            true,
        ),
        case(
            "dragonfly_en",
            Layer::Knowledge,
            "dragonfly damselfly",
            "fact.f1_2",
            fact_summaries[2],
            12,
            true,
        ),
        case(
            "cathedral_mixed",
            Layer::Knowledge,
            "cathedral 大教堂",
            "fact.f1_3",
            fact_summaries[3],
            13,
            false,
        ),
        case(
            "sundial_en",
            Layer::Knowledge,
            "sundial gnomon",
            "fact.f1_4",
            fact_summaries[4],
            14,
            true,
        ),
        case(
            "coral_zh",
            Layer::Memory,
            "珊瑚",
            memory_ids[0].clone(),
            memory_texts[0],
            15,
            true,
        ),
        case(
            "cinnamon_en",
            Layer::Memory,
            "cinnamon spicebark",
            memory_ids[1].clone(),
            memory_texts[1],
            16,
            true,
        ),
        case(
            "bazaar_mixed",
            Layer::Memory,
            "bazaar 集市",
            memory_ids[2].clone(),
            memory_texts[2],
            17,
            false,
        ),
        case(
            "canyon_en",
            Layer::Memory,
            "canyon gorge",
            memory_ids[3].clone(),
            memory_texts[3],
            18,
            true,
        ),
        case(
            "obsidian_zh",
            Layer::Memory,
            "黑曜石",
            memory_ids[4].clone(),
            memory_texts[4],
            19,
            true,
        ),
    ];
    assert_eq!(cases.len(), 20, "F1 covers exactly 20 queries");

    let mut served = 0usize;
    let mut top1_hits = 0usize;
    let mut top3_hits = 0usize;
    let mut vector_only_total = 0usize;
    let mut vector_only_top3 = 0usize;

    for case in &cases {
        if case.vector_only {
            let query_lower = case.query.to_lowercase();
            let target_lower = case.target_text.to_lowercase();
            let shared_keyword = CONCEPTS[case.topic]
                .1
                .iter()
                .any(|keyword| query_lower.contains(keyword) && target_lower.contains(keyword));
            assert!(
                !shared_keyword,
                "vector-only case {} must not share a concept keyword with its target text",
                case.name
            );
            vector_only_total += 1;
        }

        let query_vector = embedder
            .embed_blocking(&[case.query.to_owned()])
            .expect("loopback query embedding")
            .into_iter()
            .next()
            .expect("one query vector");
        assert_eq!(query_vector, embed_text(case.query));
        assert_eq!(query_vector.len(), DIM);

        let frame = ok(handle
            .assemble_frame(json!({
                "mind_id": mind_id.as_str(),
                "memory": {
                    "space_id": mind_id.as_str(),
                    "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" },
                    "budget": { "max_items": 10 },
                },
                "counterparty_id": "f1_counterparty",
                "scene_ctx": "f1 bilingual retrieval",
                "collection": handle.row().knowledge.collection.as_str(),
                "retrieval": {
                    "text": case.query,
                    "query": {
                        "vector": query_vector,
                        "identity": {
                            "provider_id": identity.provider_id.as_str(),
                            "model_id": identity.model_id.as_str(),
                            "model_version": identity.model_version.as_str(),
                            "dim": identity.dim,
                        },
                    },
                    "k": 10,
                    "per_document_cap": 10,
                },
                "budget": FRAME_BUDGET,
                "min_reserve": 0,
                "now": "2026-12-30T00:00:00Z",
            }))
            .await);
        let readiness = &frame["completeness_flags"]["retrieval_readiness"];
        assert_eq!(
            readiness["lexical"],
            json!("served"),
            "case {} frame lexical readiness",
            case.name
        );
        assert_eq!(
            readiness["vector"],
            json!("served"),
            "case {} frame vector readiness",
            case.name
        );
        served += 1;

        let ranked: Vec<String> = match case.layer {
            Layer::Document => ok(handle.search(case.query, 10).await)
                .into_iter()
                .map(|hit| hit.handle.document.entry_id)
                .collect(),
            Layer::Knowledge => frame
                .get("fact_knowledge")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item["entry_id"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            Layer::Memory => {
                let selection = json!({ "mode": "subject_all" });
                let recall = Recall {
                    subject: SUBJECT,
                    selection: &selection,
                    max_items: 16,
                    max_bytes: None,
                    query: Some(case.query),
                    cursor: None,
                };
                let budget = NonZeroUsize::new(4096).expect("positive recall budget");
                let pack = ok(handle.recall_context(&recall, budget).await);
                pack.records
                    .iter()
                    .map(|record| match record {
                        RetainedRecord::LiveRecord(live) => live.record_id.as_str().to_owned(),
                        RetainedRecord::TombstonedRecord(row) => row.record_id.as_str().to_owned(),
                    })
                    .collect()
            }
        };
        let rank = ranked
            .iter()
            .position(|id| id == &case.target_id)
            .map(|index| index + 1);
        let top1 = rank == Some(1);
        let top3 = matches!(rank, Some(1 | 2 | 3));
        top1_hits += usize::from(top1);
        top3_hits += usize::from(top3);
        if case.vector_only && top3 {
            vector_only_top3 += 1;
        }
        println!(
            "F1_CASE {} layer={:?} query={:?} target={} rank={rank:?} top1={top1} top3={top3}",
            case.name, case.layer, case.query, case.target_id
        );
    }

    let total = cases.len();
    let top1_miss_rate = 100.0 * (total - top1_hits) as f64 / total as f64;
    let top3_miss_rate = 100.0 * (total - top3_hits) as f64 / total as f64;
    println!(
        "F1_SUMMARY queries={total} readiness_served={served} top1_hits={top1_hits} \
         top1_miss_rate={top1_miss_rate:.2}% top3_hits={top3_hits} \
         top3_miss_rate={top3_miss_rate:.2}% vector_only={vector_only_total} \
         vector_only_top3={vector_only_top3} reindex={report:?}"
    );

    assert_eq!(
        served, total,
        "every frame reports the vector channel served"
    );
    assert!(
        top3_miss_rate < 15.0,
        "deterministic pipeline top-3 miss rate {top3_miss_rate:.2}% must stay below 15%"
    );
    assert_eq!(
        vector_only_top3, vector_only_total,
        "vector-only bilingual cases must be retrieved through the hybrid vector channel"
    );
    drop(handle);
    host.close().await;
}
