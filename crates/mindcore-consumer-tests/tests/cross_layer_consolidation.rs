//! External black-box contract suite for explicit cross-layer consolidation
//! (Memory -> Knowledge / Cognition) over the public `mindcore-runtime` API only.
//!
//! No internal crates (`mindcore-spi`, `mindcore-sqlite`, `mindcore-base`,
//! `spoke-schemas`) are imported here. Every test drives a real temporary SQLite
//! `MindStore` through `Mind`, `MindProviders`, and the re-exported consolidation,
//! prompt, policy, reasoning, knowledge, and cognition types.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    builtin_consolidate_modules, compose_consolidate_prompt, journal_dir, AccessMode, CallerId,
    CognitionAppendOutcome, CognitionAppendRequest, CognitiveTaskKind, ConsolidateItemOutcome,
    ConsolidateRequest, ConsolidateTarget, DomainLens, Embedder, EmbeddingIdentity, HostServices,
    HumanReviewPolicy, KnowledgeEntry, LensOutput, MemoryGrantsGrantRequest,
    MemoryGrantsRevokeRequest, MemoryRecordsCreateRequest, MemorySubjectsEnsureRequest, Mind,
    MindId, MindProviders, MindStore, OpenMode, PolicyDecision, PolicyHook, Principal,
    PromptExtension, ProposalDraft, Reasoner, Recall, SettlementDraft, SpiError, SpokeReject,
    SpokeRejectCode, SpokeResult, StructuredReasonRequest, TenantAuthorities, TenantRepos,
    CONSOLIDATE_METHODOLOGY, READ_ONLY_SECONDARY,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const FIXTURE_JSON: &str = include_str!("../../../fixtures/consolidation-eval/stream-v1.json");
const OWNER: &str = "caller_consolidate_owner";
const AGENT: &str = "caller_consolidate_agent";
const SUBJECT: &str = "subj_consolidate";
const SUBJECT_ALT: &str = "subj_consolidate_alt";
const CONCEPT_DIMS: usize = 64;
const HASH_DIMS: usize = 64;
const TOTAL_DIMS: usize = CONCEPT_DIMS + HASH_DIMS;

// ---------------------------------------------------------------------------
// Result helpers
// ---------------------------------------------------------------------------

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected Ok, got {reject:?}"),
    }
}

fn reject_of<T>(result: SpokeResult<T>) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("expected Reject"),
    }
}

macro_rules! value_of {
    ($response:expr) => {
        serde_json::to_value($response).expect("response serializes")
    };
}

fn details_str(reject: &SpokeReject, key: &str) -> Option<String> {
    reject
        .details
        .as_ref()
        .and_then(|details| details.get(key))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn as_set(ids: &[String]) -> BTreeSet<String> {
    ids.iter().cloned().collect()
}

// ---------------------------------------------------------------------------
// Fixture loading and validation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct SeedRecord {
    id: String,
    tier: String,
    cluster: String,
    text: String,
    concept_tags: Vec<String>,
}

#[derive(Debug, Clone)]
struct SeedKnowledge {
    entry_id: String,
    entry_type: String,
    canonical_name: String,
    summary: String,
    status: String,
    concept_tags: Vec<String>,
}

#[derive(Debug, Clone)]
struct EvalCase {
    id: String,
    action: String,
    concept_tags: Vec<String>,
    cited_seed_ids: Vec<String>,
    canonical_name: Option<String>,
    summary: Option<String>,
    entry_type: Option<String>,
    supersedes_entry_id: Option<String>,
    statement: Option<String>,
    rationale: Option<String>,
}

#[derive(Debug, Clone)]
struct EvalFixture {
    seed_records: Vec<SeedRecord>,
    seed_knowledge: Vec<SeedKnowledge>,
    cases: Vec<EvalCase>,
}

fn str_vec(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn optional_str(row: &Value, key: &str) -> Option<String> {
    row.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn load_fixture() -> EvalFixture {
    let raw: Value = serde_json::from_str(FIXTURE_JSON).expect("fixture JSON parses");
    assert_eq!(
        raw["schema"].as_str(),
        Some("mindcore-consolidation-eval-v1"),
        "fixture schema matches contract"
    );

    let seed_records: Vec<SeedRecord> = raw["seed_records"]
        .as_array()
        .expect("seed_records array")
        .iter()
        .map(|row| SeedRecord {
            id: row["id"].as_str().expect("seed id").to_owned(),
            tier: row["tier"].as_str().expect("seed tier").to_owned(),
            cluster: row["cluster"].as_str().expect("seed cluster").to_owned(),
            text: row["text"].as_str().expect("seed text").to_owned(),
            concept_tags: str_vec(row.get("concept_tags")),
        })
        .collect();
    let seed_knowledge: Vec<SeedKnowledge> = raw["seed_knowledge"]
        .as_array()
        .expect("seed_knowledge array")
        .iter()
        .map(|row| SeedKnowledge {
            entry_id: row["entry_id"]
                .as_str()
                .expect("knowledge entry_id")
                .to_owned(),
            entry_type: row["entry_type"]
                .as_str()
                .expect("knowledge entry_type")
                .to_owned(),
            canonical_name: row["canonical_name"]
                .as_str()
                .expect("knowledge canonical_name")
                .to_owned(),
            summary: row["summary"]
                .as_str()
                .expect("knowledge summary")
                .to_owned(),
            status: row["status"].as_str().expect("knowledge status").to_owned(),
            concept_tags: str_vec(row.get("concept_tags")),
        })
        .collect();
    let cases: Vec<EvalCase> = raw["cases"]
        .as_array()
        .expect("cases array")
        .iter()
        .map(|row| EvalCase {
            id: row["id"].as_str().expect("case id").to_owned(),
            action: row["action"].as_str().expect("case action").to_owned(),
            concept_tags: str_vec(row.get("concept_tags")),
            cited_seed_ids: str_vec(row.get("cited_seed_ids")),
            canonical_name: optional_str(row, "canonical_name"),
            summary: optional_str(row, "summary"),
            entry_type: optional_str(row, "entry_type"),
            supersedes_entry_id: optional_str(row, "supersedes_entry_id"),
            statement: optional_str(row, "statement"),
            rationale: optional_str(row, "rationale"),
        })
        .collect();

    let record_ids: BTreeSet<&str> = seed_records.iter().map(|r| r.id.as_str()).collect();
    let knowledge_ids: BTreeSet<&str> =
        seed_knowledge.iter().map(|k| k.entry_id.as_str()).collect();

    let backup_count = seed_records
        .iter()
        .filter(|r| r.tier == "target" && r.cluster == "backup")
        .count();
    let deploy_count = seed_records
        .iter()
        .filter(|r| r.tier == "target" && r.cluster == "deploy")
        .count();
    let retention_count = seed_records
        .iter()
        .filter(|r| r.tier == "target" && r.cluster == "retention")
        .count();
    let background_count = seed_records
        .iter()
        .filter(|r| r.tier == "background")
        .count();
    assert_eq!(backup_count, 3, "three convergent backup records");
    assert_eq!(deploy_count, 2, "two convergent deploy records");
    assert_eq!(retention_count, 2, "two conflicting retention records");
    assert!(
        background_count >= 8,
        "at least eight background distractors"
    );
    assert!(
        knowledge_ids.contains("ke_stale_backup_policy"),
        "stale backup knowledge entry is seeded"
    );
    assert!(
        knowledge_ids.contains("ke_unrelated_office_policy"),
        "unrelated knowledge entry is seeded"
    );

    let mut action_counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut concept_tags: BTreeSet<String> = BTreeSet::new();
    for seed in &seed_records {
        for tag in &seed.concept_tags {
            if tag.starts_with("concept:") {
                concept_tags.insert(tag.clone());
            }
        }
    }
    for knowledge in &seed_knowledge {
        for tag in &knowledge.concept_tags {
            if tag.starts_with("concept:") {
                concept_tags.insert(tag.clone());
            }
        }
    }
    for case in &cases {
        *action_counts.entry(case.action.as_str()).or_insert(0) += 1;
        for sid in &case.cited_seed_ids {
            assert!(
                record_ids.contains(sid.as_str()),
                "{} cites unknown seed record {sid}",
                case.id
            );
        }
        if let Some(old) = &case.supersedes_entry_id {
            assert!(
                knowledge_ids.contains(old.as_str()),
                "{} supersedes unknown knowledge entry {old}",
                case.id
            );
        }
        for tag in &case.concept_tags {
            if tag.starts_with("concept:") {
                concept_tags.insert(tag.clone());
            }
        }
    }
    assert_eq!(action_counts.get("distill_knowledge"), Some(&2));
    assert_eq!(action_counts.get("append_cognition"), Some(&1));
    assert_eq!(action_counts.get("escalate"), Some(&1));
    assert_eq!(action_counts.get("no_change"), Some(&1));
    assert!(cases.iter().any(|c| {
        c.action == "distill_knowledge"
            && c.supersedes_entry_id.as_deref() == Some("ke_stale_backup_policy")
    }));
    assert!(cases
        .iter()
        .any(|c| c.action == "distill_knowledge" && c.supersedes_entry_id.is_none()));
    assert!(
        concept_tags.len() <= CONCEPT_DIMS,
        "concept count {} exceeds CONCEPT_DIMS {CONCEPT_DIMS}",
        concept_tags.len()
    );

    EvalFixture {
        seed_records,
        seed_knowledge,
        cases,
    }
}

fn case<'a>(fixture: &'a EvalFixture, id: &str) -> &'a EvalCase {
    fixture
        .cases
        .iter()
        .find(|case| case.id == id)
        .unwrap_or_else(|| panic!("fixture missing case {id}"))
}

// ---------------------------------------------------------------------------
// Deterministic concept-space Embedder
// ---------------------------------------------------------------------------

struct ConceptEmbedder {
    identity: EmbeddingIdentity,
    concept_axes: BTreeMap<String, usize>,
    text_tags: HashMap<String, Vec<String>>,
    calls: AtomicUsize,
}

impl ConceptEmbedder {
    fn from_fixture(fixture: &EvalFixture) -> Self {
        let mut concepts = BTreeSet::new();
        let mut text_tags = HashMap::new();
        for seed in &fixture.seed_records {
            for tag in &seed.concept_tags {
                if tag.starts_with("concept:") {
                    concepts.insert(tag.clone());
                }
            }
            text_tags.insert(seed.text.clone(), seed.concept_tags.clone());
        }
        for knowledge in &fixture.seed_knowledge {
            for tag in &knowledge.concept_tags {
                if tag.starts_with("concept:") {
                    concepts.insert(tag.clone());
                }
            }
            text_tags.insert(
                knowledge.canonical_name.clone(),
                knowledge.concept_tags.clone(),
            );
            text_tags.insert(knowledge.summary.clone(), knowledge.concept_tags.clone());
        }
        for case in &fixture.cases {
            for tag in &case.concept_tags {
                if tag.starts_with("concept:") {
                    concepts.insert(tag.clone());
                }
            }
            for text in [
                case.canonical_name.as_ref(),
                case.summary.as_ref(),
                case.statement.as_ref(),
                case.rationale.as_ref(),
            ]
            .into_iter()
            .flatten()
            {
                text_tags.insert(text.clone(), case.concept_tags.clone());
            }
        }
        assert!(
            concepts.len() <= CONCEPT_DIMS,
            "concept count {} exceeds CONCEPT_DIMS {CONCEPT_DIMS}",
            concepts.len()
        );
        let concept_axes = concepts
            .into_iter()
            .enumerate()
            .map(|(idx, tag)| (tag, idx))
            .collect();
        Self {
            identity: EmbeddingIdentity {
                provider_id: "consolidate-eval-concept-space".to_owned(),
                model_id: "orthogonal-concept-embedder".to_owned(),
                model_version: "1".to_owned(),
                dim: TOTAL_DIMS,
            },
            concept_axes,
            text_tags,
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn embed_text(&self, text: &str) -> Vec<f32> {
        let mut vec = vec![0.0_f32; TOTAL_DIMS];
        if let Some(tags) = self.text_tags.get(text) {
            let mut matched = false;
            for tag in tags {
                if let Some(&axis) = self.concept_axes.get(tag) {
                    vec[axis] = 1.0;
                    matched = true;
                }
            }
            if matched {
                return normalize(vec);
            }
        }
        // Deterministic hash fallback strictly in the orthogonal background slice.
        let digest = blake3::hash(text.as_bytes());
        let bytes = digest.as_bytes();
        for i in 0..HASH_DIMS {
            let b = bytes[i % bytes.len()];
            let sign = if (b & 1) == 0 { 1.0_f32 } else { -1.0_f32 };
            let mag = 1.0_f32 + f32::from(b >> 1) / 128.0_f32;
            vec[CONCEPT_DIMS + i] = sign * mag;
        }
        normalize(vec)
    }
}

fn normalize(mut v: Vec<f32>) -> Vec<f32> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for x in &mut v {
            *x /= norm;
        }
    }
    v
}

#[async_trait]
impl Embedder for ConceptEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(texts.iter().map(|t| self.embed_text(t)).collect())
    }
}

struct UnavailableEmbedder {
    identity: EmbeddingIdentity,
}

impl UnavailableEmbedder {
    fn new() -> Self {
        Self {
            identity: EmbeddingIdentity {
                provider_id: "consolidate-eval-unavailable".to_owned(),
                model_id: "embeddings-unavailable".to_owned(),
                model_version: "1".to_owned(),
                dim: TOTAL_DIMS,
            },
        }
    }
}

#[async_trait]
impl Embedder for UnavailableEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        Err(SpiError::EmbeddingsUnavailable)
    }
}

// ---------------------------------------------------------------------------
// Prompt-inspecting scripted Reasoner
// ---------------------------------------------------------------------------

#[derive(Default)]
struct PromptExpectation {
    extension_ids: Vec<String>,
    extension_contents: Vec<String>,
    expect_domain_lens: bool,
}

struct ConsolidateReasoner {
    reply: Value,
    expectation: PromptExpectation,
    calls: AtomicUsize,
    last_system_prompt: Mutex<Option<String>>,
    last_user_payload: Mutex<Option<String>>,
}

impl ConsolidateReasoner {
    fn new(reply: Value) -> Self {
        Self {
            reply,
            expectation: PromptExpectation::default(),
            calls: AtomicUsize::new(0),
            last_system_prompt: Mutex::new(None),
            last_user_payload: Mutex::new(None),
        }
    }

    fn with_expectation(mut self, expectation: PromptExpectation) -> Self {
        self.expectation = expectation;
        self
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn last_system_prompt(&self) -> String {
        self.last_system_prompt
            .lock()
            .expect("prompt lock")
            .clone()
            .expect("system prompt recorded")
    }

    fn last_user_payload(&self) -> String {
        self.last_user_payload
            .lock()
            .expect("payload lock")
            .clone()
            .expect("user payload recorded")
    }

    fn verify_prompt(&self, prompt: &str) {
        assert!(
            prompt.contains(CONSOLIDATE_METHODOLOGY),
            "system prompt must carry methodology id {CONSOLIDATE_METHODOLOGY}"
        );
        for invariant in ["Precedence invariant", "Strict in-scope invariant"] {
            assert!(
                prompt.contains(invariant),
                "system prompt missing Layer 1 invariant: {invariant}"
            );
        }
        let builtins = builtin_consolidate_modules();
        assert!(!builtins.is_empty(), "Layer 2 must define built-in modules");
        for module in &builtins {
            assert!(
                module.applies_to(CognitiveTaskKind::Consolidate),
                "builtin module {} must apply to Consolidate",
                module.id
            );
            assert!(
                prompt.contains(&module.id),
                "system prompt missing Layer 2 module {}",
                module.id
            );
        }
        for id in &self.expectation.extension_ids {
            assert!(
                prompt.contains(&format!("[{id}]")),
                "system prompt missing Layer 3 extension {id}"
            );
        }
        for content in &self.expectation.extension_contents {
            assert!(
                prompt.contains(content),
                "system prompt missing Layer 3 extension content {content}"
            );
        }
        if self.expectation.expect_domain_lens {
            assert!(
                prompt.contains("## Domain guidance"),
                "system prompt missing DomainLens section"
            );
        }
    }
}

#[async_trait]
impl Reasoner for ConsolidateReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(
            request.task_kind,
            CognitiveTaskKind::Consolidate,
            "consolidate must dispatch CognitiveTaskKind::Consolidate"
        );
        self.verify_prompt(request.system_prompt);
        *self.last_system_prompt.lock().expect("prompt lock") =
            Some(request.system_prompt.to_owned());
        *self.last_user_payload.lock().expect("payload lock") =
            Some(request.user_payload.to_owned());
        Ok(self.reply.clone())
    }
}

// ---------------------------------------------------------------------------
// Policy and lens fixtures
// ---------------------------------------------------------------------------

struct RejectingPolicy;

#[async_trait]
impl PolicyHook for RejectingPolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        Ok(PolicyDecision::Reject {
            reason: "policy refuses consolidation".to_owned(),
        })
    }
}

struct ConsolidateLens;

impl DomainLens for ConsolidateLens {
    fn describe(&self, task_kind: CognitiveTaskKind) -> LensOutput<'_> {
        assert_eq!(task_kind, CognitiveTaskKind::Consolidate);
        LensOutput {
            persona_and_stance: "Cautious consolidation archivist.",
            salience_criteria: "Retain durable operational commitments.",
            evidence_bar: "Cite live memory records for every distillation.",
            redlines: &["Never store credentials."],
        }
    }

    fn validate_proposal(
        &self,
        _draft: &ProposalDraft<'_>,
        _admitted: &[&str],
    ) -> Result<(), String> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Closed-schema reply builders
// ---------------------------------------------------------------------------

fn cited_record_ids(case: &EvalCase, seed_map: &HashMap<String, String>) -> Vec<String> {
    case.cited_seed_ids
        .iter()
        .map(|sid| {
            seed_map
                .get(sid)
                .unwrap_or_else(|| panic!("unknown seed id {sid}"))
                .clone()
        })
        .collect()
}

fn items_reply(items: Vec<Value>) -> Value {
    json!({ "items": items })
}

fn distill_reply_item(case: &EvalCase, seed_map: &HashMap<String, String>) -> Value {
    let mut item = json!({
        "action": "distill_knowledge",
        "canonical_name": case.canonical_name.as_deref().expect("distill canonical_name"),
        "summary": case.summary.as_deref().expect("distill summary"),
        "entry_type": case.entry_type.as_deref().unwrap_or("fact"),
        "cited_record_ids": cited_record_ids(case, seed_map),
    });
    if let Some(old) = &case.supersedes_entry_id {
        item["supersedes_entry_id"] = json!(old);
    }
    item
}

fn belief_record(
    carrier_id: &str,
    context_id: &str,
    record_id: &str,
    evidence_ids: &[String],
    statement: &str,
) -> Value {
    let evidence: Vec<Value> = evidence_ids
        .iter()
        .map(|id| {
            json!({
                "kind": "memory_record",
                "namespace": "mindcore",
                "id": id,
            })
        })
        .collect();
    json!({
        "kind": "belief",
        "order": 1,
        "record_id": record_id,
        "holder": {
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": carrier_id,
        },
        "target": {
            "carrier": {
                "kind": "knowledge_entry",
                "namespace": "mindcore",
                "id": carrier_id,
            },
            "target_id": "prop_consolidated",
            "kind": "proposition",
            "text": statement,
        },
        "assessor": {
            "kind": "principal",
            "namespace": "mindcore",
            "id": OWNER,
        },
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": evidence,
        },
        "assessment_context": { "context_id": context_id },
        "assessed_at": "2026-12-31T00:00:00Z",
        "effective_at": "2026-12-31T00:00:00Z",
        "view": "current",
        "q": {
            "value": 0.8,
            "assertion": "belief_attribution",
            "method": "two_witness_reports",
            "calibration": "uncalibrated",
        },
        "extensions": {},
    })
}

fn cognition_reply_item(
    case: &EvalCase,
    seed_map: &HashMap<String, String>,
    carrier_id: &str,
    context_id: &str,
    record_id: &str,
) -> Value {
    let cited = cited_record_ids(case, seed_map);
    let statement = case.statement.as_deref().expect("cognition statement");
    let record = belief_record(carrier_id, context_id, record_id, &cited, statement);
    json!({
        "action": "append_cognition",
        "record": record,
        "cited_ids": cited,
    })
}

fn escalate_reply_item(case: &EvalCase, seed_map: &HashMap<String, String>) -> Value {
    json!({
        "action": "escalate",
        "rationale": case.rationale.as_deref().expect("escalation rationale"),
        "cited_ids": cited_record_ids(case, seed_map),
    })
}

// ---------------------------------------------------------------------------
// Store seeding and assertions
// ---------------------------------------------------------------------------

async fn new_mind_store() -> (TempDir, PathBuf, MindStore, String) {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("mind.sqlite3");
    let store = MindStore::open(&db_path).await.expect("open MindStore");
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Consolidate Eval".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let owner = ok(Mind::open(&store, &CallerId::new(OWNER), &created.id).await);
    let ensure: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
    }))
    .expect("ensure subject request");
    ok(owner.ensure_subject(&ensure).await);
    (dir, db_path, store, created.id.as_str().to_owned())
}

fn knowledge_fact_entry(
    entry_id: &str,
    canonical_name: &str,
    summary: &str,
    status: &str,
) -> KnowledgeEntry {
    serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": "fact",
        "canonical_name": canonical_name,
        "status": status,
        "body": { "summary": summary },
        "extensions": {},
        "revision": 1,
        "source_anchor": {
            "schema_version": 1,
            "source_id": format!("docs/{entry_id}"),
            "extensions": { "mindcore": {} },
        },
    }))
    .expect("a valid fact knowledge entry")
}

async fn seed_baseline(
    store: &MindStore,
    space_id: &str,
    fixture: &EvalFixture,
    embedder: Option<Arc<dyn Embedder>>,
    journal: &Path,
) -> HashMap<String, String> {
    let embedder_present = embedder.is_some();
    let mind_id = MindId::new(space_id.to_owned());
    let mut seeder = ok(Mind::open(store, &CallerId::new(OWNER), &mind_id).await)
        .with_journal_publisher(journal_dir(journal));
    if let Some(embedder) = embedder {
        seeder = seeder.with_providers(MindProviders {
            embedder: Some(embedder),
            ..MindProviders::default()
        });
    }

    let mut seed_map = HashMap::new();
    for seed in &fixture.seed_records {
        let request: MemoryRecordsCreateRequest = serde_json::from_value(json!({
            "space_id": space_id,
            "subject_id": SUBJECT,
            "kind": "fact",
            "content": { "text": seed.text },
            "scope": { "visibility": "shared" },
            "idempotency_key": format!("consolidate-seed-{}", seed.id),
        }))
        .expect("record create request");
        let response = value_of!(&ok(seeder.create_record(&request).await));
        let record_id = response["result"]["record_id"]
            .as_str()
            .expect("seeded record_id")
            .to_owned();
        seed_map.insert(seed.id.clone(), record_id);
    }
    for knowledge in &fixture.seed_knowledge {
        assert_eq!(
            knowledge.entry_type, "fact",
            "seed knowledge entry {} is a fact",
            knowledge.entry_id
        );
        let entry = knowledge_fact_entry(
            &knowledge.entry_id,
            &knowledge.canonical_name,
            &knowledge.summary,
            &knowledge.status,
        );
        ok(seeder
            .knowledge_put(
                entry,
                None,
                &format!("consolidate-knowledge-{}", knowledge.entry_id),
            )
            .await);
    }
    if embedder_present {
        let report = ok(seeder.reindex_vectors().await);
        assert_eq!(
            report.memory_records,
            fixture.seed_records.len(),
            "all seed records index cleanly"
        );
    }
    seed_map
}

async fn seeded_store(
    fixture: &EvalFixture,
    embedder: Option<Arc<dyn Embedder>>,
) -> (TempDir, PathBuf, MindStore, String, HashMap<String, String>) {
    let (dir, db_path, store, space_id) = new_mind_store().await;
    let journal = dir.path().join("journal");
    std::fs::create_dir_all(&journal).expect("the journal root");
    let seed_map = seed_baseline(&store, &space_id, fixture, embedder, &journal).await;
    (dir, db_path, store, space_id, seed_map)
}

/// Seed the fixture into a tenant-bound store so a handle can open the authenticated
/// composition `search` and `assemble_frame` require.
async fn seeded_authenticated_store(
    fixture: &EvalFixture,
    embedder: Option<Arc<dyn Embedder>>,
) -> (
    TempDir,
    MindStore,
    Arc<TenantRepos>,
    Principal,
    String,
    HashMap<String, String>,
) {
    let dir = TempDir::new().expect("tempdir");
    let authorities = Arc::new(ok(TenantAuthorities::open(dir.path().join("root")).await));
    let tenant = ok(authorities.for_tenant("acme").await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant("acme").await);
    ok(mindcore_runtime::activation::activate(&tenant.connection).await);
    let store = MindStore::from_tenant(&tenant, HostServices::single_threaded());
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Consolidate Eval".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let space_id = created.id.as_str().to_owned();
    let owner = ok(Mind::open(&store, &CallerId::new(OWNER), &created.id).await);
    let ensure: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT,
    }))
    .expect("ensure subject request");
    ok(owner.ensure_subject(&ensure).await);
    let principal: Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": { "mindcore": { "tenant": "acme" } },
    }))
    .expect("principal");
    let journal = dir.path().join("journal");
    std::fs::create_dir_all(&journal).expect("the journal root");
    let seed_map = seed_baseline(&store, &space_id, fixture, embedder, &journal).await;
    (dir, store, repos, principal, space_id, seed_map)
}

fn consolidate_request<'a>(
    subject: &'a str,
    context: Option<&'a str>,
    max_records: usize,
    target: ConsolidateTarget,
    key: &'a str,
) -> ConsolidateRequest<'a> {
    ConsolidateRequest {
        subject_id: subject,
        context,
        max_records,
        target,
        idempotency_key: key,
        cursor: None,
    }
}

fn live_entry_ids(entries: &[KnowledgeEntry]) -> BTreeSet<String> {
    entries.iter().map(|entry| entry.entry_id.clone()).collect()
}

fn entry_value(entry: &KnowledgeEntry) -> Value {
    serde_json::to_value(entry).expect("knowledge entry serializes")
}

async fn assert_no_knowledge_or_cognition_writes(handle: &Mind, before_live: &BTreeSet<String>) {
    let after = ok(handle.knowledge_list().await);
    assert_eq!(
        live_entry_ids(&after),
        *before_live,
        "live knowledge entries must be unchanged"
    );
    assert!(
        ok(handle.cognition_read().await).is_none(),
        "no cognition record may be written"
    );
    let retired = ok(handle
        .knowledge_list_retired(NonZeroU32::new(16).unwrap(), None)
        .await)
    .entries;
    assert!(
        retired.is_empty(),
        "no knowledge entry may be retired by a refused consolidation"
    );
}

fn assert_invalid_reasoner_output(reject: &SpokeReject) {
    assert_eq!(
        reject.code,
        SpokeRejectCode::InternalError,
        "expected mapped InvalidReasonerOutput refusal: {reject:?}"
    );
    assert_eq!(
        details_str(reject, "kind").as_deref(),
        Some("invalid_reasoner_output"),
        "expected invalid_reasoner_output detail: {reject:?}"
    );
}

// ---------------------------------------------------------------------------
// 1. Autonomous distillation, supersession, and cognition without boilerplate
// ---------------------------------------------------------------------------

#[tokio::test]
async fn autonomous_distillation_supersession_and_cognition_without_boilerplate() {
    let fixture = load_fixture();
    let embedder: Arc<ConceptEmbedder> = Arc::new(ConceptEmbedder::from_fixture(&fixture));
    let (_dir, _db, store, space_id, seed_map) =
        seeded_store(&fixture, Some(embedder.clone() as Arc<dyn Embedder>)).await;
    let mind_id = MindId::new(space_id.clone());
    let base = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await);
    let carrier_id = base.carrier_entry_id().to_owned();

    let distill_case = case(&fixture, "case_distill_backup");
    let cognition_case = case(&fixture, "case_append_cognition_backup");
    let record_id = "cog_consolidated_backup";
    let cited_backup: BTreeSet<String> = distill_case
        .cited_seed_ids
        .iter()
        .map(|sid| seed_map[sid].clone())
        .collect();
    let reply = items_reply(vec![
        distill_reply_item(distill_case, &seed_map),
        cognition_reply_item(cognition_case, &seed_map, &carrier_id, &space_id, record_id),
    ]);
    let reasoner = Arc::new(ConsolidateReasoner::new(reply));
    // Default BoundedAutoPolicy, no lens, no journal_dir boilerplate.
    let handle = base.with_providers(MindProviders {
        embedder: Some(embedder.clone() as Arc<dyn Embedder>),
        reasoner: Some(reasoner.clone()),
        ..MindProviders::default()
    });

    let embedder_calls_before = embedder.calls();
    let report = ok(handle
        .consolidate(&consolidate_request(
            SUBJECT,
            None,
            32,
            ConsolidateTarget::Both,
            "consolidate-autonomous-1",
        ))
        .await);
    assert!(!report.replayed, "first call is not a replay");
    assert!(!report.has_more, "all seeded records fit in one page");
    assert!(!report.settled_knowledge_ids.is_empty());
    assert!(
        report
            .superseded_knowledge_ids
            .contains(&"ke_stale_backup_policy".to_owned()),
        "stale entry must be reported as superseded: {:?}",
        report.superseded_knowledge_ids
    );
    assert!(!report.settled_cognition_ids.is_empty());
    assert_eq!(reasoner.calls(), 1);
    assert!(
        embedder.calls() > embedder_calls_before,
        "consolidation must embed the live page through the host embedder"
    );
    let payload: Value =
        serde_json::from_str(&reasoner.last_user_payload()).expect("user payload is JSON");
    let clusters = payload["clusters"]
        .as_array()
        .expect("consolidation payload carries clusters");
    let backup_record_ids: BTreeSet<&str> = ["seed_backup_01", "seed_backup_02", "seed_backup_03"]
        .into_iter()
        .map(|seed_id| seed_map[seed_id].as_str())
        .collect();
    assert!(
        clusters.iter().any(|cluster| {
            let members: BTreeSet<&str> = cluster["record_ids"]
                .as_array()
                .expect("cluster record_ids array")
                .iter()
                .filter_map(Value::as_str)
                .collect();
            backup_record_ids.is_subset(&members)
        }),
        "the three backup seed records must land in one vector cluster: {payload}"
    );

    let (new_entry_id, cited_record_ids) = report
        .items
        .iter()
        .find_map(|item| match item {
            ConsolidateItemOutcome::KnowledgeDistilled {
                entry_id,
                cited_record_ids,
            } => Some((entry_id.clone(), cited_record_ids.clone())),
            _ => None,
        })
        .expect("a KnowledgeDistilled item");
    assert_eq!(as_set(&cited_record_ids), cited_backup);
    assert!(report.settled_knowledge_ids.contains(&new_entry_id));

    let knowledge = ok(handle.knowledge_list().await);
    let live_ids = live_entry_ids(&knowledge);
    assert!(
        !live_ids.contains("ke_stale_backup_policy"),
        "superseded entry must leave the live knowledge list"
    );
    assert!(live_ids.contains("ke_unrelated_office_policy"));
    let new_entry = knowledge
        .iter()
        .find(|entry| entry.entry_id == new_entry_id)
        .expect("distilled knowledge entry is live");
    let new_value = entry_value(new_entry);
    assert_eq!(new_value["entry_type"], json!("fact"));
    assert_eq!(new_value["status"], json!("confirmed"));
    let consolidated_from = new_value["extensions"]["mindcore"]["consolidated_from_record_ids"]
        .as_array()
        .expect("extensions.mindcore.consolidated_from_record_ids array");
    let cited_from_entry: Vec<String> = consolidated_from
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    assert_eq!(as_set(&cited_from_entry), cited_backup);

    let retired = ok(handle
        .knowledge_list_retired(NonZeroU32::new(16).unwrap(), None)
        .await)
    .entries;
    let stale_retired = retired
        .iter()
        .find(|entry| entry.entry_id == "ke_stale_backup_policy")
        .expect("stale entry is retired");
    assert_eq!(
        stale_retired.superseded_by.as_deref(),
        Some(new_entry_id.as_str()),
        "retired entry must point to the distilled successor"
    );

    let (cog_record_id, cog_cited) = report
        .items
        .iter()
        .find_map(|item| match item {
            ConsolidateItemOutcome::CognitionAppended {
                record_id,
                cited_ids,
            } => Some((record_id.clone(), cited_ids.clone())),
            _ => None,
        })
        .expect("a CognitionAppended item");
    assert_eq!(cog_record_id, record_id);
    assert_eq!(as_set(&cog_cited), cited_backup);
    assert!(report.settled_cognition_ids.contains(&cog_record_id));

    let cognition = ok(handle.cognition_read().await).expect("cognition record was appended");
    assert!(cognition
        .records
        .iter()
        .any(|record| record["record_id"].as_str() == Some(record_id)));
    let state_text = serde_json::to_string(&cognition.mind_state).expect("mind_state serializes");
    let statement = cognition_case.statement.as_deref().expect("statement");
    assert!(
        state_text.contains(record_id) || state_text.contains(statement),
        "derived mind_state must reflect the appended record: {state_text}"
    );
}

// ---------------------------------------------------------------------------
// 2. Layer 3 composition without weakening Layer 1
// ---------------------------------------------------------------------------

#[tokio::test]
async fn layer_three_prompt_extension_composes_without_weakening_layer_one() {
    let fixture = load_fixture();
    let builtins = builtin_consolidate_modules();
    assert!(!builtins.is_empty(), "Layer 2 modules must not be empty");
    for module in &builtins {
        assert!(
            module.applies_to(CognitiveTaskKind::Consolidate),
            "builtin module {} must apply to Consolidate",
            module.id
        );
    }

    let composed = compose_consolidate_prompt(None, &[])
        .expect("base consolidate prompt composes without extensions");
    assert_eq!(composed.methodology, CONSOLIDATE_METHODOLOGY);
    assert_eq!(composed.task_kind, CognitiveTaskKind::Consolidate);
    let rendered = &composed.rendered;
    assert!(rendered.contains(CONSOLIDATE_METHODOLOGY));
    assert!(rendered.contains("Precedence invariant"));
    assert!(rendered.contains("Strict in-scope invariant"));
    for module in &builtins {
        assert!(
            rendered.contains(&module.id),
            "base rendered prompt missing Layer 2 module {}",
            module.id
        );
    }

    let extension = PromptExtension::new(
        "acme.consolidate_eval",
        "Consolidate evaluation guidance",
        "Prefer durable operational facts and cite every supporting record.",
    )
    .for_task_kinds([CognitiveTaskKind::Consolidate]);
    assert_eq!(
        extension.task_kinds,
        Some(vec![CognitiveTaskKind::Consolidate])
    );
    let extension_content = extension.content.clone();
    let expectation = PromptExpectation {
        extension_ids: vec![extension.id.clone()],
        extension_contents: vec![extension_content],
        expect_domain_lens: true,
    };

    let (_dir, _db, store, space_id, seed_map) = seeded_store(
        &fixture,
        Some(Arc::new(ConceptEmbedder::from_fixture(&fixture)) as Arc<dyn Embedder>),
    )
    .await;
    let mind_id = MindId::new(space_id.clone());
    let distill_case = case(&fixture, "case_distill_backup");
    let reply = items_reply(vec![distill_reply_item(distill_case, &seed_map)]);
    let reasoner = Arc::new(ConsolidateReasoner::new(reply).with_expectation(expectation));
    let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
        MindProviders {
            embedder: Some(Arc::new(ConceptEmbedder::from_fixture(&fixture)) as Arc<dyn Embedder>),
            reasoner: Some(reasoner.clone()),
            lens: Some(Arc::new(ConsolidateLens)),
            prompt_extensions: vec![extension],
            ..MindProviders::default()
        },
    );

    let _ = ok(handle
        .consolidate(&consolidate_request(
            SUBJECT,
            None,
            32,
            ConsolidateTarget::Both,
            "consolidate-layer-three-1",
        ))
        .await);
    assert_eq!(reasoner.calls(), 1);
    let prompt = reasoner.last_system_prompt();
    assert!(prompt.contains(CONSOLIDATE_METHODOLOGY));
    assert!(
        prompt.contains("Precedence invariant"),
        "Layer 1 precedence invariant must survive Layer 3 composition"
    );
    assert!(
        prompt.contains("Strict in-scope invariant"),
        "Layer 1 in-scope invariant must survive Layer 3 composition"
    );
    assert!(prompt.contains("Prefer durable operational facts and cite every supporting record."));
    assert!(prompt.contains("## Domain guidance"));
    for module in &builtins {
        assert!(prompt.contains(&module.id));
    }
}

// ---------------------------------------------------------------------------
// 3. HumanReviewPolicy holds proposals as Escalated without writing
// ---------------------------------------------------------------------------

#[tokio::test]
async fn human_review_policy_holds_as_escalated_without_writing() {
    let fixture = load_fixture();
    let (_dir, _db, store, space_id, seed_map) = seeded_store(&fixture, None).await;
    let mind_id = MindId::new(space_id.clone());
    let base = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await);
    let carrier_id = base.carrier_entry_id().to_owned();

    let distill_case = case(&fixture, "case_distill_backup");
    let cognition_case = case(&fixture, "case_append_cognition_backup");
    let reply = items_reply(vec![
        distill_reply_item(distill_case, &seed_map),
        cognition_reply_item(
            cognition_case,
            &seed_map,
            &carrier_id,
            &space_id,
            "cog_held_backup",
        ),
    ]);
    let reasoner = Arc::new(ConsolidateReasoner::new(reply));
    let handle = base.with_providers(MindProviders {
        reasoner: Some(reasoner),
        policy_hook: Some(Arc::new(HumanReviewPolicy)),
        ..MindProviders::default()
    });
    let before_live = live_entry_ids(&ok(handle.knowledge_list().await));

    let report = ok(handle
        .consolidate(&consolidate_request(
            SUBJECT,
            None,
            32,
            ConsolidateTarget::Both,
            "consolidate-human-review-1",
        ))
        .await);
    assert!(report.settled_knowledge_ids.is_empty());
    assert!(report.superseded_knowledge_ids.is_empty());
    assert!(report.settled_cognition_ids.is_empty());
    assert!(
        !report.items.is_empty(),
        "held proposals are still reported"
    );
    assert!(
        report
            .items
            .iter()
            .all(|item| matches!(item, ConsolidateItemOutcome::Escalated { .. })),
        "HumanReviewPolicy must report every proposal as Escalated: {:?}",
        report.items
    );
    assert!(
        !report.escalations.is_empty(),
        "held proposals must carry escalation details"
    );
    assert_no_knowledge_or_cognition_writes(&handle, &before_live).await;
}

// ---------------------------------------------------------------------------
// 4. Escalate reports structured rationale without failing
// ---------------------------------------------------------------------------

#[tokio::test]
async fn escalate_reports_structured_rationale() {
    let fixture = load_fixture();
    let (_dir, _db, store, space_id, seed_map) = seeded_store(&fixture, None).await;
    let mind_id = MindId::new(space_id.clone());
    let escalate_case = case(&fixture, "case_escalate_retention");
    let expected_cited: BTreeSet<String> = escalate_case
        .cited_seed_ids
        .iter()
        .map(|sid| seed_map[sid].clone())
        .collect();
    let reply = items_reply(vec![escalate_reply_item(escalate_case, &seed_map)]);
    let reasoner = Arc::new(ConsolidateReasoner::new(reply));
    let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
        MindProviders {
            reasoner: Some(reasoner),
            ..MindProviders::default()
        },
    );
    let before_live = live_entry_ids(&ok(handle.knowledge_list().await));

    let report = ok(handle
        .consolidate(&consolidate_request(
            SUBJECT,
            None,
            32,
            ConsolidateTarget::Both,
            "consolidate-escalate-1",
        ))
        .await);
    assert!(report.settled_knowledge_ids.is_empty());
    assert!(report.superseded_knowledge_ids.is_empty());
    assert!(report.settled_cognition_ids.is_empty());
    assert_eq!(report.escalations.len(), 1);
    let escalation = &report.escalations[0];
    assert_eq!(
        escalation.rationale,
        escalate_case.rationale.as_deref().expect("rationale")
    );
    assert_eq!(as_set(&escalation.cited_ids), expected_cited);
    assert!(matches!(
        report.items.as_slice(),
        [ConsolidateItemOutcome::Escalated { escalation: item_escalation }]
            if item_escalation.rationale == escalation.rationale
                && as_set(&item_escalation.cited_ids) == expected_cited
    ));
    assert_no_knowledge_or_cognition_writes(&handle, &before_live).await;
}

// ---------------------------------------------------------------------------
// 5. Policy reject returns policy_rejected without writing
// ---------------------------------------------------------------------------

#[tokio::test]
async fn policy_reject_returns_policy_rejected_without_writing() {
    let fixture = load_fixture();
    let (_dir, _db, store, space_id, seed_map) = seeded_store(&fixture, None).await;
    let mind_id = MindId::new(space_id.clone());
    let distill_case = case(&fixture, "case_distill_backup");
    let reply = items_reply(vec![distill_reply_item(distill_case, &seed_map)]);
    let reasoner = Arc::new(ConsolidateReasoner::new(reply));
    let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
        MindProviders {
            reasoner: Some(reasoner),
            policy_hook: Some(Arc::new(RejectingPolicy)),
            ..MindProviders::default()
        },
    );
    let before_live = live_entry_ids(&ok(handle.knowledge_list().await));

    let reject = reject_of(
        handle
            .consolidate(&consolidate_request(
                SUBJECT,
                None,
                32,
                ConsolidateTarget::Both,
                "consolidate-policy-reject-1",
            ))
            .await,
    );
    assert_eq!(
        reject.code,
        SpokeRejectCode::InvalidInput,
        "PolicyRejected maps to INVALID_INPUT: {reject:?}"
    );
    assert_eq!(
        details_str(&reject, "kind").as_deref(),
        Some("policy_rejected"),
        "rejection details must classify policy_rejected: {reject:?}"
    );
    assert_no_knowledge_or_cognition_writes(&handle, &before_live).await;
}

// ---------------------------------------------------------------------------
// 6. Hallucinated or unreadable citations fail closed
// ---------------------------------------------------------------------------

#[tokio::test]
async fn hallucinated_or_unreadable_citations_fail_closed() {
    let fixture = load_fixture();
    let distill_case = case(&fixture, "case_distill_backup");

    // A non-existent memory record id in distill_knowledge.
    {
        let (_dir, _db, store, space_id, seed_map) = seeded_store(&fixture, None).await;
        let mind_id = MindId::new(space_id.clone());
        let mut bad_item = distill_reply_item(distill_case, &seed_map);
        bad_item["cited_record_ids"] = json!(["rec_hallucinated_record"]);
        let reasoner = Arc::new(ConsolidateReasoner::new(items_reply(vec![bad_item])));
        let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
            MindProviders {
                reasoner: Some(reasoner),
                ..MindProviders::default()
            },
        );
        let before_live = live_entry_ids(&ok(handle.knowledge_list().await));
        let reject = reject_of(
            handle
                .consolidate(&consolidate_request(
                    SUBJECT,
                    None,
                    32,
                    ConsolidateTarget::Both,
                    "consolidate-hallucinated-record",
                ))
                .await,
        );
        assert_invalid_reasoner_output(&reject);
        assert_no_knowledge_or_cognition_writes(&handle, &before_live).await;
    }

    // A non-existent knowledge entry id in supersedes_entry_id.
    {
        let (_dir, _db, store, space_id, seed_map) = seeded_store(&fixture, None).await;
        let mind_id = MindId::new(space_id.clone());
        let mut bad_item = distill_reply_item(distill_case, &seed_map);
        bad_item["supersedes_entry_id"] = json!("ke_hallucinated_entry");
        let reasoner = Arc::new(ConsolidateReasoner::new(items_reply(vec![bad_item])));
        let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
            MindProviders {
                reasoner: Some(reasoner),
                ..MindProviders::default()
            },
        );
        let before_live = live_entry_ids(&ok(handle.knowledge_list().await));
        let reject = reject_of(
            handle
                .consolidate(&consolidate_request(
                    SUBJECT,
                    None,
                    32,
                    ConsolidateTarget::Both,
                    "consolidate-hallucinated-knowledge",
                ))
                .await,
        );
        assert_invalid_reasoner_output(&reject);
        assert_no_knowledge_or_cognition_writes(&handle, &before_live).await;
    }
}

// ---------------------------------------------------------------------------
// 7. Write Lint violation fails closed
// ---------------------------------------------------------------------------

#[tokio::test]
async fn write_lint_violation_fails_closed() {
    let fixture = load_fixture();
    let (_dir, _db, store, space_id, seed_map) = seeded_store(&fixture, None).await;
    let mind_id = MindId::new(space_id.clone());
    let distill_case = case(&fixture, "case_distill_backup");
    let mut leaking_item = distill_reply_item(distill_case, &seed_map);
    leaking_item["summary"] =
        json!("Staging backup policy uses token sk-0123456789abcdef for archive access.");
    let reasoner = Arc::new(ConsolidateReasoner::new(items_reply(vec![leaking_item])));
    let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
        MindProviders {
            reasoner: Some(reasoner),
            ..MindProviders::default()
        },
    );
    let before_live = live_entry_ids(&ok(handle.knowledge_list().await));

    let reject = reject_of(
        handle
            .consolidate(&consolidate_request(
                SUBJECT,
                None,
                32,
                ConsolidateTarget::Both,
                "consolidate-write-lint-1",
            ))
            .await,
    );
    assert_eq!(
        reject.code,
        SpokeRejectCode::InvalidInput,
        "Write Lint refusal is INVALID_INPUT: {reject:?}"
    );
    assert_eq!(
        details_str(&reject, "code").as_deref(),
        Some("WRITE_LINT_FAILED"),
        "refusal details must carry WRITE_LINT_FAILED: {reject:?}"
    );
    assert_no_knowledge_or_cognition_writes(&handle, &before_live).await;
}

// ---------------------------------------------------------------------------
// 8. Idempotent replay and conflict
// ---------------------------------------------------------------------------

#[tokio::test]
async fn idempotent_replay_makes_zero_provider_calls_and_writes() {
    let fixture = load_fixture();
    let embedder: Arc<dyn Embedder> = Arc::new(ConceptEmbedder::from_fixture(&fixture));
    let (_dir, _db, store, space_id, seed_map) =
        seeded_store(&fixture, Some(embedder.clone())).await;
    let mind_id = MindId::new(space_id.clone());
    let base = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await);
    let carrier_id = base.carrier_entry_id().to_owned();
    let distill_case = case(&fixture, "case_distill_backup");
    let cognition_case = case(&fixture, "case_append_cognition_backup");
    let reply = items_reply(vec![
        distill_reply_item(distill_case, &seed_map),
        cognition_reply_item(
            cognition_case,
            &seed_map,
            &carrier_id,
            &space_id,
            "cog_replay_backup",
        ),
    ]);
    let reasoner = Arc::new(ConsolidateReasoner::new(reply));
    let handle = base.with_providers(MindProviders {
        embedder: Some(embedder),
        reasoner: Some(reasoner.clone()),
        ..MindProviders::default()
    });
    let request = consolidate_request(
        SUBJECT,
        None,
        32,
        ConsolidateTarget::Both,
        "consolidate-replay-1",
    );

    let first = ok(handle.consolidate(&request).await);
    assert!(!first.replayed);
    let calls_after_first = reasoner.calls();
    assert_eq!(calls_after_first, 1);
    let live_after_first = live_entry_ids(&ok(handle.knowledge_list().await));
    let retired_after_first = ok(handle
        .knowledge_list_retired(NonZeroU32::new(16).unwrap(), None)
        .await)
    .entries
    .len();
    let cognition_after_first = ok(handle.cognition_read().await)
        .expect("cognition present")
        .records
        .len();

    let second = ok(handle.consolidate(&request).await);
    assert!(second.replayed, "second identical call must replay");
    let mut first_json = serde_json::to_value(&first).expect("report serializes");
    let second_json = serde_json::to_value(&second).expect("report serializes");
    first_json["replayed"] = json!(true);
    assert_eq!(
        first_json, second_json,
        "replayed report must match the original report"
    );
    assert_eq!(
        reasoner.calls(),
        calls_after_first,
        "replay must make zero provider calls"
    );
    assert_eq!(
        live_entry_ids(&ok(handle.knowledge_list().await)),
        live_after_first,
        "replay must write no knowledge entries"
    );
    assert_eq!(
        ok(handle
            .knowledge_list_retired(NonZeroU32::new(16).unwrap(), None)
            .await)
        .entries
        .len(),
        retired_after_first,
        "replay must retire no extra entries"
    );
    assert_eq!(
        ok(handle.cognition_read().await)
            .expect("cognition present")
            .records
            .len(),
        cognition_after_first,
        "replay must append no cognition records"
    );
}

#[tokio::test]
async fn idempotency_conflict_on_mismatched_request() {
    let fixture = load_fixture();
    let embedder: Arc<dyn Embedder> = Arc::new(ConceptEmbedder::from_fixture(&fixture));
    let (_dir, _db, store, space_id, seed_map) =
        seeded_store(&fixture, Some(embedder.clone())).await;
    let mind_id = MindId::new(space_id.clone());
    let distill_case = case(&fixture, "case_distill_backup");
    let reasoner = Arc::new(ConsolidateReasoner::new(items_reply(vec![
        distill_reply_item(distill_case, &seed_map),
    ])));
    let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
        MindProviders {
            embedder: Some(embedder),
            reasoner: Some(reasoner.clone()),
            ..MindProviders::default()
        },
    );
    let ensure_alt: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT_ALT,
    }))
    .expect("ensure alt subject");
    ok(handle.ensure_subject(&ensure_alt).await);

    let key = "consolidate-conflict-1";
    let base_request = consolidate_request(SUBJECT, None, 32, ConsolidateTarget::Both, key);
    let _ = ok(handle.consolidate(&base_request).await);
    let calls_after_first = reasoner.calls();
    let live_after_first = live_entry_ids(&ok(handle.knowledge_list().await));
    let retired_after_first = ok(handle
        .knowledge_list_retired(NonZeroU32::new(16).unwrap(), None)
        .await)
    .entries
    .len();
    assert!(ok(handle.cognition_read().await).is_none());

    let mismatches = [
        consolidate_request(SUBJECT_ALT, None, 32, ConsolidateTarget::Both, key),
        consolidate_request(SUBJECT, Some("ctx-other"), 32, ConsolidateTarget::Both, key),
        consolidate_request(SUBJECT, None, 32, ConsolidateTarget::Knowledge, key),
        consolidate_request(SUBJECT, None, 16, ConsolidateTarget::Both, key),
    ];
    for request in mismatches {
        let reject = reject_of(handle.consolidate(&request).await);
        assert_eq!(
            reject.code,
            SpokeRejectCode::IdempotencyConflict,
            "mismatched request with a reused key must conflict: {reject:?}"
        );
    }
    assert_eq!(
        reasoner.calls(),
        calls_after_first,
        "conflicts must make zero extra provider calls"
    );
    assert_eq!(
        live_entry_ids(&ok(handle.knowledge_list().await)),
        live_after_first
    );
    assert_eq!(
        ok(handle
            .knowledge_list_retired(NonZeroU32::new(16).unwrap(), None)
            .await)
        .entries
        .len(),
        retired_after_first
    );
    assert!(ok(handle.cognition_read().await).is_none());
}

// ---------------------------------------------------------------------------
// 9. Revoked grants refuse and ReadOnly returns READ_ONLY_SECONDARY
// ---------------------------------------------------------------------------

#[tokio::test]
async fn revoked_grants_refuse_and_read_only_returns_read_only_secondary() {
    let fixture = load_fixture();
    let distill_case = case(&fixture, "case_distill_backup");

    for missing_cap in ["recall", "knowledge_read", "knowledge_write"] {
        let (_dir, _db, store, space_id, seed_map) = seeded_store(&fixture, None).await;
        let mind_id = MindId::new(space_id.clone());
        let owner = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await);
        let keep_caps: Vec<&str> = ["recall", "knowledge_read", "knowledge_write"]
            .into_iter()
            .filter(|cap| *cap != missing_cap)
            .collect();
        let grant_req = |caps: &[&str], key: &str| -> MemoryGrantsGrantRequest {
            serde_json::from_value(json!({
                "space_id": space_id,
                "principal_id": AGENT,
                "capabilities": caps,
                "context_ids": [],
                "shared_access": true,
                "idempotency_key": key,
            }))
            .expect("grant request")
        };
        ok(owner
            .issue_grant(&grant_req(
                &keep_caps,
                &format!("consolidate-grant-keep-{missing_cap}"),
            ))
            .await);
        let temp_grant = value_of!(&ok(owner
            .issue_grant(&grant_req(
                &[missing_cap],
                &format!("consolidate-grant-temp-{missing_cap}"),
            ))
            .await));
        let grant_id = temp_grant["result"]["grant_id"]
            .as_str()
            .expect("grant_id")
            .to_owned();

        let reply = items_reply(vec![distill_reply_item(distill_case, &seed_map)]);
        let reasoner = Arc::new(ConsolidateReasoner::new(reply));
        let embedder = Arc::new(ConceptEmbedder::from_fixture(&fixture));
        let agent = ok(Mind::open(&store, &CallerId::new(AGENT), &mind_id).await).with_providers(
            MindProviders {
                embedder: Some(embedder.clone() as Arc<dyn Embedder>),
                reasoner: Some(reasoner.clone()),
                ..MindProviders::default()
            },
        );
        let revoke: MemoryGrantsRevokeRequest = serde_json::from_value(json!({
            "space_id": space_id,
            "grant_id": grant_id,
            "expected_revision": 1,
            "idempotency_key": format!("consolidate-grant-revoke-{missing_cap}"),
        }))
        .expect("revoke request");
        ok(owner.revoke_grant(&revoke).await);
        let before_live = live_entry_ids(&ok(owner.knowledge_list().await));

        let reject = reject_of(
            agent
                .consolidate(&consolidate_request(
                    SUBJECT,
                    None,
                    32,
                    ConsolidateTarget::Both,
                    &format!("consolidate-revoked-{missing_cap}"),
                ))
                .await,
        );
        assert!(
            matches!(
                reject.code,
                SpokeRejectCode::NotAuthorized | SpokeRejectCode::NotFound
            ),
            "revoking {missing_cap} must refuse authorization: {reject:?}"
        );
        assert_eq!(
            reasoner.calls(),
            0,
            "revoking {missing_cap} must refuse before any provider call"
        );
        assert_eq!(
            embedder.calls(),
            0,
            "revoking {missing_cap} must refuse before the embedder runs"
        );
        assert_no_knowledge_or_cognition_writes(&owner, &before_live).await;
    }

    // ReadOnly store refuses consolidate with READ_ONLY_SECONDARY before provider calls.
    let (_dir, db_path, store, space_id, seed_map) = seeded_store(&fixture, None).await;
    let mind_id = MindId::new(space_id.clone());
    let owner = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await);
    let before_live = live_entry_ids(&ok(owner.knowledge_list().await));
    let reasoner = Arc::new(ConsolidateReasoner::new(items_reply(vec![
        distill_reply_item(distill_case, &seed_map),
    ])));
    let ro_store = MindStore::open_read_only(&db_path)
        .await
        .expect("open read-only store");
    assert_eq!(ro_store.access_mode(), AccessMode::ReadOnly);
    let ro = ok(Mind::open(&ro_store, &CallerId::new(OWNER), &mind_id).await).with_providers(
        MindProviders {
            reasoner: Some(reasoner.clone()),
            ..MindProviders::default()
        },
    );
    let reject = reject_of(
        ro.consolidate(&consolidate_request(
            SUBJECT,
            None,
            32,
            ConsolidateTarget::Both,
            "consolidate-read-only-1",
        ))
        .await,
    );
    assert_eq!(
        details_str(&reject, "reason").as_deref(),
        Some(READ_ONLY_SECONDARY),
        "ReadOnly consolidate must refuse READ_ONLY_SECONDARY: {reject:?}"
    );
    assert_eq!(
        reasoner.calls(),
        0,
        "ReadOnly refusal must precede provider calls"
    );
    assert_no_knowledge_or_cognition_writes(&owner, &before_live).await;
}

// ---------------------------------------------------------------------------
// 10. Reads remain pure
// ---------------------------------------------------------------------------

#[tokio::test]
async fn reads_remain_pure() {
    let fixture = load_fixture();
    let embedder: Arc<dyn Embedder> = Arc::new(ConceptEmbedder::from_fixture(&fixture));
    let (_dir, store, repos, principal, space_id, seed_map) =
        seeded_authenticated_store(&fixture, Some(embedder.clone())).await;
    let handle = ok(Mind::open_authenticated(&store, principal, &space_id, &repos).await);
    let carrier_id = handle.carrier_entry_id().to_owned();
    let distill_case = case(&fixture, "case_distill_backup");
    let cognition_case = case(&fixture, "case_append_cognition_backup");
    let reply = items_reply(vec![
        distill_reply_item(distill_case, &seed_map),
        cognition_reply_item(
            cognition_case,
            &seed_map,
            &carrier_id,
            &space_id,
            "cog_never_written_by_reads",
        ),
    ]);
    let reasoner = Arc::new(ConsolidateReasoner::new(reply));
    let handle = handle.with_providers(MindProviders {
        embedder: Some(embedder),
        reasoner: Some(reasoner.clone()),
        ..MindProviders::default()
    });
    let before_live = live_entry_ids(&ok(handle.knowledge_list().await));
    assert!(ok(handle.cognition_read().await).is_none());

    let selection = json!({ "mode": "subject_all" });
    let recall = Recall {
        subject: SUBJECT,
        selection: &selection,
        max_items: 32,
        max_bytes: None,
        query: None,
        cursor: None,
    };
    let recalled = value_of!(&ok(handle.recall(&recall).await));
    assert!(
        !recalled["records"].as_array().expect("records").is_empty(),
        "seeded records are recallable"
    );
    let _ = ok(handle
        .recall_context(&recall, NonZeroUsize::new(512).unwrap())
        .await);
    let _ = ok(handle.search("staging database backups", 10).await);
    let _ = ok(handle
        .assemble_frame(json!({
            "mind_id": space_id,
            "memory": {
                "space_id": space_id,
                "subject_id": SUBJECT,
                "selection": { "mode": "subject_all" },
                "budget": { "max_items": 10 },
            },
            "counterparty_id": "counterparty_eval",
            "scene_ctx": "eval",
            "collection": handle.row().knowledge.collection.as_str(),
            "retrieval": { "text": "staging database backups", "k": 4, "per_document_cap": 4 },
            "budget": 1024,
            "min_reserve": 0,
            "now": "2026-12-31T00:00:00Z",
        }))
        .await);
    let _ = ok(handle.cognition_read().await);

    assert_eq!(
        reasoner.calls(),
        0,
        "reads must never invoke the consolidation reasoner"
    );
    assert_no_knowledge_or_cognition_writes(&handle, &before_live).await;
}

// ---------------------------------------------------------------------------
// 11. Lexical degrade without embedder and embeddings unavailable
// ---------------------------------------------------------------------------

#[tokio::test]
async fn lexical_degrade_without_embedder_and_embeddings_unavailable() {
    let fixture = load_fixture();
    let backup_seeds: Vec<&SeedRecord> = fixture
        .seed_records
        .iter()
        .filter(|seed| seed.cluster == "backup")
        .collect();
    let arms: [(&str, Option<Arc<dyn Embedder>>); 2] = [
        ("no-embedder", None),
        (
            "embeddings-unavailable",
            Some(Arc::new(UnavailableEmbedder::new()) as Arc<dyn Embedder>),
        ),
    ];
    for (label, embedder) in arms {
        let (_dir, _db, store, space_id, seed_map) = seeded_store(&fixture, None).await;
        let mind_id = MindId::new(space_id.clone());
        let base = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await);
        let carrier_id = base.carrier_entry_id().to_owned();
        let distill_case = case(&fixture, "case_distill_backup");
        let cognition_case = case(&fixture, "case_append_cognition_backup");
        let reply = items_reply(vec![
            distill_reply_item(distill_case, &seed_map),
            cognition_reply_item(
                cognition_case,
                &seed_map,
                &carrier_id,
                &space_id,
                "cog_degraded_backup",
            ),
        ]);
        let reasoner = Arc::new(ConsolidateReasoner::new(reply));
        let handle = base.with_providers(MindProviders {
            embedder,
            reasoner: Some(reasoner.clone()),
            ..MindProviders::default()
        });
        let key = format!("consolidate-degrade-{label}");
        let request = consolidate_request(SUBJECT, None, 32, ConsolidateTarget::Both, &key);
        let report = ok(handle.consolidate(&request).await);
        assert!(
            !report.replayed,
            "{label}: fresh consolidation is not a replay"
        );
        assert!(
            !report.settled_knowledge_ids.is_empty(),
            "{label}: lexical/recency degradation still completes consolidation"
        );
        assert_eq!(
            reasoner.calls(),
            1,
            "{label}: reasoner must be called exactly once"
        );
        let payload = reasoner.last_user_payload();
        for seed in &backup_seeds {
            assert!(
                payload.contains(&seed.text),
                "{label}: reasoner payload missing seed text {}",
                seed.id
            );
            assert!(
                payload.contains(&seed_map[&seed.id]),
                "{label}: reasoner payload missing record id for {}",
                seed.id
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 12. max_records bounds and target restriction
// ---------------------------------------------------------------------------

#[tokio::test]
async fn max_records_bounds_and_target_restriction() {
    let fixture = load_fixture();
    let (_dir, _db, store, space_id, seed_map) = seeded_store(&fixture, None).await;
    let mind_id = MindId::new(space_id.clone());
    let base = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await);
    let carrier_id = base.carrier_entry_id().to_owned();
    let distill_case = case(&fixture, "case_distill_backup");
    let cognition_case = case(&fixture, "case_append_cognition_backup");
    let full_reply = items_reply(vec![
        distill_reply_item(distill_case, &seed_map),
        cognition_reply_item(
            cognition_case,
            &seed_map,
            &carrier_id,
            &space_id,
            "cog_bounds_backup",
        ),
    ]);
    let reasoner = Arc::new(ConsolidateReasoner::new(full_reply));
    let handle = base.with_providers(MindProviders {
        reasoner: Some(reasoner.clone()),
        ..MindProviders::default()
    });
    let before_live = live_entry_ids(&ok(handle.knowledge_list().await));

    for bad_max in [0usize, 257usize] {
        let reject = reject_of(
            handle
                .consolidate(&consolidate_request(
                    SUBJECT,
                    None,
                    bad_max,
                    ConsolidateTarget::Both,
                    &format!("consolidate-max-{bad_max}"),
                ))
                .await,
        );
        assert_eq!(
            reject.code,
            SpokeRejectCode::InvalidInput,
            "max_records {bad_max} must refuse INVALID_INPUT: {reject:?}"
        );
    }
    assert_eq!(
        reasoner.calls(),
        0,
        "max_records validation must precede provider calls"
    );
    assert_no_knowledge_or_cognition_writes(&handle, &before_live).await;

    // target Knowledge must fail closed on an append_cognition proposal.
    let cognition_only = items_reply(vec![cognition_reply_item(
        cognition_case,
        &seed_map,
        &carrier_id,
        &space_id,
        "cog_target_mismatch",
    )]);
    let knowledge_reasoner = Arc::new(ConsolidateReasoner::new(cognition_only));
    let knowledge_handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await)
        .with_providers(MindProviders {
            reasoner: Some(knowledge_reasoner),
            ..MindProviders::default()
        });
    let reject = reject_of(
        knowledge_handle
            .consolidate(&consolidate_request(
                SUBJECT,
                None,
                32,
                ConsolidateTarget::Knowledge,
                "consolidate-target-knowledge-1",
            ))
            .await,
    );
    assert!(
        matches!(
            reject.code,
            SpokeRejectCode::InvalidInput | SpokeRejectCode::InternalError
        ),
        "target Knowledge with cognition action must fail closed: {reject:?}"
    );
    assert_no_knowledge_or_cognition_writes(&handle, &before_live).await;

    // target Cognition must fail closed on a distill_knowledge proposal.
    let distill_only = items_reply(vec![distill_reply_item(distill_case, &seed_map)]);
    let cognition_reasoner = Arc::new(ConsolidateReasoner::new(distill_only));
    let cognition_handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await)
        .with_providers(MindProviders {
            reasoner: Some(cognition_reasoner),
            ..MindProviders::default()
        });
    let reject = reject_of(
        cognition_handle
            .consolidate(&consolidate_request(
                SUBJECT,
                None,
                32,
                ConsolidateTarget::Cognition,
                "consolidate-target-cognition-1",
            ))
            .await,
    );
    assert!(
        matches!(
            reject.code,
            SpokeRejectCode::InvalidInput | SpokeRejectCode::InternalError
        ),
        "target Cognition with distillation action must fail closed: {reject:?}"
    );
    assert_no_knowledge_or_cognition_writes(&handle, &before_live).await;
}

// ---------------------------------------------------------------------------
// 13. Stale carrier revision refuses cognition append (CAS)
// ---------------------------------------------------------------------------

struct StaleCarrierReasoner {
    db_path: PathBuf,
    mind_id: MindId,
    space_id: String,
    carrier_id: String,
    evidence_ids: Vec<String>,
    reply: Value,
    calls: AtomicUsize,
    appended: Mutex<Option<CognitionAppendOutcome>>,
}

impl StaleCarrierReasoner {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Reasoner for StaleCarrierReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(
            request.task_kind,
            CognitiveTaskKind::Consolidate,
            "consolidate must dispatch CognitiveTaskKind::Consolidate"
        );
        let shared_store = MindStore::open_with_mode(&self.db_path, OpenMode::Auto)
            .await
            .expect("open shared store");
        assert_eq!(shared_store.access_mode(), AccessMode::SharedSqlite);
        let shared = ok(Mind::open(&shared_store, &CallerId::new(OWNER), &self.mind_id).await);
        let current = ok(shared.knowledge_get(&self.carrier_id, None).await)
            .revision
            .expect("carrier holds an assigned revision");
        let record = belief_record(
            &self.carrier_id,
            &self.space_id,
            "cog_out_of_band_stale",
            &self.evidence_ids,
            "Out-of-band cognition appended while the reasoner runs.",
        );
        let outcome = ok(shared
            .cognition_append(CognitionAppendRequest {
                record,
                expected_carrier_revision: current,
                idempotency_key: "consolidate-stale-out-of-band-1".to_owned(),
            })
            .await);
        *self.appended.lock().expect("append lock") = Some(outcome);
        Ok(self.reply.clone())
    }
}

#[tokio::test]
async fn stale_carrier_revision_refuses_cognition_append() {
    let fixture = load_fixture();
    let (_dir, db_path, store, space_id, seed_map) = seeded_store(&fixture, None).await;
    let mind_id = MindId::new(space_id.clone());
    let base = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await);
    let carrier_id = base.carrier_entry_id().to_owned();
    let cognition_case = case(&fixture, "case_append_cognition_backup");
    let evidence_ids = cited_record_ids(cognition_case, &seed_map);
    let reply = items_reply(vec![cognition_reply_item(
        cognition_case,
        &seed_map,
        &carrier_id,
        &space_id,
        "cog_consolidate_stale",
    )]);
    let reasoner = Arc::new(StaleCarrierReasoner {
        db_path,
        mind_id,
        space_id,
        carrier_id,
        evidence_ids,
        reply,
        calls: AtomicUsize::new(0),
        appended: Mutex::new(None),
    });
    let handle = base.with_providers(MindProviders {
        reasoner: Some(reasoner.clone()),
        ..MindProviders::default()
    });
    let before_live = live_entry_ids(&ok(handle.knowledge_list().await));

    let reject = match handle
        .consolidate(&consolidate_request(
            SUBJECT,
            None,
            32,
            ConsolidateTarget::Both,
            "consolidate-stale-carrier-1",
        ))
        .await
    {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(report) => {
            panic!("stale carrier revision must be refused, got report: {report:?}")
        }
    };
    assert_eq!(
        reject.code,
        SpokeRejectCode::StoredRevisionStale,
        "stale carrier revision must refuse STORED_REVISION_STALE: {reject:?}"
    );
    assert_eq!(reasoner.calls(), 1, "reasoner must run once");
    assert!(
        reasoner.appended.lock().expect("append lock").is_some(),
        "the out-of-band append committed at the observed carrier revision"
    );
    assert_eq!(
        live_entry_ids(&ok(handle.knowledge_list().await)),
        before_live,
        "a stale-CAS refusal must write no knowledge entries"
    );
    let cognition = ok(handle.cognition_read().await).expect("out-of-band cognition is present");
    let record_ids: BTreeSet<String> = cognition
        .records
        .iter()
        .filter_map(|record| record["record_id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        record_ids,
        BTreeSet::from(["cog_out_of_band_stale".to_owned()]),
        "only the out-of-band cognition record may remain"
    );
}

// ---------------------------------------------------------------------------
// 14. Cross-subject scope isolation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cross_scope_isolation_between_subjects() {
    let fixture = load_fixture();
    let (_dir, _db, store, space_id, seed_map) = seeded_store(&fixture, None).await;
    let mind_id = MindId::new(space_id.clone());
    let journal = _dir.path().join("journal");
    std::fs::create_dir_all(&journal).expect("the journal root");
    let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await)
        .with_journal_publisher(journal_dir(&journal));
    let ensure_alt: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT_ALT,
    }))
    .expect("ensure alt subject");
    ok(handle.ensure_subject(&ensure_alt).await);
    let alt_text = "Alt subject keeps its own release checklist for the staging cluster.";
    let alt_create: MemoryRecordsCreateRequest = serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT_ALT,
        "kind": "fact",
        "content": { "text": alt_text },
        "scope": { "visibility": "shared" },
        "idempotency_key": "consolidate-alt-seed-1",
    }))
    .expect("alt record create");
    let alt_record_id = value_of!(&ok(handle.create_record(&alt_create).await))["result"]
        ["record_id"]
        .as_str()
        .expect("alt record id")
        .to_owned();

    let selection = json!({ "mode": "subject_all" });
    let recall_subject = Recall {
        subject: SUBJECT,
        selection: &selection,
        max_items: 32,
        max_bytes: None,
        query: None,
        cursor: None,
    };
    let subject_before = value_of!(&ok(handle.recall(&recall_subject).await))["records"].clone();
    let foreign_id = seed_map["seed_backup_01"].clone();
    let bad_reply = items_reply(vec![json!({
        "action": "distill_knowledge",
        "canonical_name": "Foreign subject leak",
        "summary": "Cross-subject citations must never be admitted.",
        "entry_type": "fact",
        "cited_record_ids": [foreign_id],
    })]);
    let bad_reasoner = Arc::new(ConsolidateReasoner::new(bad_reply));
    let bad_handle = handle.with_providers(MindProviders {
        reasoner: Some(bad_reasoner.clone()),
        ..MindProviders::default()
    });
    let before_live = live_entry_ids(&ok(bad_handle.knowledge_list().await));

    let reject = reject_of(
        bad_handle
            .consolidate(&consolidate_request(
                SUBJECT_ALT,
                None,
                32,
                ConsolidateTarget::Both,
                "consolidate-cross-scope-bad-1",
            ))
            .await,
    );
    assert_invalid_reasoner_output(&reject);
    assert_no_knowledge_or_cognition_writes(&bad_handle, &before_live).await;
    let payload = bad_reasoner.last_user_payload();
    assert!(
        payload.contains(&alt_record_id) && payload.contains(alt_text),
        "the reasoner payload must carry the admitted alt-subject record"
    );
    for seed in &fixture.seed_records {
        assert!(
            !payload.contains(&seed_map[&seed.id]),
            "reasoner payload leaked a {SUBJECT} record id for {}",
            seed.id
        );
        assert!(
            !payload.contains(&seed.text),
            "reasoner payload leaked a {SUBJECT} record text for {}",
            seed.id
        );
    }

    let good_reply = items_reply(vec![json!({
        "action": "distill_knowledge",
        "canonical_name": "Alt subject release checklist",
        "summary": alt_text,
        "entry_type": "fact",
        "cited_record_ids": [alt_record_id],
    })]);
    let good_reasoner = Arc::new(ConsolidateReasoner::new(good_reply));
    let good_handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
        MindProviders {
            reasoner: Some(good_reasoner.clone()),
            ..MindProviders::default()
        },
    );
    let report = ok(good_handle
        .consolidate(&consolidate_request(
            SUBJECT_ALT,
            None,
            32,
            ConsolidateTarget::Both,
            "consolidate-cross-scope-good-1",
        ))
        .await);
    assert_eq!(good_reasoner.calls(), 1);
    assert_eq!(report.settled_knowledge_ids.len(), 1);
    let new_entry_id = report.settled_knowledge_ids[0].clone();
    let knowledge = ok(good_handle.knowledge_list().await);
    let new_entry = knowledge
        .iter()
        .find(|entry| entry.entry_id == new_entry_id)
        .expect("distilled alt knowledge entry is live");
    let value = entry_value(new_entry);
    let cited: Vec<String> = value["extensions"]["mindcore"]["consolidated_from_record_ids"]
        .as_array()
        .expect("consolidated_from_record_ids array")
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    assert_eq!(cited, vec![alt_record_id]);
    let subject_after =
        value_of!(&ok(good_handle.recall(&recall_subject).await))["records"].clone();
    assert_eq!(
        subject_after, subject_before,
        "{SUBJECT} records must remain unchanged by an alt-subject consolidation"
    );
}

// ---------------------------------------------------------------------------
// 15. SharedSqlite consolidation without a journal publisher
// ---------------------------------------------------------------------------

#[tokio::test]
async fn shared_sqlite_consolidate_without_publisher() {
    let fixture = load_fixture();
    let (_dir, db_path, _store, space_id, seed_map) = seeded_store(&fixture, None).await;
    let shared_store = MindStore::open_with_mode(&db_path, OpenMode::Auto)
        .await
        .expect("open shared store");
    assert_eq!(shared_store.access_mode(), AccessMode::SharedSqlite);
    let mind_id = MindId::new(space_id.clone());
    let base = ok(Mind::open(&shared_store, &CallerId::new(OWNER), &mind_id).await);
    let carrier_id = base.carrier_entry_id().to_owned();
    let distill_case = case(&fixture, "case_distill_backup");
    let cognition_case = case(&fixture, "case_append_cognition_backup");
    let cognition_reply = items_reply(vec![cognition_reply_item(
        cognition_case,
        &seed_map,
        &carrier_id,
        &space_id,
        "cog_shared_sqlite",
    )]);
    let distill_reply = items_reply(vec![distill_reply_item(distill_case, &seed_map)]);

    // Publisher-less SharedSqlite settles Cognition (cognition_append's SQLite guard).
    let cognition_reasoner = Arc::new(ConsolidateReasoner::new(cognition_reply.clone()));
    let cognition_handle = ok(Mind::open(&shared_store, &CallerId::new(OWNER), &mind_id).await)
        .with_providers(MindProviders {
            reasoner: Some(cognition_reasoner.clone()),
            ..MindProviders::default()
        });
    let report = ok(cognition_handle
        .consolidate(&consolidate_request(
            SUBJECT,
            None,
            32,
            ConsolidateTarget::Cognition,
            "consolidate-shared-sqlite-cognition-1",
        ))
        .await);
    assert!(
        !report.replayed,
        "fresh SharedSqlite Cognition consolidation is not a replay"
    );
    assert!(
        !report.settled_cognition_ids.is_empty(),
        "SharedSqlite consolidation settles cognition without a publisher"
    );
    assert_eq!(
        cognition_reasoner.calls(),
        1,
        "reasoner must be called exactly once"
    );

    // Publisher-less SharedSqlite refuses Knowledge and Both before any provider call
    // (knowledge_put/knowledge_supersede's exclusive-writer guard).
    for target in [ConsolidateTarget::Knowledge, ConsolidateTarget::Both] {
        let reasoner = Arc::new(ConsolidateReasoner::new(distill_reply.clone()));
        let embedder = Arc::new(ConceptEmbedder::from_fixture(&fixture));
        let handle = ok(Mind::open(&shared_store, &CallerId::new(OWNER), &mind_id).await)
            .with_providers(MindProviders {
                embedder: Some(embedder.clone() as Arc<dyn Embedder>),
                reasoner: Some(reasoner.clone()),
                ..MindProviders::default()
            });
        let reject = reject_of(
            handle
                .consolidate(&consolidate_request(
                    SUBJECT,
                    None,
                    32,
                    target,
                    &format!("consolidate-shared-sqlite-{target:?}-1"),
                ))
                .await,
        );
        assert_eq!(
            details_str(&reject, "reason").as_deref(),
            Some(READ_ONLY_SECONDARY),
            "publisher-less SharedSqlite {target:?} must refuse READ_ONLY_SECONDARY: {reject:?}"
        );
        assert_eq!(
            reasoner.calls(),
            0,
            "SharedSqlite {target:?} refusal must precede provider calls"
        );
        assert_eq!(
            embedder.calls(),
            0,
            "SharedSqlite {target:?} refusal must precede embedder calls"
        );
    }

    // ReadOnly refuses every target before any provider call.
    let ro_store = MindStore::open_read_only(&db_path)
        .await
        .expect("open read-only store");
    assert_eq!(ro_store.access_mode(), AccessMode::ReadOnly);
    for (target, reply) in [
        (ConsolidateTarget::Knowledge, distill_reply.clone()),
        (ConsolidateTarget::Cognition, cognition_reply.clone()),
        (ConsolidateTarget::Both, distill_reply.clone()),
    ] {
        let reasoner = Arc::new(ConsolidateReasoner::new(reply));
        let embedder = Arc::new(ConceptEmbedder::from_fixture(&fixture));
        let handle = ok(Mind::open(&ro_store, &CallerId::new(OWNER), &mind_id).await)
            .with_providers(MindProviders {
                embedder: Some(embedder.clone() as Arc<dyn Embedder>),
                reasoner: Some(reasoner.clone()),
                ..MindProviders::default()
            });
        let reject = reject_of(
            handle
                .consolidate(&consolidate_request(
                    SUBJECT,
                    None,
                    32,
                    target,
                    &format!("consolidate-read-only-{target:?}-1"),
                ))
                .await,
        );
        assert_eq!(
            details_str(&reject, "reason").as_deref(),
            Some(READ_ONLY_SECONDARY),
            "ReadOnly {target:?} must refuse READ_ONLY_SECONDARY: {reject:?}"
        );
        assert_eq!(
            reasoner.calls(),
            0,
            "ReadOnly {target:?} refusal must precede provider calls"
        );
        assert_eq!(
            embedder.calls(),
            0,
            "ReadOnly {target:?} refusal must precede embedder calls"
        );
    }
}

#[tokio::test]
async fn publisher_bound_consolidate_refuses_shared_sqlite_and_read_only() {
    let fixture = load_fixture();
    let (dir, db_path, _writer, space_id, seed_map) = seeded_store(&fixture, None).await;
    let mind_id = MindId::new(space_id.clone());
    let base = ok(Mind::open(
        &MindStore::open_with_mode(&db_path, OpenMode::Auto)
            .await
            .expect("open shared store"),
        &CallerId::new(OWNER),
        &mind_id,
    )
    .await);
    let carrier_id = base.carrier_entry_id().to_owned();
    let distill_case = case(&fixture, "case_distill_backup");
    let cognition_case = case(&fixture, "case_append_cognition_backup");
    let distill_reply = items_reply(vec![distill_reply_item(distill_case, &seed_map)]);
    let cognition_reply = items_reply(vec![cognition_reply_item(
        cognition_case,
        &seed_map,
        &carrier_id,
        &space_id,
        "cog_publisher_bound_refusal",
    )]);
    let journal = dir.path().join("journal");

    // A publisher-bound handle requires the exclusive ReadWrite writer lock: a SharedSqlite
    // secondary store refuses every target before any provider call.
    let shared_store = MindStore::open_with_mode(&db_path, OpenMode::Auto)
        .await
        .expect("open shared store");
    assert_eq!(shared_store.access_mode(), AccessMode::SharedSqlite);
    for (target, reply) in [
        (ConsolidateTarget::Both, distill_reply.clone()),
        (ConsolidateTarget::Cognition, cognition_reply.clone()),
    ] {
        let reasoner = Arc::new(ConsolidateReasoner::new(reply));
        let embedder = Arc::new(ConceptEmbedder::from_fixture(&fixture));
        let handle = ok(Mind::open(&shared_store, &CallerId::new(OWNER), &mind_id).await)
            .with_journal_publisher(journal_dir(&journal))
            .with_providers(MindProviders {
                embedder: Some(embedder.clone() as Arc<dyn Embedder>),
                reasoner: Some(reasoner.clone()),
                ..MindProviders::default()
            });
        let reject = reject_of(
            handle
                .consolidate(&consolidate_request(
                    SUBJECT,
                    None,
                    32,
                    target,
                    &format!("consolidate-publisher-bound-shared-{target:?}-1"),
                ))
                .await,
        );
        assert_eq!(
            details_str(&reject, "reason").as_deref(),
            Some(READ_ONLY_SECONDARY),
            "publisher-bound SharedSqlite {target:?} must refuse READ_ONLY_SECONDARY: {reject:?}"
        );
        assert_eq!(
            reasoner.calls(),
            0,
            "publisher-bound SharedSqlite {target:?} refusal must precede provider calls"
        );
        assert_eq!(
            embedder.calls(),
            0,
            "publisher-bound SharedSqlite {target:?} refusal must precede embedder calls"
        );
    }

    // The same bound-publisher requirement refuses a ReadOnly store before any provider call.
    let ro_store = MindStore::open_read_only(&db_path)
        .await
        .expect("open read-only store");
    assert_eq!(ro_store.access_mode(), AccessMode::ReadOnly);
    for (target, reply) in [
        (ConsolidateTarget::Both, distill_reply),
        (ConsolidateTarget::Cognition, cognition_reply),
    ] {
        let reasoner = Arc::new(ConsolidateReasoner::new(reply));
        let embedder = Arc::new(ConceptEmbedder::from_fixture(&fixture));
        let handle = ok(Mind::open(&ro_store, &CallerId::new(OWNER), &mind_id).await)
            .with_journal_publisher(journal_dir(&journal))
            .with_providers(MindProviders {
                embedder: Some(embedder.clone() as Arc<dyn Embedder>),
                reasoner: Some(reasoner.clone()),
                ..MindProviders::default()
            });
        let reject = reject_of(
            handle
                .consolidate(&consolidate_request(
                    SUBJECT,
                    None,
                    32,
                    target,
                    &format!("consolidate-publisher-bound-ro-{target:?}-1"),
                ))
                .await,
        );
        assert_eq!(
            details_str(&reject, "reason").as_deref(),
            Some(READ_ONLY_SECONDARY),
            "publisher-bound ReadOnly {target:?} must refuse READ_ONLY_SECONDARY: {reject:?}"
        );
        assert_eq!(
            reasoner.calls(),
            0,
            "publisher-bound ReadOnly {target:?} refusal must precede provider calls"
        );
        assert_eq!(
            embedder.calls(),
            0,
            "publisher-bound ReadOnly {target:?} refusal must precede embedder calls"
        );
    }
}

// ---------------------------------------------------------------------------
// 16. Partial-success same-key retry replays the committed cognition leg
// ---------------------------------------------------------------------------

/// Concept-space embedder that, on the first single-text batch (the distilled entry's post-write
/// auto-fill), appends an out-of-band cognition record through a shared-SQLite handle so the
/// next cognition item's CAS observes a stale carrier revision.
struct CarrierBumpingEmbedder {
    concept: ConceptEmbedder,
    db_path: PathBuf,
    mind_id: MindId,
    space_id: String,
    carrier_id: String,
    evidence_ids: Vec<String>,
    bumped: AtomicUsize,
}

impl CarrierBumpingEmbedder {
    fn from_fixture(
        fixture: &EvalFixture,
        db_path: PathBuf,
        mind_id: MindId,
        space_id: String,
        carrier_id: String,
        evidence_ids: Vec<String>,
    ) -> Self {
        Self {
            concept: ConceptEmbedder::from_fixture(fixture),
            db_path,
            mind_id,
            space_id,
            carrier_id,
            evidence_ids,
            bumped: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl Embedder for CarrierBumpingEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.concept.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        let vectors: Vec<Vec<f32>> = texts.iter().map(|t| self.concept.embed_text(t)).collect();
        if texts.len() == 1 && self.bumped.swap(1, Ordering::SeqCst) == 0 {
            let shared_store = MindStore::open_with_mode(&self.db_path, OpenMode::Auto)
                .await
                .expect("open shared store");
            assert_eq!(shared_store.access_mode(), AccessMode::SharedSqlite);
            let shared = ok(Mind::open(&shared_store, &CallerId::new(OWNER), &self.mind_id).await);
            let current = ok(shared.knowledge_get(&self.carrier_id, None).await)
                .revision
                .expect("carrier carries a revision");
            let record = belief_record(
                &self.carrier_id,
                &self.space_id,
                "cog_partial_out_of_band",
                &self.evidence_ids,
                "Out-of-band cognition appended during settlement.",
            );
            ok(shared
                .cognition_append(CognitionAppendRequest {
                    record,
                    expected_carrier_revision: current,
                    idempotency_key: "consolidate-partial-out-of-band-1".to_owned(),
                })
                .await);
        }
        Ok(vectors)
    }
}

#[tokio::test]
async fn partial_success_same_key_retry_replays_cleanly() {
    let fixture = load_fixture();
    let (_dir, db_path, store, space_id, seed_map) = seeded_store(&fixture, None).await;
    let mind_id = MindId::new(space_id.clone());
    let base = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await);
    let carrier_id = base.carrier_entry_id().to_owned();
    let before_live = live_entry_ids(&ok(base.knowledge_list().await));
    let distill_case = case(&fixture, "case_distill_deploy");
    let cognition_case = case(&fixture, "case_append_cognition_backup");
    let reply = items_reply(vec![
        cognition_reply_item(
            cognition_case,
            &seed_map,
            &carrier_id,
            &space_id,
            "cog_partial_first",
        ),
        distill_reply_item(distill_case, &seed_map),
        cognition_reply_item(
            cognition_case,
            &seed_map,
            &carrier_id,
            &space_id,
            "cog_partial_second",
        ),
    ]);
    let changed_reply = items_reply(vec![
        cognition_reply_item(
            cognition_case,
            &seed_map,
            &carrier_id,
            &space_id,
            "cog_partial_first_changed",
        ),
        distill_reply_item(distill_case, &seed_map),
        cognition_reply_item(
            cognition_case,
            &seed_map,
            &carrier_id,
            &space_id,
            "cog_partial_second",
        ),
    ]);
    let evidence_ids = cited_record_ids(cognition_case, &seed_map);
    let embedder = Arc::new(CarrierBumpingEmbedder::from_fixture(
        &fixture,
        db_path,
        mind_id.clone(),
        space_id.clone(),
        carrier_id,
        evidence_ids,
    ));
    let key = "consolidate-partial-retry-1";
    let request = consolidate_request(SUBJECT, None, 32, ConsolidateTarget::Both, key);
    let reasoner = Arc::new(ConsolidateReasoner::new(reply.clone()));
    let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
        MindProviders {
            embedder: Some(embedder.clone() as Arc<dyn Embedder>),
            reasoner: Some(reasoner.clone()),
            ..MindProviders::default()
        },
    );

    // First call settles the append_cognition item, then fails the later cognition item stale
    // because the out-of-band carrier bump moved the revision; no top-level receipt commits.
    let reject = reject_of(handle.consolidate(&request).await);
    assert_eq!(
        reject.code,
        SpokeRejectCode::StoredRevisionStale,
        "the later cognition item must fail its stale carrier CAS: {reject:?}"
    );
    assert_eq!(reasoner.calls(), 1, "reasoner must run once");
    let mut records_after_first: Vec<String> = ok(handle.cognition_read().await)
        .expect("cognition present after partial settlement")
        .records
        .iter()
        .filter_map(|record| record["record_id"].as_str().map(str::to_owned))
        .collect();
    records_after_first.sort();
    assert_eq!(
        records_after_first,
        vec![
            "cog_partial_first".to_owned(),
            "cog_partial_out_of_band".to_owned()
        ],
        "only the first cognition item and the out-of-band bump committed before the later item failed"
    );
    let live_after_first = live_entry_ids(&ok(handle.knowledge_list().await));
    assert_eq!(
        live_after_first.len(),
        before_live.len() + 1,
        "the distilled knowledge item committed before the later item failed"
    );

    // A changed Reasoner output under the same key fails closed with IDEMPOTENCY_CONFLICT
    // (and proves the top-level receipt is absent: a matching request would otherwise replay).
    let changed_reasoner = Arc::new(ConsolidateReasoner::new(changed_reply));
    let changed_handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await)
        .with_providers(MindProviders {
            embedder: Some(embedder.clone() as Arc<dyn Embedder>),
            reasoner: Some(changed_reasoner.clone()),
            ..MindProviders::default()
        });
    let conflict = reject_of(changed_handle.consolidate(&request).await);
    assert_eq!(
        conflict.code,
        SpokeRejectCode::IdempotencyConflict,
        "changed Reasoner output under the same key must fail closed: {conflict:?}"
    );
    assert_eq!(changed_reasoner.calls(), 1, "reasoner must run once");
    let live_after_conflict = live_entry_ids(&ok(changed_handle.knowledge_list().await));
    assert_eq!(
        live_after_conflict, live_after_first,
        "the conflicting retry must write nothing"
    );
    assert_eq!(
        ok(changed_handle.cognition_read().await)
            .expect("cognition present")
            .records
            .len(),
        2,
        "the conflicting retry must append no cognition record"
    );

    // Retrying the same key and request with the same Reasoner output replays the committed
    // cognition item, replays the committed knowledge put, and settles the remaining item.
    let retry_reasoner = Arc::new(ConsolidateReasoner::new(reply));
    let retry_handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await)
        .with_providers(MindProviders {
            embedder: Some(embedder.clone() as Arc<dyn Embedder>),
            reasoner: Some(retry_reasoner.clone()),
            ..MindProviders::default()
        });
    let report = ok(retry_handle.consolidate(&request).await);
    assert!(
        !report.replayed,
        "a retry after a partial failure is a fresh settlement, not a top-level replay"
    );
    assert_eq!(retry_reasoner.calls(), 1, "reasoner must run once");
    assert_eq!(
        report.settled_cognition_ids,
        vec![
            "cog_partial_first".to_owned(),
            "cog_partial_second".to_owned()
        ],
        "the report lists both the replayed and the newly settled cognition ids"
    );
    assert_eq!(
        report.settled_knowledge_ids.len(),
        1,
        "the report lists the replayed knowledge entry"
    );
    assert!(
        matches!(
            &report.items[0],
            ConsolidateItemOutcome::CognitionAppended { record_id, .. }
                if record_id == "cog_partial_first"
        ),
        "the replayed cognition outcome names the committed record"
    );
    assert!(
        matches!(
            &report.items[1],
            ConsolidateItemOutcome::KnowledgeDistilled { .. }
        ),
        "the replayed knowledge item settles in the report"
    );
    assert!(
        matches!(
            &report.items[2],
            ConsolidateItemOutcome::CognitionAppended { record_id, .. }
                if record_id == "cog_partial_second"
        ),
        "the later cognition item settles in the report"
    );
    let live_after_retry = live_entry_ids(&ok(retry_handle.knowledge_list().await));
    assert!(
        live_after_retry.contains(&report.settled_knowledge_ids[0]),
        "the settled knowledge entry is live"
    );
    let records = ok(retry_handle.cognition_read().await)
        .expect("cognition present")
        .records;
    let mut record_ids: Vec<String> = records
        .iter()
        .filter_map(|record| record["record_id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        record_ids
            .iter()
            .filter(|id| *id == "cog_partial_first")
            .count(),
        1,
        "the already-settled cognition record is replayed once, never duplicated"
    );
    record_ids.sort();
    assert_eq!(
        record_ids,
        vec![
            "cog_partial_first".to_owned(),
            "cog_partial_out_of_band".to_owned(),
            "cog_partial_second".to_owned()
        ],
        "only the replayed record, the out-of-band bump and the newly settled record exist"
    );
}

// ---------------------------------------------------------------------------
// 17. Partial-success same-key retry replays the committed supersede leg
// ---------------------------------------------------------------------------

#[tokio::test]
async fn partial_success_same_key_retry_replays_committed_supersede() {
    let fixture = load_fixture();
    let (_dir, db_path, store, space_id, seed_map) = seeded_store(&fixture, None).await;
    let mind_id = MindId::new(space_id.clone());
    let base = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await);
    let carrier_id = base.carrier_entry_id().to_owned();
    let before_live = live_entry_ids(&ok(base.knowledge_list().await));
    assert!(
        before_live.contains("ke_stale_backup_policy"),
        "the stale backup entry starts live"
    );
    let distill_case = case(&fixture, "case_distill_backup");
    let cognition_case = case(&fixture, "case_append_cognition_backup");
    let reply = items_reply(vec![
        distill_reply_item(distill_case, &seed_map),
        cognition_reply_item(
            cognition_case,
            &seed_map,
            &carrier_id,
            &space_id,
            "cog_supersede_retry",
        ),
    ]);
    let mut changed_case = distill_case.clone();
    changed_case.supersedes_entry_id = Some("ke_unrelated_office_policy".to_owned());
    let changed_reply = items_reply(vec![
        distill_reply_item(&changed_case, &seed_map),
        cognition_reply_item(
            cognition_case,
            &seed_map,
            &carrier_id,
            &space_id,
            "cog_supersede_retry",
        ),
    ]);
    let evidence_ids = cited_record_ids(cognition_case, &seed_map);
    let embedder = Arc::new(CarrierBumpingEmbedder::from_fixture(
        &fixture,
        db_path,
        mind_id.clone(),
        space_id.clone(),
        carrier_id,
        evidence_ids,
    ));
    let key = "consolidate-supersede-retry-1";
    let request = consolidate_request(SUBJECT, None, 32, ConsolidateTarget::Both, key);
    let reasoner = Arc::new(ConsolidateReasoner::new(reply.clone()));
    let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
        MindProviders {
            embedder: Some(embedder.clone() as Arc<dyn Embedder>),
            reasoner: Some(reasoner.clone()),
            ..MindProviders::default()
        },
    );

    // First call settles the distill+supersede item, then fails the later cognition item stale
    // because the out-of-band carrier bump during the distilled entry's auto-fill moved the
    // carrier revision; no top-level receipt commits.
    let reject = reject_of(handle.consolidate(&request).await);
    assert_eq!(
        reject.code,
        SpokeRejectCode::StoredRevisionStale,
        "the later cognition item must fail its stale carrier CAS: {reject:?}"
    );
    assert_eq!(reasoner.calls(), 1, "reasoner must run once");
    let live_after_first = live_entry_ids(&ok(handle.knowledge_list().await));
    let new_entry_ids: BTreeSet<String> =
        live_after_first.difference(&before_live).cloned().collect();
    assert_eq!(
        new_entry_ids.len(),
        1,
        "the distilled knowledge entry committed before the later item failed"
    );
    let new_entry_id = new_entry_ids.into_iter().next().expect("new entry id");
    assert!(
        !live_after_first.contains("ke_stale_backup_policy"),
        "the supersede leg retired the stale entry"
    );
    let retired_after_first = ok(handle
        .knowledge_list_retired(NonZeroU32::new(16).unwrap(), None)
        .await)
    .entries;
    assert_eq!(
        retired_after_first.len(),
        1,
        "only the superseded entry is retired"
    );
    assert_eq!(retired_after_first[0].entry_id, "ke_stale_backup_policy");
    assert_eq!(
        retired_after_first[0].superseded_by.as_deref(),
        Some(new_entry_id.as_str()),
        "the retired entry points to the distilled successor"
    );
    let mut records_after_first: Vec<String> = ok(handle.cognition_read().await)
        .expect("cognition present after the out-of-band bump")
        .records
        .iter()
        .filter_map(|record| record["record_id"].as_str().map(str::to_owned))
        .collect();
    records_after_first.sort();
    assert_eq!(
        records_after_first,
        vec!["cog_partial_out_of_band".to_owned()],
        "only the out-of-band bump committed before the later item failed"
    );

    // A changed Reasoner output under the same key fails closed with IDEMPOTENCY_CONFLICT
    // (and proves the top-level receipt is absent: a matching request would otherwise replay).
    let changed_reasoner = Arc::new(ConsolidateReasoner::new(changed_reply));
    let changed_handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await)
        .with_providers(MindProviders {
            embedder: Some(embedder.clone() as Arc<dyn Embedder>),
            reasoner: Some(changed_reasoner.clone()),
            ..MindProviders::default()
        });
    let conflict = reject_of(changed_handle.consolidate(&request).await);
    assert_eq!(
        conflict.code,
        SpokeRejectCode::IdempotencyConflict,
        "changed Reasoner output under the same key must fail closed: {conflict:?}"
    );
    assert_eq!(changed_reasoner.calls(), 1, "reasoner must run once");
    let live_after_conflict = live_entry_ids(&ok(changed_handle.knowledge_list().await));
    assert_eq!(
        live_after_conflict, live_after_first,
        "the conflicting retry must write nothing"
    );
    let retired_after_conflict = ok(changed_handle
        .knowledge_list_retired(NonZeroU32::new(16).unwrap(), None)
        .await)
    .entries;
    assert_eq!(
        retired_after_conflict.len(),
        1,
        "the conflicting retry must retire nothing"
    );
    assert_eq!(
        ok(changed_handle.cognition_read().await)
            .expect("cognition present")
            .records
            .len(),
        1,
        "the conflicting retry must append no cognition record"
    );

    // Retrying the same key and request with the same Reasoner output replays the committed
    // knowledge put and supersede receipts (no knowledge_get on the retired entry) and settles
    // the remaining cognition item.
    let retry_reasoner = Arc::new(ConsolidateReasoner::new(reply));
    let retry_handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await)
        .with_providers(MindProviders {
            embedder: Some(embedder.clone() as Arc<dyn Embedder>),
            reasoner: Some(retry_reasoner.clone()),
            ..MindProviders::default()
        });
    let report = ok(retry_handle.consolidate(&request).await);
    assert!(
        !report.replayed,
        "a retry after a partial failure is a fresh settlement, not a top-level replay"
    );
    assert_eq!(retry_reasoner.calls(), 1, "reasoner must run once");
    assert_eq!(
        report.settled_knowledge_ids,
        vec![new_entry_id.clone()],
        "the report lists the replayed knowledge entry"
    );
    assert_eq!(
        report.superseded_knowledge_ids,
        vec!["ke_stale_backup_policy".to_owned()],
        "the report lists the replayed superseded entry"
    );
    assert!(
        matches!(
            &report.items[0],
            ConsolidateItemOutcome::KnowledgeDistilled { entry_id, .. }
                if *entry_id == new_entry_id
        ),
        "the replayed knowledge item settles in the report"
    );
    assert!(
        matches!(
            &report.items[1],
            ConsolidateItemOutcome::KnowledgeSuperseded {
                entry_id,
                superseded_entry_id,
                ..
            } if *entry_id == new_entry_id && superseded_entry_id == "ke_stale_backup_policy"
        ),
        "the replayed supersede item settles in the report"
    );
    assert!(
        matches!(
            &report.items[2],
            ConsolidateItemOutcome::CognitionAppended { record_id, .. }
                if record_id == "cog_supersede_retry"
        ),
        "the later cognition item settles in the report"
    );
    let live_after_retry = live_entry_ids(&ok(retry_handle.knowledge_list().await));
    assert_eq!(
        live_after_retry, live_after_first,
        "the replayed put must not mint a duplicate knowledge entry"
    );
    let retired_after_retry = ok(retry_handle
        .knowledge_list_retired(NonZeroU32::new(16).unwrap(), None)
        .await)
    .entries;
    assert_eq!(
        retired_after_retry.len(),
        1,
        "the replayed supersede must not retire another entry"
    );
    assert_eq!(
        retired_after_retry[0].superseded_by.as_deref(),
        Some(new_entry_id.as_str()),
        "the retired entry still points to the same distilled successor"
    );
    let mut record_ids: Vec<String> = ok(retry_handle.cognition_read().await)
        .expect("cognition present")
        .records
        .iter()
        .filter_map(|record| record["record_id"].as_str().map(str::to_owned))
        .collect();
    record_ids.sort();
    assert_eq!(
        record_ids,
        vec![
            "cog_partial_out_of_band".to_owned(),
            "cog_supersede_retry".to_owned()
        ],
        "only the out-of-band bump and the newly settled cognition record exist"
    );
}

#[tokio::test]
async fn partial_success_same_key_retry_rejects_dropped_supersede() {
    let fixture = load_fixture();
    let (_dir, db_path, store, space_id, seed_map) = seeded_store(&fixture, None).await;
    let mind_id = MindId::new(space_id.clone());
    let base = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await);
    let carrier_id = base.carrier_entry_id().to_owned();
    let before_live = live_entry_ids(&ok(base.knowledge_list().await));
    let distill_case = case(&fixture, "case_distill_backup");
    let cognition_case = case(&fixture, "case_append_cognition_backup");
    let reply = items_reply(vec![
        distill_reply_item(distill_case, &seed_map),
        cognition_reply_item(
            cognition_case,
            &seed_map,
            &carrier_id,
            &space_id,
            "cog_drop_supersede",
        ),
    ]);
    let mut dropped_case = distill_case.clone();
    dropped_case.supersedes_entry_id = None;
    let dropped_reply = items_reply(vec![
        distill_reply_item(&dropped_case, &seed_map),
        cognition_reply_item(
            cognition_case,
            &seed_map,
            &carrier_id,
            &space_id,
            "cog_drop_supersede",
        ),
    ]);
    let evidence_ids = cited_record_ids(cognition_case, &seed_map);
    let embedder = Arc::new(CarrierBumpingEmbedder::from_fixture(
        &fixture,
        db_path,
        mind_id.clone(),
        space_id.clone(),
        carrier_id,
        evidence_ids,
    ));
    let key = "consolidate-drop-supersede-retry-1";
    let request = consolidate_request(SUBJECT, None, 32, ConsolidateTarget::Both, key);
    let reasoner = Arc::new(ConsolidateReasoner::new(reply));
    let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
        MindProviders {
            embedder: Some(embedder.clone() as Arc<dyn Embedder>),
            reasoner: Some(reasoner.clone()),
            ..MindProviders::default()
        },
    );

    // First call commits the distill+supersede item, then fails the later cognition item stale
    // because the out-of-band carrier bump moved the carrier revision; no top-level receipt
    // commits.
    let reject = reject_of(handle.consolidate(&request).await);
    assert_eq!(
        reject.code,
        SpokeRejectCode::StoredRevisionStale,
        "the later cognition item must fail its stale carrier CAS: {reject:?}"
    );
    assert_eq!(reasoner.calls(), 1, "reasoner must run once");
    let live_after_first = live_entry_ids(&ok(handle.knowledge_list().await));
    assert_eq!(
        live_after_first.len(),
        before_live.len(),
        "the distilled knowledge item replaced the superseded stale entry"
    );
    assert_eq!(
        live_after_first.difference(&before_live).count(),
        1,
        "one new distilled entry committed before the later item failed"
    );
    assert!(
        !live_after_first.contains("ke_stale_backup_policy"),
        "the supersede leg retired the stale entry"
    );
    let retired_after_first = ok(handle
        .knowledge_list_retired(NonZeroU32::new(16).unwrap(), None)
        .await)
    .entries;
    assert_eq!(
        retired_after_first.len(),
        1,
        "only the superseded entry is retired"
    );
    assert_eq!(retired_after_first[0].entry_id, "ke_stale_backup_policy");
    let mut records_after_first: Vec<String> = ok(handle.cognition_read().await)
        .expect("cognition present after the out-of-band bump")
        .records
        .iter()
        .filter_map(|record| record["record_id"].as_str().map(str::to_owned))
        .collect();
    records_after_first.sort();
    assert_eq!(
        records_after_first,
        vec!["cog_partial_out_of_band".to_owned()],
        "only the out-of-band bump committed before the later item failed"
    );

    // Retrying the same key with a reply that drops supersedes_entry_id must fail closed with
    // IDEMPOTENCY_CONFLICT and write nothing.
    let dropped_reasoner = Arc::new(ConsolidateReasoner::new(dropped_reply));
    let dropped_handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await)
        .with_providers(MindProviders {
            embedder: Some(embedder.clone() as Arc<dyn Embedder>),
            reasoner: Some(dropped_reasoner.clone()),
            ..MindProviders::default()
        });
    let conflict = reject_of(dropped_handle.consolidate(&request).await);
    assert_eq!(
        conflict.code,
        SpokeRejectCode::IdempotencyConflict,
        "a dropped committed supersede leg must fail closed: {conflict:?}"
    );
    assert_eq!(
        details_str(&conflict, "reason").as_deref(),
        Some("COMMITTED_LEG_MISSING"),
        "the refusal names the dropped committed leg: {conflict:?}"
    );
    assert_eq!(dropped_reasoner.calls(), 1, "reasoner must run once");
    assert_eq!(
        live_entry_ids(&ok(dropped_handle.knowledge_list().await)),
        live_after_first,
        "the refused retry must write no knowledge entry"
    );
    let retired_after_conflict = ok(dropped_handle
        .knowledge_list_retired(NonZeroU32::new(16).unwrap(), None)
        .await)
    .entries;
    assert_eq!(
        retired_after_conflict.len(),
        1,
        "the refused retry must retire nothing"
    );
    assert_eq!(retired_after_conflict[0].entry_id, "ke_stale_backup_policy");
    let mut records_after_conflict: Vec<String> = ok(dropped_handle.cognition_read().await)
        .expect("cognition present")
        .records
        .iter()
        .filter_map(|record| record["record_id"].as_str().map(str::to_owned))
        .collect();
    records_after_conflict.sort();
    assert_eq!(
        records_after_conflict, records_after_first,
        "the refused retry must append no cognition record"
    );
}

#[tokio::test]
async fn partial_success_same_key_retry_rejects_dropped_cognition() {
    let fixture = load_fixture();
    let (_dir, db_path, store, space_id, seed_map) = seeded_store(&fixture, None).await;
    let mind_id = MindId::new(space_id.clone());
    let base = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await);
    let carrier_id = base.carrier_entry_id().to_owned();
    let before_live = live_entry_ids(&ok(base.knowledge_list().await));
    let distill_case = case(&fixture, "case_distill_deploy");
    let cognition_case = case(&fixture, "case_append_cognition_backup");
    let reply = items_reply(vec![
        cognition_reply_item(
            cognition_case,
            &seed_map,
            &carrier_id,
            &space_id,
            "cog_drop_first",
        ),
        distill_reply_item(distill_case, &seed_map),
        cognition_reply_item(
            cognition_case,
            &seed_map,
            &carrier_id,
            &space_id,
            "cog_drop_second",
        ),
    ]);
    let dropped_reply = items_reply(vec![
        distill_reply_item(distill_case, &seed_map),
        cognition_reply_item(
            cognition_case,
            &seed_map,
            &carrier_id,
            &space_id,
            "cog_drop_second",
        ),
    ]);
    let evidence_ids = cited_record_ids(cognition_case, &seed_map);
    let embedder = Arc::new(CarrierBumpingEmbedder::from_fixture(
        &fixture,
        db_path,
        mind_id.clone(),
        space_id.clone(),
        carrier_id,
        evidence_ids,
    ));
    let key = "consolidate-drop-cognition-retry-1";
    let request = consolidate_request(SUBJECT, None, 32, ConsolidateTarget::Both, key);
    let reasoner = Arc::new(ConsolidateReasoner::new(reply));
    let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
        MindProviders {
            embedder: Some(embedder.clone() as Arc<dyn Embedder>),
            reasoner: Some(reasoner.clone()),
            ..MindProviders::default()
        },
    );

    // First call commits the first cognition item and the distilled knowledge item, then fails
    // the later cognition item stale because the out-of-band carrier bump moved the carrier
    // revision; no top-level receipt commits.
    let reject = reject_of(handle.consolidate(&request).await);
    assert_eq!(
        reject.code,
        SpokeRejectCode::StoredRevisionStale,
        "the later cognition item must fail its stale carrier CAS: {reject:?}"
    );
    assert_eq!(reasoner.calls(), 1, "reasoner must run once");
    let live_after_first = live_entry_ids(&ok(handle.knowledge_list().await));
    assert_eq!(
        live_after_first.len(),
        before_live.len() + 1,
        "the distilled knowledge item committed before the later item failed"
    );
    let mut records_after_first: Vec<String> = ok(handle.cognition_read().await)
        .expect("cognition present after partial settlement")
        .records
        .iter()
        .filter_map(|record| record["record_id"].as_str().map(str::to_owned))
        .collect();
    records_after_first.sort();
    assert_eq!(
        records_after_first,
        vec![
            "cog_drop_first".to_owned(),
            "cog_partial_out_of_band".to_owned()
        ],
        "the first cognition item and the out-of-band bump committed before the later item failed"
    );

    // Retrying the same key with a reply that omits the committed cognition item must fail
    // closed with IDEMPOTENCY_CONFLICT and write nothing.
    let dropped_reasoner = Arc::new(ConsolidateReasoner::new(dropped_reply));
    let dropped_handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await)
        .with_providers(MindProviders {
            embedder: Some(embedder.clone() as Arc<dyn Embedder>),
            reasoner: Some(dropped_reasoner.clone()),
            ..MindProviders::default()
        });
    let conflict = reject_of(dropped_handle.consolidate(&request).await);
    assert_eq!(
        conflict.code,
        SpokeRejectCode::IdempotencyConflict,
        "a dropped committed cognition leg must fail closed: {conflict:?}"
    );
    assert_eq!(
        details_str(&conflict, "reason").as_deref(),
        Some("COMMITTED_LEG_MISSING"),
        "the refusal names the dropped committed leg: {conflict:?}"
    );
    assert_eq!(dropped_reasoner.calls(), 1, "reasoner must run once");
    assert_eq!(
        live_entry_ids(&ok(dropped_handle.knowledge_list().await)),
        live_after_first,
        "the refused retry must write no knowledge entry"
    );
    let retired_after_conflict = ok(dropped_handle
        .knowledge_list_retired(NonZeroU32::new(16).unwrap(), None)
        .await)
    .entries;
    assert!(
        retired_after_conflict.is_empty(),
        "the refused retry must retire nothing"
    );
    let mut records_after_conflict: Vec<String> = ok(dropped_handle.cognition_read().await)
        .expect("cognition present")
        .records
        .iter()
        .filter_map(|record| record["record_id"].as_str().map(str::to_owned))
        .collect();
    records_after_conflict.sort();
    assert_eq!(
        records_after_conflict, records_after_first,
        "the refused retry must append no cognition record"
    );
}
