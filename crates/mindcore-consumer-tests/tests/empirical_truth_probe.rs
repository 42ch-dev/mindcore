//! AC-1.6: 30-case deterministic empirical truth probe over the public `mindcore-runtime` API.
//!
//! The probe exercises six categories of five deterministic cases each: English lexical recall,
//! CJK lexical recall, mixed EN+CJK injected-`Embedder` hybrid recall, paraphrase and cross-language
//! recall, unified 3-layer context assembly under tight budgets, and zero-recurrence after
//! `knowledge_supersede`, `knowledge_revoke` and `delete_record` tombstones.
//!
//! Every host lives in its own `tempfile::TempDir` with an activated tenant and an authenticated
//! Mind handle. The scripted embedder is deterministic and offline: it maps concept keywords to
//! fixed basis axes so vector similarity is reproducible run to run. The retrieval categories
//! compare lexical-only `Mind::search` against the same call with the embedder injected, planting
//! each target and distractor section's vector deterministically under that identity. No network,
//! no timing-based ordering and no shared state across cases.
//!
//! Prerequisite: the harness invokes the system `sqlite3` CLI (on `PATH`) to plant section vectors
//! directly into the authority database because the public facade exposes no section-vector write.

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use mindcore_runtime::ingest::SourceDocument;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    activation, authority_database, journal_dir, CallerId, Capture, CognitiveTaskKind, ContextPack,
    DeliberateOutcome, Deliberation, DomainLens, Embedder, EmbeddingIdentity, Evidence,
    HostServices, KnowledgeEntry, LensOutput, MemoryCandidatesReviewDecision,
    MemoryRecordsDeleteRequest, MemorySubjectsEnsureRequest, Mind, MindProviders, MindStore,
    PolicyDecision, PolicyHook, Principal, ProposalDraft, Reasoner, Recall, RetainedRecord,
    SettlementDraft, SpiError, StructuredReasonRequest, TenantAuthorities, TenantRepos,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const OWNER: &str = "caller_probe";
const TENANT: &str = "acme";
const FRAME_BUDGET: usize = 8192;
/// Headroom added to each runtime-measured full-layer frame size to form a tight budget.
const FRAME_HEADROOM: usize = 128;

fn ok<T>(result: mindcore_runtime::SpokeResult<T>) -> T {
    match result {
        mindcore_runtime::SpokeResult::Ok(value) => value,
        mindcore_runtime::SpokeResult::Reject(reject) => {
            panic!("expected success, got {}: {}", reject.code, reject.message)
        }
    }
}

/// One activated tenant, its authority store, one Mind and a journal root.
///
/// `_dir` is declared last so its drop runs only after every handle onto the authority store has
/// been released.
struct Host {
    store: MindStore,
    repos: Arc<TenantRepos>,
    principal: Principal,
    mind: String,
    journal: PathBuf,
    database: PathBuf,
    _dir: TempDir,
}

async fn host() -> Host {
    let dir = TempDir::new().expect("temporary root");
    let root = dir.path().join("root");
    let authorities = Arc::new(ok(TenantAuthorities::open(root).await));
    let tenant = ok(authorities.for_tenant(TENANT).await);
    let database = authority_database(&tenant);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant(TENANT).await);
    ok(activation::activate(&tenant.connection).await);
    let store = MindStore::from_tenant(&tenant, HostServices::single_threaded());
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Probe".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let principal: Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": {"mindcore": {"tenant": TENANT}},
    }))
    .expect("the host principal");
    let journal = dir.path().join("journal");
    std::fs::create_dir_all(&journal).expect("journal root");
    Host {
        store,
        repos,
        principal,
        mind: created.id.as_str().to_owned(),
        journal,
        database,
        _dir: dir,
    }
}

impl Host {
    /// Closes the shared authority connection and awaits the worker's teardown.
    ///
    /// The worker releases the process owner claim (including the file's inode identity) before
    /// `close` resolves; without awaiting it, the next host's freshly created database could reuse
    /// the deleted file's inode while the old claim is still registered and fail with `AlreadyOpen`.
    /// Callers drop every `Mind` handle before awaiting this.
    async fn close(self) {
        self.store.close().await;
    }
    async fn handle_with(&self, providers: MindProviders) -> Mind {
        ok(
            Mind::open_authenticated(&self.store, self.principal.clone(), &self.mind, &self.repos)
                .await,
        )
        .with_journal_publisher(journal_dir(self.journal.clone()))
        .with_providers(providers)
    }

    async fn lexical(&self) -> Mind {
        self.handle_with(MindProviders::default()).await
    }

    async fn hybrid(&self) -> Mind {
        self.handle_with(MindProviders {
            embedder: Some(Arc::new(ScriptedEmbedder::new())),
            ..MindProviders::default()
        })
        .await
    }
}

/// Cosine similarity between two vectors, the ranking signal of the vector search channel.
fn cosine_similarity(left: &[f32], right: &[f32]) -> f32 {
    let dot: f32 = left.iter().zip(right).map(|(l, r)| l * r).sum();
    let left_norm = left.iter().map(|v| v * v).sum::<f32>().sqrt();
    let right_norm = right.iter().map(|v| v * v).sum::<f32>().sqrt();
    dot / (left_norm * right_norm).max(f32::EPSILON)
}

/// Little-endian IEEE 754 f32 bytes rendered as lowercase hex, the `vectors.embedding` BLOB shape.
fn vector_hex(vector: &[f32]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(vector.len() * 8);
    for value in vector {
        for byte in value.to_le_bytes() {
            hex.push(char::from(DIGITS[usize::from(byte >> 4)]));
            hex.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
        }
    }
    hex
}

/// Plant one projected section's embedding under the scripted identity, the host-side vector row
/// the runtime search reads. The system `sqlite3` CLI writes the authority database because the
/// public facade exposes no section-vector write; it must be installed on `PATH`.
fn store_section_vector(
    host: &Host,
    collection: &str,
    entry_id: &str,
    identity: &EmbeddingIdentity,
    vector: &[f32],
) {
    assert_eq!(vector.len(), identity.dim, "vector matches its identity");
    let hash = ok(mindcore_runtime::identity_hash(
        &identity.provider_id,
        &identity.model_id,
        &identity.model_version,
        identity.dim,
    ));
    let hex = vector_hex(vector);
    let sql = format!(
        "INSERT OR REPLACE INTO vectors \
         (collection, entry_id, section_id, section_fingerprint, identity_hash, provider, model, model_version, dimensions, embedding) \
         SELECT '{collection}', '{entry_id}', section_id, fingerprint, '{hash}', '{}', '{}', '{}', {}, X'{hex}' \
         FROM sections WHERE collection = '{collection}' AND entry_id = '{entry_id}' \
           AND kind NOT IN ('rule', 'rule.waivable', 'procedure') \
         ORDER BY byte_start, section_id LIMIT 1; \
         SELECT changes();",
        identity.provider_id, identity.model_id, identity.model_version, identity.dim
    );
    let output = match std::process::Command::new("sqlite3")
        .args(["-cmd", ".timeout 5000"])
        .arg(&host.database)
        .arg(sql)
        .output()
    {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => panic!(
            "empirical_truth_probe requires the `sqlite3` CLI on PATH to plant section vectors; \
             install sqlite3 and rerun the probe: {error}"
        ),
        Err(error) => panic!("failed to run the `sqlite3` CLI to plant a section vector: {error}"),
    };
    assert!(
        output.status.success(),
        "the section vector insert failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "1",
        "one section vector row was written for {entry_id}"
    );
}

async fn write_probe_document(handle: &Mind, entry_id: &str, text: &str, request_id: &str) {
    let written = ok(handle
        .write_document(
            &SourceDocument {
                entry_id: entry_id.to_owned(),
                bytes: text.to_owned(),
            },
            None,
            request_id,
        )
        .await);
    assert_eq!(written.entry_id, entry_id);
}

async fn search_top(handle: &Mind, query: &str) -> Option<String> {
    ok(handle.search(query, 8).await)
        .into_iter()
        .next()
        .map(|hit| hit.handle.document.entry_id)
}

/// Concept lexicon for the scripted embedder: one basis axis per concept, matched by substring.
const CONCEPTS: &[(&str, &[&str])] = &[
    (
        "gate",
        &[
            "gate",
            "door",
            "entrance",
            "threshold",
            "大门",
            "入口",
            "门",
        ],
    ),
    (
        "birch",
        &[
            "birch", "tree", "forest", "woodland", "白桦", "桦树", "树林",
        ],
    ),
    (
        "snow",
        &[
            "snow", "winter", "frost", "cold", "冰雪", "雪", "冬", "寒冷",
        ],
    ),
    (
        "river",
        &["river", "stream", "water", "河流", "河水", "水流"],
    ),
    (
        "fire",
        &["fire", "flame", "blaze", "burn", "火焰", "燃烧", "火"],
    ),
    (
        "harbor",
        &[
            "harbor", "harbour", "port", "dock", "ship", "港口", "船只", "停泊",
        ],
    ),
    (
        "archive",
        &["archive", "library", "book", "档案", "图书馆", "书籍"],
    ),
    (
        "garden",
        &[
            "garden", "flower", "blossom", "bloom", "花园", "花朵", "盛开", "开花",
        ],
    ),
    ("bridge", &["bridge", "crossing", "桥梁", "过桥", "桥"]),
    (
        "night",
        &[
            "night", "moon", "moonlit", "dark", "darkness", "lunar", "月亮", "夜", "黑暗",
        ],
    ),
    (
        "fox",
        &["fox", "vulpine", "quick", "swift", "狐狸", "敏捷", "迅速"],
    ),
];

/// Deterministic scripted embedder: concept axes with a stable fallback for unmatched text.
struct ScriptedEmbedder {
    identity: EmbeddingIdentity,
}

impl ScriptedEmbedder {
    fn new() -> Self {
        Self {
            identity: EmbeddingIdentity {
                provider_id: "probe".to_owned(),
                model_id: "scripted".to_owned(),
                model_version: "1".to_owned(),
                dim: CONCEPTS.len(),
            },
        }
    }

    fn embed(text: &str) -> Vec<f32> {
        let lower = text.to_lowercase();
        let mut vector = vec![0.0f32; CONCEPTS.len()];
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
                let bits = (hash >> ((axis * 5) % 56)) & 0xf;
                *slot = 0.25 + f32::from(bits as u8) / 32.0;
            }
        }
        vector
    }
}

#[async_trait::async_trait]
impl Embedder for ScriptedEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        Ok(texts
            .iter()
            .map(|text| ScriptedEmbedder::embed(text))
            .collect())
    }
}

/// Deterministic reasoner that settles one deliberation verdict and refuses other tasks.
struct ProbeReasoner;

#[async_trait::async_trait]
impl Reasoner for ProbeReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        match request.task_kind {
            CognitiveTaskKind::Deliberate => Ok(json!({
                "recommendation": { "kind": "promote", "target_kind": "belief" },
                "rationale": "the supplied evidence carries the gate state",
                "evidence_ids": ["ev_probe"],
                "record_ids": [],
                "record": {
                    "kind": "belief",
                    "order": 1,
                    "q": {
                        "value": 0.8,
                        "assertion": "belief_attribution",
                        "method": "two_witness_reports",
                        "calibration": "uncalibrated"
                    },
                    "assessor_role": "holder_self_report",
                    "basis": {
                        "kind": "prior",
                        "description": "the north gate is shut at dusk"
                    }
                }
            })),
            other => Err(SpiError::ReasonerFailed(format!(
                "the probe reasoner does not serve {other:?}"
            ))),
        }
    }
}

struct AutoSettle;

#[async_trait::async_trait]
impl PolicyHook for AutoSettle {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        Ok(PolicyDecision::AutoSettle)
    }
}

struct ProbeLens;

impl DomainLens for ProbeLens {
    fn describe(&self, task_kind: CognitiveTaskKind) -> LensOutput<'_> {
        let salience = match task_kind {
            CognitiveTaskKind::Deliberate => "a claim its evidence carries",
            _ => "the current turn",
        };
        LensOutput {
            persona_and_stance: "a careful reader",
            salience_criteria: salience,
            evidence_bar: "a cited source",
            redlines: &["never invent a source"],
        }
    }

    fn validate_proposal(
        &self,
        draft: &ProposalDraft<'_>,
        admitted: &[&str],
    ) -> Result<(), String> {
        let cited = match draft {
            ProposalDraft::Absorb { cited_ids, .. } => *cited_ids,
            ProposalDraft::Cognition { cited_ids, .. } => *cited_ids,
            ProposalDraft::Consolidate { cited_ids, .. } => *cited_ids,
            _ => &[],
        };
        if cited.iter().any(|id| !admitted.contains(id)) {
            return Err("a cited id is not admitted".to_owned());
        }
        Ok(())
    }
}

async fn ensure_subject(handle: &Mind, space: &str, subject: &str) {
    let request: MemorySubjectsEnsureRequest =
        serde_json::from_value(json!({ "space_id": space, "subject_id": subject }))
            .expect("an ensure-subject request");
    ok(handle.ensure_subject(&request).await);
}

/// Capture one typed-provenance memory and promote it to a live record, returning the record id.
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
    let captured = serde_json::to_value(response).expect("the capture response prints");
    let candidate_id = captured["result"]["candidate_ids"][0]
        .as_str()
        .expect("the capture candidate id");
    let decision: MemoryCandidatesReviewDecision =
        serde_json::from_value(json!({ "action": "promote" })).expect("a promote decision");
    let reviewed = ok(handle
        .review(candidate_id, &decision, &format!("{key}-review"))
        .await);
    let reviewed = serde_json::to_value(reviewed).expect("the review response prints");
    reviewed["result"]["record_ids"][0]
        .as_str()
        .expect("the promoted record id")
        .to_owned()
}

/// BLAKE3-128 rendered as 32 lowercase hex characters, the digest the compiler pins for a span.
fn blake3_128_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex()[..32].to_owned()
}

/// One hard-rule fact anchored to the `source` section of a source-envelope document written by
/// `write_document`. The envelope layout is fixed by the document gate, so a plain single-line
/// source yields a deterministic section span whose digest can be computed offline.
fn rule_fact_entry(
    entry_id: &str,
    collection: &str,
    source_entry_id: &str,
    source_text: &str,
) -> KnowledgeEntry {
    let canonical_path = format!("docs/{source_entry_id}");
    let base64_len = 4 * source_text.len().div_ceil(3);
    let prefix = format!(
        "---\ncanonical_path: {canonical_path}\nsummary: canonical source envelope\nkind: source\n---\n\n\
         # Source document\n\n~~~mindcore-source-envelope v2 encoding=base64 length={}\n",
        source_text.len()
    );
    let span = format!("## source text {{#source kind=text}}\n\n{source_text}");
    let byte_start = prefix.len() + base64_len + "\n~~~\n\n".len();
    let byte_end = byte_start + span.len();
    let span_digest = blake3_128_hex(span.as_bytes());
    serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": "rule",
        "canonical_name": "probe frame hard rule north gate",
        "status": "confirmed",
        "body": { "summary": "keep the north gate closed at dusk" },
        "extensions": {},
        "revision": 1,
        "source_anchor": {
            "schema_version": 1,
            "source_id": canonical_path,
            "extensions": {
                "mindcore": {
                    "document_ref": { "collection": collection, "entry_id": source_entry_id },
                    "version": 1,
                    "section_id": "source",
                    "byte_start": byte_start,
                    "byte_end": byte_end,
                    "span_digest": span_digest,
                }
            },
        },
    }))
    .expect("a valid rule entry")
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
    .expect("a valid fact entry")
}

async fn recall_pack(handle: &Mind, subject: &str, query: &str, max_tokens: usize) -> ContextPack {
    let selection = json!({ "mode": "subject_all" });
    let recall = Recall {
        subject,
        selection: &selection,
        max_items: 16,
        max_bytes: None,
        query: Some(query),
        cursor: None,
    };
    let budget = NonZeroUsize::new(max_tokens).expect("a positive recall budget");
    let pack = ok(handle.recall_context(&recall, budget).await);
    assert!(
        pack.tokens_used <= max_tokens,
        "recall_context used {} tokens over its {max_tokens}-token budget",
        pack.tokens_used
    );
    pack
}

fn frame_fact_entry_ids(frame: &Value) -> Vec<String> {
    frame
        .get("fact_knowledge")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item["entry_id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn frame_record_ids(frame: &Value) -> Vec<String> {
    frame
        .get("m2")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|item| item["source"] == "memory")
                .filter_map(|item| item["record_id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn record_ids(pack: &ContextPack) -> Vec<String> {
    pack.records
        .iter()
        .map(|record| match record {
            RetainedRecord::LiveRecord(live) => live.record_id.as_str().to_owned(),
            RetainedRecord::TombstonedRecord(row) => row.record_id.as_str().to_owned(),
        })
        .collect()
}

fn knowledge_ids(pack: &ContextPack) -> Vec<String> {
    pack.knowledge
        .iter()
        .map(|entry| entry.entry_id.clone())
        .collect()
}

async fn assemble_frame(
    handle: &Mind,
    subject: &str,
    max_items: u64,
    budget: usize,
    scene_ctx: &str,
    retrieval_text: &str,
) -> Value {
    let mind_id = handle.row().id.as_str();
    let collection = handle.row().knowledge.collection.as_str();
    ok(handle
        .assemble_frame(json!({
            "mind_id": mind_id,
            "memory": {
                "space_id": mind_id,
                "subject_id": subject,
                "selection": { "mode": "subject_all" },
                "budget": { "max_items": max_items },
            },
            "counterparty_id": "counterparty_probe",
            "scene_ctx": scene_ctx,
            "collection": collection,
            "retrieval": {
                "text": retrieval_text,
                "k": 8,
                "per_document_cap": 8,
            },
            "budget": budget,
            "min_reserve": 0,
            "now": "2026-12-27T00:00:00Z",
        }))
        .await)
}

/// Assert the frame honored its byte-tokenizer budget and return `(emitted, remaining)`.
///
/// The frame tool pins the canonical tokenizer to `str::len`, so every meter figure is a UTF-8
/// byte count. The assembly charges `cognition` and `fact_knowledge` against `m2_remain` by their
/// serialized byte length without separate meter fields; adding those lengths to the meter is
/// therefore exact consumption, not a conservative proxy, and the meter partition is checked
/// against the request budget.
fn frame_budget(frame: &Value, budget: usize) -> (usize, usize) {
    let flags = &frame["completeness_flags"];
    assert_eq!(
        flags["rule_overflow"],
        json!(false),
        "hard rules overflowed"
    );
    assert_eq!(flags["overflow_halt"], json!(false), "the frame halted");
    let meter = &flags["token_meter"];
    let total = meter["total"].as_u64().expect("token_meter.total") as usize;
    assert_eq!(
        total, budget,
        "token_meter.total reports the request budget"
    );
    let min_reserve = meter["min_reserve"].as_u64().unwrap_or(0) as usize;
    let m0 = meter["m0"].as_u64().expect("token_meter.m0") as usize;
    let m1_hard = meter["m1_hard"].as_u64().expect("token_meter.m1_hard") as usize;
    let m1_proc = meter["m1_proc"].as_u64().expect("token_meter.m1_proc") as usize;
    let m2 = meter["m2"].as_u64().expect("token_meter.m2") as usize;
    let m_delta = meter["m_delta"].as_u64().expect("token_meter.m_delta") as usize;
    let m2_remain = meter["m2_remain"].as_u64().expect("token_meter.m2_remain") as usize;
    let available = total.saturating_sub(min_reserve);
    assert_eq!(
        m0 + m1_hard + m1_proc + m_delta + m2_remain,
        available,
        "the meter partitions the available budget before soft items"
    );
    let cognition = frame
        .get("cognition")
        .filter(|value| !value.is_null())
        .map(|value| {
            serde_json::to_string(value)
                .expect("cognition prints")
                .len()
        })
        .unwrap_or(0);
    let facts: usize = frame
        .get("fact_knowledge")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| serde_json::to_string(item).expect("fact item prints").len())
                .sum()
        })
        .unwrap_or(0);
    let soft = m2 + cognition + facts;
    assert!(
        soft <= m2_remain,
        "soft slots used {soft} bytes of the {m2_remain}-byte allowance"
    );
    let emitted = m0 + m1_hard + m1_proc + m_delta + soft;
    let remaining = available - emitted;
    (emitted, remaining)
}

struct RetrievalCase {
    name: &'static str,
    query: &'static str,
    target_text: &'static str,
    distractor_text: &'static str,
}

struct CategoryMetrics {
    total: usize,
    lexical_hits: usize,
    hybrid_hits: usize,
}

fn retrieval_cases_en() -> Vec<RetrievalCase> {
    vec![
        RetrievalCase {
            name: "en_0",
            query: "birch bark under snow",
            target_text: "silver birch bark lies under winter snow",
            distractor_text: "the harbor ship waits at dawn",
        },
        RetrievalCase {
            name: "en_1",
            query: "north gate shut at dusk",
            target_text: "the north gate is shut at dusk",
            distractor_text: "river stream flows gently",
        },
        RetrievalCase {
            name: "en_2",
            query: "harbor ship dock",
            target_text: "the harbor ship dock opens early",
            distractor_text: "white birch trees",
        },
        RetrievalCase {
            name: "en_3",
            query: "library archive book",
            target_text: "archive library keeps every book",
            distractor_text: "fire flame burns bright",
        },
        RetrievalCase {
            name: "en_4",
            query: "garden flower blossom",
            target_text: "garden flower blossom in spring",
            distractor_text: "snow frost covers the bridge",
        },
    ]
}

fn retrieval_cases_cjk() -> Vec<RetrievalCase> {
    vec![
        RetrievalCase {
            name: "cjk_0",
            query: "白桦树皮",
            target_text: "白桦树皮覆盖着厚雪",
            distractor_text: "港口船只停泊在清晨",
        },
        RetrievalCase {
            name: "cjk_1",
            query: "北门关闭",
            target_text: "北门关闭直到黎明",
            distractor_text: "河流水流穿过石桥",
        },
        RetrievalCase {
            name: "cjk_2",
            query: "港口船只",
            target_text: "港口船只清晨启航",
            distractor_text: "图书馆里收藏书籍",
        },
        RetrievalCase {
            name: "cjk_3",
            query: "图书馆档案",
            target_text: "图书馆档案整齐保存",
            distractor_text: "花园花朵正在盛开",
        },
        RetrievalCase {
            name: "cjk_4",
            query: "花园花朵",
            target_text: "花园花朵盛开在春天",
            distractor_text: "大雪覆盖山林",
        },
    ]
}

fn retrieval_cases_mixed() -> Vec<RetrievalCase> {
    vec![
        RetrievalCase {
            name: "mixed_0",
            query: "winter snow valley",
            target_text: "winter snow fills the valley",
            distractor_text: "港口船只停泊",
        },
        RetrievalCase {
            name: "mixed_1",
            query: "火焰燃烧",
            target_text: "火焰燃烧在炉中",
            distractor_text: "harbor ship dock",
        },
        RetrievalCase {
            name: "mixed_2",
            query: "harbor ship",
            target_text: "港口船只停泊",
            distractor_text: "garden flower bloom",
        },
        RetrievalCase {
            name: "mixed_3",
            query: "archive library",
            target_text: "图书馆档案",
            distractor_text: "river stream water",
        },
        RetrievalCase {
            name: "mixed_4",
            query: "river bridge 河流",
            target_text: "river bridge across 河流上的桥",
            distractor_text: "night moon dark",
        },
    ]
}

fn retrieval_cases_paraphrase() -> Vec<RetrievalCase> {
    vec![
        RetrievalCase {
            name: "paraphrase_0",
            query: "swift vulpine",
            target_text: "quick brown fox",
            distractor_text: "quiet harbor morning",
        },
        RetrievalCase {
            name: "paraphrase_1",
            query: "river crossing",
            target_text: "河流上的桥",
            distractor_text: "garden flower bloom",
        },
        RetrievalCase {
            name: "paraphrase_2",
            query: "港口船只",
            target_text: "harbor ship dock",
            distractor_text: "night moon dark",
        },
        RetrievalCase {
            name: "paraphrase_3",
            query: "lunar darkness",
            target_text: "moonlit night",
            distractor_text: "bridge over river",
        },
        RetrievalCase {
            name: "paraphrase_4",
            query: "花园里开花",
            target_text: "花朵盛开",
            distractor_text: "桥梁横跨河水",
        },
    ]
}

async fn run_retrieval_category(
    cases: &[RetrievalCase],
    category: &'static str,
) -> CategoryMetrics {
    let mut lexical_hits = 0usize;
    let mut hybrid_hits = 0usize;

    for case in cases {
        let host = host().await;
        let lexical = host.lexical().await;
        let hybrid = host.hybrid().await;
        let collection = lexical.row().knowledge.collection.clone();
        let target_entry = format!("spec.{}_target", case.name);
        let distractor_entry = format!("spec.{}_distractor", case.name);
        write_probe_document(
            &lexical,
            &target_entry,
            case.target_text,
            &format!("probe-{}-target", case.name),
        )
        .await;
        write_probe_document(
            &lexical,
            &distractor_entry,
            case.distractor_text,
            &format!("probe-{}-distractor", case.name),
        )
        .await;
        // Project both documents, then plant both sections' vectors under the scripted identity so
        // the vector channel genuinely ranks two candidates by cosine similarity.
        ok(lexical.search("projection-warmup-absent", 1).await);
        let identity = ScriptedEmbedder::new().identity;
        let target_vector = ScriptedEmbedder::embed(case.target_text);
        let distractor_vector = ScriptedEmbedder::embed(case.distractor_text);
        store_section_vector(&host, &collection, &target_entry, &identity, &target_vector);
        store_section_vector(
            &host,
            &collection,
            &distractor_entry,
            &identity,
            &distractor_vector,
        );
        let query_vector = ScriptedEmbedder::embed(case.query);
        let target_similarity = cosine_similarity(&query_vector, &target_vector);
        let distractor_similarity = cosine_similarity(&query_vector, &distractor_vector);
        assert!(
            target_similarity > distractor_similarity,
            "case {} query must rank the target vector above the planted distractor vector",
            case.name
        );

        let lexical_top = search_top(&lexical, case.query).await;
        let hybrid_top = search_top(&hybrid, case.query).await;
        let lexical_hit = lexical_top.as_deref() == Some(target_entry.as_str());
        let hybrid_hit = hybrid_top.as_deref() == Some(target_entry.as_str());
        lexical_hits += usize::from(lexical_hit);
        hybrid_hits += usize::from(hybrid_hit);
        println!(
            "CASE {category}/{name} lexical_hit={lexical_hit} hybrid_hit={hybrid_hit} \
             lexical_top={lexical_top:?} hybrid_top={hybrid_top:?}",
            name = case.name
        );
        drop(hybrid);
        drop(lexical);
        host.close().await;
    }

    let total = cases.len();
    let lexical_miss = rate(total - lexical_hits, total);
    let hybrid_miss = rate(total - hybrid_hits, total);
    println!(
        "CATEGORY {category} engine=mind_search cases={total} lexical_hits={lexical_hits} \
         lexical_miss_rate={lexical_miss:.2}% hybrid_hits={hybrid_hits} \
         hybrid_miss_rate={hybrid_miss:.2}%"
    );
    CategoryMetrics {
        total,
        lexical_hits,
        hybrid_hits,
    }
}

fn rate(misses: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        100.0 * misses as f64 / total as f64
    }
}

struct FrameCase {
    name: &'static str,
    max_items: u64,
    scene_ctx: &'static str,
    retrieval_text: &'static str,
}

async fn run_unified_assembly_category() -> usize {
    let host = host().await;
    let handle = host
        .handle_with(MindProviders {
            embedder: None,
            reasoner: Some(Arc::new(ProbeReasoner)),
            policy_hook: Some(Arc::new(AutoSettle)),
            lens: Some(Arc::new(ProbeLens)),
            ..MindProviders::default()
        })
        .await;
    let collection = handle.row().knowledge.collection.clone();
    let subject = "subj_probe_frame";
    ensure_subject(&handle, &host.mind, subject).await;

    // Visible searchable source document projected through the public document gate.
    let source_text =
        "North gate rule: keep the gate closed at dusk. visible frame knowledge about the birch gate";
    let written = ok(handle
        .write_document(
            &SourceDocument {
                entry_id: "spec.frame".to_owned(),
                bytes: source_text.to_owned(),
            },
            None,
            "probe-frame-doc",
        )
        .await);
    assert_eq!(written.entry_id, "spec.frame");

    // Hard-rule fact anchored to the written document's projected source section.
    ok(handle
        .knowledge_put(
            rule_fact_entry("ke_frame_rule", &collection, "spec.frame", source_text),
            None,
            "probe-frame-rule",
        )
        .await);

    // Fact knowledge entry, admitted to the frame's `fact_knowledge` slot.
    ok(handle
        .knowledge_put(
            fact_entry(
                "ke_frame_fact",
                "probe frame fact north gate",
                "the north gate stays closed through winter",
            ),
            None,
            "probe-frame-fact",
        )
        .await);

    // Anchored memory records promoted from captures.
    capture_and_promote(
        &handle,
        subject,
        "probe-memory-0",
        "visible frame memory north gate",
    )
    .await;
    capture_and_promote(
        &handle,
        subject,
        "probe-memory-1",
        "visible frame memory birch snow",
    )
    .await;
    capture_and_promote(
        &handle,
        subject,
        "probe-memory-2",
        "visible frame memory harbor dock",
    )
    .await;

    // One settled deliberation writes cognition onto the Mind's carrier.
    let target = serde_json::from_value(json!({
        "carrier": {
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": handle.carrier_entry_id(),
        },
        "target_id": "prop_probe",
        "kind": "proposition",
    }))
    .expect("a cognition target");
    let evidence = [Evidence {
        id: "ev_probe",
        text: "the north gate is closed at dusk",
    }];
    let outcome = ok(handle
        .deliberate(&Deliberation {
            target: &target,
            evidence: &evidence,
            timeout: Duration::from_secs(5),
            idempotency_key: None,
        })
        .await);
    assert!(
        matches!(outcome, DeliberateOutcome::Settled { .. }),
        "the probe reasoner settles the verdict: {outcome:?}"
    );

    let cases = [
        FrameCase {
            name: "frame_0",
            max_items: 1,
            scene_ctx: "scene",
            retrieval_text: "visible frame",
        },
        FrameCase {
            name: "frame_1",
            max_items: 2,
            scene_ctx: "scene north gate",
            retrieval_text: "visible frame",
        },
        FrameCase {
            name: "frame_2",
            max_items: 3,
            scene_ctx: "scene north gate dusk",
            retrieval_text: "visible frame",
        },
        FrameCase {
            name: "frame_3",
            max_items: 5,
            scene_ctx: "scene north gate dusk patrol",
            retrieval_text: "visible frame",
        },
        FrameCase {
            name: "frame_4",
            max_items: 10,
            scene_ctx: "scene north gate dusk patrol log",
            retrieval_text: "visible frame",
        },
    ];

    let mut passed = 0usize;
    for case in &cases {
        // Measure the full-layer size first, then derive a tight budget from it plus a small
        // headroom so every layer must still fit while the remaining allowance stays small.
        let full_frame = assemble_frame(
            &handle,
            subject,
            case.max_items,
            FRAME_BUDGET,
            case.scene_ctx,
            case.retrieval_text,
        )
        .await;
        let (measured, _) = frame_budget(&full_frame, FRAME_BUDGET);
        let budget = measured + FRAME_HEADROOM;
        let frame = assemble_frame(
            &handle,
            subject,
            case.max_items,
            budget,
            case.scene_ctx,
            case.retrieval_text,
        )
        .await;
        let (emitted, remaining) = frame_budget(&frame, budget);
        assert!(
            emitted <= budget,
            "frame case {} emitted {emitted} bytes over its budget {budget}",
            case.name
        );
        assert!(
            remaining <= FRAME_HEADROOM,
            "frame case {} budget {budget} is not tight (remaining {remaining}, headroom {FRAME_HEADROOM})",
            case.name
        );
        let m1 = frame["m1"].as_array().expect("m1 array");
        let hard_rule = m1.iter().any(|rule| {
            rule["kind"] == "rule"
                && rule["entry_id"] == "ke_frame_rule"
                && rule["body"].to_string().contains("north gate")
        });
        let cognition = &frame["cognition"];
        let cognition_present = cognition.is_object()
            && cognition["holder_entry_id"].as_str() == Some(handle.carrier_entry_id())
            && cognition["mind_state_id"].as_str() == Some(host.mind.as_str());
        let facts = frame["fact_knowledge"].as_array().expect("fact_knowledge");
        let fact_present = facts
            .iter()
            .any(|item| item["source"] == "knowledge" && item["entry_id"] == "ke_frame_fact");
        let m2 = frame["m2"].as_array().expect("m2 array");
        let memory_present = m2.iter().any(|item| item["source"] == "memory");
        let retrieved_knowledge = m2
            .iter()
            .any(|item| item["source"] == "knowledge" && item["entry_id"] == "spec.frame");
        let case_ok = hard_rule && cognition_present && fact_present && memory_present;
        assert!(
            case_ok,
            "frame case {} must carry hard rules, cognition, fact knowledge and memory",
            case.name
        );
        assert!(
            retrieved_knowledge,
            "frame case {} should retrieve the projected note section",
            case.name
        );
        passed += 1;
        println!(
            "FRAME_CASE {name} measured={measured} headroom={FRAME_HEADROOM} budget={budget} \
             emitted={emitted} remaining={remaining} hard_rule={hard_rule} \
             cognition={cognition_present} fact_knowledge={fact_present} memory={memory_present} \
             retrieved_note={retrieved_knowledge}",
            name = case.name
        );
    }
    println!(
        "CATEGORY unified_assembly cases={} passed={passed} layers_present={passed}/{} \
         budget_respected={passed}/{}",
        cases.len(),
        cases.len(),
        cases.len()
    );
    drop(handle);
    host.close().await;
    passed
}

async fn zero_frame(handle: &Mind, subject: &str) -> Value {
    assemble_frame(handle, subject, 10, FRAME_BUDGET, "scene", "visible frame").await
}

async fn run_zero_recurrence_category() -> (usize, usize, usize, usize) {
    let host = host().await;
    let lexical = host.lexical().await;
    let hybrid = host.hybrid().await;
    let subject = "subj_probe_zero";
    ensure_subject(&lexical, &host.mind, subject).await;

    let mut baseline_present = 0usize;
    let mut lexical_occurrences = 0usize;
    let mut hybrid_occurrences = 0usize;
    let mut cases = 0usize;

    // Case 1: knowledge_supersede hides the superseded entry from both baselines and frames.
    {
        ok(lexical
            .knowledge_put(
                fact_entry(
                    "ke_zero_old",
                    "zephyr old entry",
                    "zephyroldtoken legacy fact",
                ),
                None,
                "zero-old-put",
            )
            .await);
        ok(lexical
            .knowledge_put(
                fact_entry(
                    "ke_zero_new",
                    "zephyr new entry",
                    "zephyrnewtoken fresh fact",
                ),
                None,
                "zero-new-put",
            )
            .await);
        let before_lexical = recall_pack(&lexical, subject, "zephyroldtoken", FRAME_BUDGET).await;
        let before_hybrid = recall_pack(&hybrid, subject, "zephyroldtoken", FRAME_BUDGET).await;
        let before_lexical_frame = zero_frame(&lexical, subject).await;
        let before_hybrid_frame = zero_frame(&hybrid, subject).await;
        frame_budget(&before_lexical_frame, FRAME_BUDGET);
        frame_budget(&before_hybrid_frame, FRAME_BUDGET);
        let before = usize::from(
            knowledge_ids(&before_lexical)
                .iter()
                .any(|id| id == "ke_zero_old"),
        ) + usize::from(
            knowledge_ids(&before_hybrid)
                .iter()
                .any(|id| id == "ke_zero_old"),
        ) + usize::from(
            frame_fact_entry_ids(&before_lexical_frame)
                .iter()
                .any(|id| id == "ke_zero_old"),
        ) + usize::from(
            frame_fact_entry_ids(&before_hybrid_frame)
                .iter()
                .any(|id| id == "ke_zero_old"),
        );
        if before > 0 {
            baseline_present += 1;
        }
        ok(lexical
            .knowledge_supersede("ke_zero_old", 1, "ke_zero_new", "zero-supersede")
            .await);
        let after_lexical = recall_pack(&lexical, subject, "zephyroldtoken", FRAME_BUDGET).await;
        let after_hybrid = recall_pack(&hybrid, subject, "zephyroldtoken", FRAME_BUDGET).await;
        let after_lexical_frame = zero_frame(&lexical, subject).await;
        let after_hybrid_frame = zero_frame(&hybrid, subject).await;
        frame_budget(&after_lexical_frame, FRAME_BUDGET);
        frame_budget(&after_hybrid_frame, FRAME_BUDGET);
        let lex_occ = usize::from(
            knowledge_ids(&after_lexical)
                .iter()
                .any(|id| id == "ke_zero_old"),
        ) + usize::from(
            frame_fact_entry_ids(&after_lexical_frame)
                .iter()
                .any(|id| id == "ke_zero_old"),
        );
        let hyb_occ = usize::from(
            knowledge_ids(&after_hybrid)
                .iter()
                .any(|id| id == "ke_zero_old"),
        ) + usize::from(
            frame_fact_entry_ids(&after_hybrid_frame)
                .iter()
                .any(|id| id == "ke_zero_old"),
        );
        assert!(
            knowledge_ids(&after_lexical)
                .iter()
                .any(|id| id == "ke_zero_new"),
            "the superseding entry stays live"
        );
        assert_eq!(
            frame_fact_entry_ids(&after_lexical_frame)
                .iter()
                .filter(|id| id.as_str() == "ke_zero_old")
                .count(),
            0,
            "the superseded fact left the lexical frame"
        );
        assert_eq!(
            frame_fact_entry_ids(&after_hybrid_frame)
                .iter()
                .filter(|id| id.as_str() == "ke_zero_old")
                .count(),
            0,
            "the superseded fact left the hybrid frame"
        );
        lexical_occurrences += lex_occ;
        hybrid_occurrences += hyb_occ;
        cases += 1;
        println!(
            "ZERO_CASE supersede retired=ke_zero_old before_present={} lexical_occurrences={lex_occ} \
             hybrid_occurrences={hyb_occ}",
            before > 0
        );
    }

    // Case 2: knowledge_revoke hides the withdrawn entry from both baselines and frames.
    {
        ok(lexical
            .knowledge_put(
                fact_entry(
                    "ke_zero_revoked",
                    "quasar revoked entry",
                    "quasarrevokedtoken withdrawn fact",
                ),
                None,
                "zero-revoked-put",
            )
            .await);
        let before_lexical =
            recall_pack(&lexical, subject, "quasarrevokedtoken", FRAME_BUDGET).await;
        let before_hybrid = recall_pack(&hybrid, subject, "quasarrevokedtoken", FRAME_BUDGET).await;
        let before_lexical_frame = zero_frame(&lexical, subject).await;
        let before_hybrid_frame = zero_frame(&hybrid, subject).await;
        frame_budget(&before_lexical_frame, FRAME_BUDGET);
        frame_budget(&before_hybrid_frame, FRAME_BUDGET);
        let before_present = knowledge_ids(&before_lexical)
            .iter()
            .any(|id| id == "ke_zero_revoked")
            || knowledge_ids(&before_hybrid)
                .iter()
                .any(|id| id == "ke_zero_revoked")
            || frame_fact_entry_ids(&before_lexical_frame)
                .iter()
                .any(|id| id == "ke_zero_revoked")
            || frame_fact_entry_ids(&before_hybrid_frame)
                .iter()
                .any(|id| id == "ke_zero_revoked");
        if before_present {
            baseline_present += 1;
        }
        ok(lexical
            .knowledge_revoke("ke_zero_revoked", Some(1), "zero-revoke")
            .await);
        let after_lexical =
            recall_pack(&lexical, subject, "quasarrevokedtoken", FRAME_BUDGET).await;
        let after_hybrid = recall_pack(&hybrid, subject, "quasarrevokedtoken", FRAME_BUDGET).await;
        let after_lexical_frame = zero_frame(&lexical, subject).await;
        let after_hybrid_frame = zero_frame(&hybrid, subject).await;
        frame_budget(&after_lexical_frame, FRAME_BUDGET);
        frame_budget(&after_hybrid_frame, FRAME_BUDGET);
        let lex_occ = usize::from(
            knowledge_ids(&after_lexical)
                .iter()
                .any(|id| id == "ke_zero_revoked"),
        ) + usize::from(
            frame_fact_entry_ids(&after_lexical_frame)
                .iter()
                .any(|id| id == "ke_zero_revoked"),
        );
        let hyb_occ = usize::from(
            knowledge_ids(&after_hybrid)
                .iter()
                .any(|id| id == "ke_zero_revoked"),
        ) + usize::from(
            frame_fact_entry_ids(&after_hybrid_frame)
                .iter()
                .any(|id| id == "ke_zero_revoked"),
        );
        assert_eq!(
            frame_fact_entry_ids(&after_lexical_frame)
                .iter()
                .filter(|id| id.as_str() == "ke_zero_revoked")
                .count(),
            0,
            "the revoked fact left the lexical frame"
        );
        assert_eq!(
            frame_fact_entry_ids(&after_hybrid_frame)
                .iter()
                .filter(|id| id.as_str() == "ke_zero_revoked")
                .count(),
            0,
            "the revoked fact left the hybrid frame"
        );
        lexical_occurrences += lex_occ;
        hybrid_occurrences += hyb_occ;
        cases += 1;
        println!(
            "ZERO_CASE revoke retired=ke_zero_revoked before_present={before_present} \
             lexical_occurrences={lex_occ} hybrid_occurrences={hyb_occ}"
        );
    }

    // Case 3: delete_record tombstones an anchored memory record.
    {
        let record_id = capture_and_promote(
            &lexical,
            subject,
            "probe-zero-delete",
            "zephyrdeletedmemory gate entry",
        )
        .await;
        let before_lexical =
            recall_pack(&lexical, subject, "zephyrdeletedmemory", FRAME_BUDGET).await;
        let before_hybrid =
            recall_pack(&hybrid, subject, "zephyrdeletedmemory", FRAME_BUDGET).await;
        let before_lexical_frame = zero_frame(&lexical, subject).await;
        let before_hybrid_frame = zero_frame(&hybrid, subject).await;
        frame_budget(&before_lexical_frame, FRAME_BUDGET);
        frame_budget(&before_hybrid_frame, FRAME_BUDGET);
        let before = record_ids(&before_lexical)
            .iter()
            .any(|id| id == &record_id)
            || record_ids(&before_hybrid).iter().any(|id| id == &record_id)
            || frame_record_ids(&before_lexical_frame)
                .iter()
                .any(|id| id == &record_id)
            || frame_record_ids(&before_hybrid_frame)
                .iter()
                .any(|id| id == &record_id);
        if before {
            baseline_present += 1;
        }
        let delete: MemoryRecordsDeleteRequest = serde_json::from_value(json!({
            "space_id": host.mind,
            "record_id": record_id,
            "expected_revision": 1,
            "idempotency_key": "zero-delete",
        }))
        .expect("a record deletion request");
        ok(lexical.delete_record(&delete).await);
        let after_lexical =
            recall_pack(&lexical, subject, "zephyrdeletedmemory", FRAME_BUDGET).await;
        let after_hybrid = recall_pack(&hybrid, subject, "zephyrdeletedmemory", FRAME_BUDGET).await;
        let after_lexical_frame = zero_frame(&lexical, subject).await;
        let after_hybrid_frame = zero_frame(&hybrid, subject).await;
        frame_budget(&after_lexical_frame, FRAME_BUDGET);
        frame_budget(&after_hybrid_frame, FRAME_BUDGET);
        let lex_occ = usize::from(record_ids(&after_lexical).iter().any(|id| id == &record_id))
            + usize::from(
                frame_record_ids(&after_lexical_frame)
                    .iter()
                    .any(|id| id == &record_id),
            );
        let hyb_occ = usize::from(record_ids(&after_hybrid).iter().any(|id| id == &record_id))
            + usize::from(
                frame_record_ids(&after_hybrid_frame)
                    .iter()
                    .any(|id| id == &record_id),
            );
        assert_eq!(
            frame_record_ids(&after_lexical_frame)
                .iter()
                .filter(|id| *id == &record_id)
                .count(),
            0,
            "the tombstoned record left the lexical frame"
        );
        assert_eq!(
            frame_record_ids(&after_hybrid_frame)
                .iter()
                .filter(|id| *id == &record_id)
                .count(),
            0,
            "the tombstoned record left the hybrid frame"
        );
        lexical_occurrences += lex_occ;
        hybrid_occurrences += hyb_occ;
        cases += 1;
        println!(
            "ZERO_CASE delete_record retired={record_id} before_present={before} \
             lexical_occurrences={lex_occ} hybrid_occurrences={hyb_occ}"
        );
    }

    // Case 4: a two-hop supersede chain leaves only the final successor visible.
    {
        for (id, name, summary) in [
            (
                "ke_chain_1",
                "nebula chain one",
                "nebulachainone first fact",
            ),
            (
                "ke_chain_2",
                "nebula chain two",
                "nebulachaintwo second fact",
            ),
            (
                "ke_chain_3",
                "nebula chain three",
                "nebulachainthree third fact",
            ),
        ] {
            ok(lexical
                .knowledge_put(
                    fact_entry(id, name, summary),
                    None,
                    &format!("zero-{id}-put"),
                )
                .await);
        }
        let before_lexical = recall_pack(&lexical, subject, "nebulachainone", FRAME_BUDGET).await;
        let before_hybrid = recall_pack(&hybrid, subject, "nebulachainone", FRAME_BUDGET).await;
        let before_lexical_frame = zero_frame(&lexical, subject).await;
        let before_hybrid_frame = zero_frame(&hybrid, subject).await;
        frame_budget(&before_lexical_frame, FRAME_BUDGET);
        frame_budget(&before_hybrid_frame, FRAME_BUDGET);
        let before_present = ["ke_chain_1", "ke_chain_2"].iter().all(|want| {
            knowledge_ids(&before_lexical).iter().any(|id| id == *want)
                || knowledge_ids(&before_hybrid).iter().any(|id| id == *want)
                || frame_fact_entry_ids(&before_lexical_frame)
                    .iter()
                    .any(|id| id == *want)
                || frame_fact_entry_ids(&before_hybrid_frame)
                    .iter()
                    .any(|id| id == *want)
        });
        if before_present {
            baseline_present += 1;
        }
        ok(lexical
            .knowledge_supersede("ke_chain_1", 1, "ke_chain_2", "zero-chain-1")
            .await);
        ok(lexical
            .knowledge_supersede("ke_chain_2", 1, "ke_chain_3", "zero-chain-2")
            .await);
        let after_lexical = recall_pack(&lexical, subject, "nebulachain", FRAME_BUDGET).await;
        let after_hybrid = recall_pack(&hybrid, subject, "nebulachain", FRAME_BUDGET).await;
        let after_lexical_frame = zero_frame(&lexical, subject).await;
        let after_hybrid_frame = zero_frame(&hybrid, subject).await;
        frame_budget(&after_lexical_frame, FRAME_BUDGET);
        frame_budget(&after_hybrid_frame, FRAME_BUDGET);
        let retired = |ids: &[String]| -> usize {
            ids.iter()
                .filter(|id| id.as_str() == "ke_chain_1" || id.as_str() == "ke_chain_2")
                .count()
        };
        let lex_occ = retired(&knowledge_ids(&after_lexical))
            + retired(&frame_fact_entry_ids(&after_lexical_frame));
        let hyb_occ = retired(&knowledge_ids(&after_hybrid))
            + retired(&frame_fact_entry_ids(&after_hybrid_frame));
        assert_eq!(
            retired(&frame_fact_entry_ids(&after_lexical_frame)),
            0,
            "both superseded chain links left the lexical frame"
        );
        assert_eq!(
            retired(&frame_fact_entry_ids(&after_hybrid_frame)),
            0,
            "both superseded chain links left the hybrid frame"
        );
        assert!(
            knowledge_ids(&after_lexical)
                .iter()
                .any(|id| id == "ke_chain_3"),
            "the final successor stays live"
        );
        lexical_occurrences += lex_occ;
        hybrid_occurrences += hyb_occ;
        cases += 1;
        println!(
            "ZERO_CASE supersede_chain retired=ke_chain_1,ke_chain_2 before_present={before_present} \
             lexical_occurrences={lex_occ} hybrid_occurrences={hyb_occ}"
        );
    }

    // Case 5: a tombstoned record stays hidden under the injected-embedder baseline too.
    {
        let record_id = capture_and_promote(
            &lexical,
            subject,
            "probe-zero-hybrid",
            "quasarhiddenmemory harbor record",
        )
        .await;
        let before_lexical =
            recall_pack(&lexical, subject, "quasarhiddenmemory harbor", FRAME_BUDGET).await;
        let before_hybrid =
            recall_pack(&hybrid, subject, "quasarhiddenmemory harbor", FRAME_BUDGET).await;
        let before_lexical_frame = zero_frame(&lexical, subject).await;
        let before_hybrid_frame = zero_frame(&hybrid, subject).await;
        frame_budget(&before_lexical_frame, FRAME_BUDGET);
        frame_budget(&before_hybrid_frame, FRAME_BUDGET);
        let before = record_ids(&before_hybrid)
            .first()
            .is_some_and(|id| id == &record_id)
            || record_ids(&before_lexical)
                .iter()
                .any(|id| id == &record_id)
            || frame_record_ids(&before_lexical_frame)
                .iter()
                .any(|id| id == &record_id)
            || frame_record_ids(&before_hybrid_frame)
                .iter()
                .any(|id| id == &record_id);
        if before {
            baseline_present += 1;
        }
        let delete: MemoryRecordsDeleteRequest = serde_json::from_value(json!({
            "space_id": host.mind,
            "record_id": record_id,
            "expected_revision": 1,
            "idempotency_key": "zero-hybrid-delete",
        }))
        .expect("a record deletion request");
        ok(lexical.delete_record(&delete).await);
        let after_lexical =
            recall_pack(&lexical, subject, "quasarhiddenmemory harbor", FRAME_BUDGET).await;
        let after_hybrid =
            recall_pack(&hybrid, subject, "quasarhiddenmemory harbor", FRAME_BUDGET).await;
        let after_lexical_frame = zero_frame(&lexical, subject).await;
        let after_hybrid_frame = zero_frame(&hybrid, subject).await;
        frame_budget(&after_lexical_frame, FRAME_BUDGET);
        frame_budget(&after_hybrid_frame, FRAME_BUDGET);
        let lex_occ = usize::from(record_ids(&after_lexical).iter().any(|id| id == &record_id))
            + usize::from(
                frame_record_ids(&after_lexical_frame)
                    .iter()
                    .any(|id| id == &record_id),
            );
        let hyb_occ = usize::from(record_ids(&after_hybrid).iter().any(|id| id == &record_id))
            + usize::from(
                frame_record_ids(&after_hybrid_frame)
                    .iter()
                    .any(|id| id == &record_id),
            );
        assert_eq!(
            frame_record_ids(&after_lexical_frame)
                .iter()
                .filter(|id| *id == &record_id)
                .count(),
            0,
            "the hybrid tombstone left the lexical frame"
        );
        assert_eq!(
            frame_record_ids(&after_hybrid_frame)
                .iter()
                .filter(|id| *id == &record_id)
                .count(),
            0,
            "the hybrid tombstone left the hybrid frame"
        );
        lexical_occurrences += lex_occ;
        hybrid_occurrences += hyb_occ;
        cases += 1;
        println!(
            "ZERO_CASE hybrid_delete_record retired={record_id} before_present={before} \
             lexical_occurrences={lex_occ} hybrid_occurrences={hyb_occ}"
        );
    }

    let zero_clean = usize::from(lexical_occurrences == 0 && hybrid_occurrences == 0) * cases;
    let recurrence_rate = if lexical_occurrences + hybrid_occurrences == 0 {
        0.0
    } else {
        100.0 * (lexical_occurrences + hybrid_occurrences) as f64 / (2 * cases.max(1)) as f64
    };
    println!(
        "CATEGORY zero_recurrence cases={cases} zero_recurrence={zero_clean}/{cases} \
         recurrence_rate={recurrence_rate:.2}% lexical_occurrences={lexical_occurrences} \
         hybrid_occurrences={hybrid_occurrences} baseline_present={baseline_present}/{cases}"
    );
    drop(hybrid);
    drop(lexical);
    host.close().await;
    (
        cases,
        baseline_present,
        lexical_occurrences,
        hybrid_occurrences,
    )
}

#[tokio::test]
async fn empirical_truth_probe_reports_30_deterministic_cases() {
    let en = run_retrieval_category(&retrieval_cases_en(), "en_lexical").await;
    assert_eq!(en.lexical_hits, en.total, "English lexical baseline hits");
    assert_eq!(en.hybrid_hits, en.total, "English hybrid hits");

    let cjk = run_retrieval_category(&retrieval_cases_cjk(), "cjk_lexical").await;
    assert_eq!(cjk.lexical_hits, cjk.total, "CJK lexical baseline hits");
    assert_eq!(cjk.hybrid_hits, cjk.total, "CJK hybrid hits");

    let mixed = run_retrieval_category(&retrieval_cases_mixed(), "mixed_hybrid").await;
    assert!(
        mixed.lexical_hits < mixed.total,
        "mixed-script cases must include lexical-only misses"
    );
    assert_eq!(mixed.hybrid_hits, mixed.total, "mixed hybrid hits");

    let paraphrase =
        run_retrieval_category(&retrieval_cases_paraphrase(), "paraphrase_cross_language").await;
    assert_eq!(
        paraphrase.lexical_hits, 0,
        "paraphrase/cross-language lexical baseline misses every case"
    );
    assert_eq!(
        paraphrase.hybrid_hits, paraphrase.total,
        "paraphrase/cross-language hybrid hits"
    );

    let retrieval_total = en.total + cjk.total + mixed.total + paraphrase.total;
    let lexical_hits =
        en.lexical_hits + cjk.lexical_hits + mixed.lexical_hits + paraphrase.lexical_hits;
    let hybrid_hits = en.hybrid_hits + cjk.hybrid_hits + mixed.hybrid_hits + paraphrase.hybrid_hits;
    let hybrid_miss_rate = 100.0 * (retrieval_total - hybrid_hits) as f64 / retrieval_total as f64;
    let lexical_miss_rate =
        100.0 * (retrieval_total - lexical_hits) as f64 / retrieval_total as f64;
    println!(
        "RETRIEVAL_SUMMARY cases={retrieval_total} lexical_hits={lexical_hits} \
         lexical_miss_rate={lexical_miss_rate:.2}% hybrid_hits={hybrid_hits} \
         hybrid_miss_rate={hybrid_miss_rate:.2}%"
    );
    assert!(
        hybrid_miss_rate < 10.0,
        "hybrid retrieval miss rate {hybrid_miss_rate:.2}% must stay below 10%"
    );
    assert!(
        lexical_miss_rate > hybrid_miss_rate,
        "the injected embedder improves retrieval over lexical-only"
    );

    let frame_passed = run_unified_assembly_category().await;
    assert_eq!(frame_passed, 5, "all unified assembly cases pass");

    let (zero_cases, baseline_present, lexical_occurrences, hybrid_occurrences) =
        run_zero_recurrence_category().await;
    assert_eq!(zero_cases, 5, "five zero-recurrence cases");
    assert_eq!(
        baseline_present, zero_cases,
        "every retired target was retrievable before retirement"
    );
    assert_eq!(lexical_occurrences, 0, "zero lexical recurrence");
    assert_eq!(hybrid_occurrences, 0, "zero hybrid recurrence");

    let total_cases = retrieval_total + frame_passed + zero_cases;
    println!(
        "TOTAL_CASES cases={total_cases} retrieval={retrieval_total} unified_assembly={frame_passed} \
         zero_recurrence={zero_cases} hybrid_miss_rate={hybrid_miss_rate:.2}% \
         zero_recurrence_rate=0.00%"
    );
    assert_eq!(
        total_cases, 30,
        "the probe covers exactly 30 deterministic cases"
    );
}
