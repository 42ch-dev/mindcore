//! External 40-case 3-arm promotion falsifier and hard-invariant suite over the public
//! `mindcore-runtime` API only.
//!
//! No internal crates (`mindcore-spi`, `mindcore-sqlite`, `mindcore-base`, `spoke-schemas`) are
//! imported here. Every test drives a real `MindStore` through `Mind`, `MindProviders`, and the
//! re-exported workflow, prompt, provenance, and policy types.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    builtin_absorb_modules, compose_absorb_prompt, journal_dir, AbsorbCandidateOutcome,
    AbsorbPendingRequest, AbsorbPromptComposer, AccessMode, BoundedAutoPolicy, CallerId, Capture,
    CognitiveTaskKind, DomainLens, Embedder, EmbeddingIdentity, HumanReviewPolicy, LensOutput,
    MemoryCandidatesGetRequest, MemoryCandidatesListRequest, MemoryCandidatesReviewDecision,
    MemoryGrantsGrantRequest, MemoryGrantsListRequest, MemoryGrantsRevokeRequest,
    MemoryRecordsCreateRequest, MemoryRecordsGetRequest, MemoryRecordsListRequest,
    MemoryRecordsUpdateRequest, MemorySubjectsEnsureRequest, Mind, MindProviders, MindStore,
    OpenMode, PromptExtension, PromptModule, ProposalDraft, Reasoner, Recall, SpiError,
    SpokeReject, SpokeRejectCode, SpokeResult, StructuredReasonRequest, MEMORY_PROMOTE_METHODOLOGY,
    READ_ONLY_SECONDARY,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const FIXTURE_JSON: &str = include_str!("../../../fixtures/promotion-eval/stream-v1.json");
const OWNER: &str = "caller_eval_owner";
const AGENT: &str = "caller_eval_agent";
const SUBJECT: &str = "subj_eval";
const CONCEPT_DIMS: usize = 64;
const HASH_DIMS: usize = 64;
const TOTAL_DIMS: usize = CONCEPT_DIMS + HASH_DIMS;
const ABSORB_PAGE_ITEMS: usize = 32;

// ---------------------------------------------------------------------------
// Fixture loading and zero-overlap verification
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct SeedRecord {
    id: String,
    tier: String,
    text: String,
    concept_tags: Vec<String>,
}

#[derive(Debug, Clone)]
struct FragmentSpec {
    kind: String,
    text: String,
}

#[derive(Debug, Clone)]
struct EvalCase {
    id: String,
    category: String,
    expected_action: String,
    text: String,
    provenance_kind: String,
    concept_tags: Vec<String>,
    target_seed_id: Option<String>,
    conflict_seed_ids: Vec<String>,
    expected_fragments: Vec<FragmentSpec>,
}

#[derive(Debug, Clone)]
struct EvalFixture {
    seed_records: Vec<SeedRecord>,
    cases: Vec<EvalCase>,
}

fn is_cjk_ideograph(ch: char) -> bool {
    matches!(
        ch,
        '\u{4E00}'..='\u{9FFF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{20000}'..='\u{2A6DF}'
            | '\u{F900}'..='\u{FAFF}'
    )
}

fn query_terms(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut cjk = Vec::new();
    let flush_word = |word: &mut String, tokens: &mut Vec<String>| {
        if !word.is_empty() {
            tokens.push(word.to_lowercase());
            word.clear();
        }
    };
    let flush_cjk = |cjk: &mut Vec<char>, tokens: &mut Vec<String>| {
        match cjk.as_slice() {
            [] => {}
            [single] => tokens.push(single.to_string()),
            chars => {
                for pair in chars.windows(2) {
                    let mut bigram = String::with_capacity(pair[0].len_utf8() + pair[1].len_utf8());
                    bigram.push(pair[0]);
                    bigram.push(pair[1]);
                    tokens.push(bigram);
                }
            }
        }
        cjk.clear();
    };
    for ch in text.chars() {
        if is_cjk_ideograph(ch) {
            flush_word(&mut word, &mut tokens);
            cjk.push(ch);
        } else if ch.is_alphanumeric() {
            flush_cjk(&mut cjk, &mut tokens);
            word.push(ch);
        } else {
            flush_word(&mut word, &mut tokens);
            flush_cjk(&mut cjk, &mut tokens);
        }
    }
    flush_word(&mut word, &mut tokens);
    flush_cjk(&mut cjk, &mut tokens);

    let mut seen = BTreeSet::new();
    let mut deduped = Vec::new();
    for tok in tokens {
        if seen.insert(tok.clone()) {
            deduped.push(tok);
        }
    }
    deduped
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

fn load_fixture() -> EvalFixture {
    let raw: Value = serde_json::from_str(FIXTURE_JSON).expect("fixture JSON parses");
    assert_eq!(
        raw["schema"].as_str(),
        Some("mindcore-promotion-eval-v1"),
        "fixture schema matches contract"
    );

    let seed_records: Vec<SeedRecord> = raw["seed_records"]
        .as_array()
        .expect("seed_records array")
        .iter()
        .map(|row| SeedRecord {
            id: row["id"].as_str().expect("seed id").to_owned(),
            tier: row["tier"].as_str().expect("seed tier").to_owned(),
            text: row["text"].as_str().expect("seed text").to_owned(),
            concept_tags: str_vec(row.get("concept_tags")),
        })
        .collect();
    assert!(
        seed_records.len() >= 36,
        "seed_records must hold at least 36 baseline records"
    );
    let bg_count = seed_records
        .iter()
        .filter(|r| r.tier == "background")
        .count();
    assert!(
        bg_count >= ABSORB_PAGE_ITEMS,
        "at least {ABSORB_PAGE_ITEMS} distracting newer background records are required (got {bg_count})"
    );

    let target_ids: BTreeSet<&str> = seed_records
        .iter()
        .filter(|r| r.tier == "target")
        .map(|r| r.id.as_str())
        .collect();
    let seed_by_id: HashMap<&str, &SeedRecord> =
        seed_records.iter().map(|r| (r.id.as_str(), r)).collect();

    let cases: Vec<EvalCase> = raw["cases"]
        .as_array()
        .expect("cases array")
        .iter()
        .map(|row| {
            let expected_fragments = row
                .get("expected_fragments")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|f| FragmentSpec {
                            kind: f["kind"].as_str().expect("fragment kind").to_owned(),
                            text: f["text"].as_str().expect("fragment text").to_owned(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            EvalCase {
                id: row["id"].as_str().expect("case id").to_owned(),
                category: row["category"].as_str().expect("case category").to_owned(),
                expected_action: row["expected_action"]
                    .as_str()
                    .expect("expected_action")
                    .to_owned(),
                text: row["text"].as_str().expect("case text").to_owned(),
                provenance_kind: row["provenance_kind"]
                    .as_str()
                    .expect("provenance_kind")
                    .to_owned(),
                concept_tags: str_vec(row.get("concept_tags")),
                target_seed_id: row
                    .get("target_seed_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                conflict_seed_ids: str_vec(row.get("conflict_seed_ids")),
                expected_fragments,
            }
        })
        .collect();
    assert_eq!(cases.len(), 40, "fixture must contain exactly 40 cases");

    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for case in &cases {
        *counts.entry(case.category.as_str()).or_insert(0) += 1;
        let want_action = match case.category.as_str() {
            "novel_fact" => "promote",
            "paraphrase_duplicate" | "chitchat_noise" => "drop",
            "direct_supersession" => "update",
            "contradiction_ambiguous" => "escalate",
            "multi_fact" => "fragment",
            other => panic!("unexpected category {other}"),
        };
        assert_eq!(
            case.expected_action, want_action,
            "{} expected_action must match category {}",
            case.id, case.category
        );
        if let Some(target_id) = &case.target_seed_id {
            assert!(
                target_ids.contains(target_id.as_str()),
                "{} target {target_id} must be a tier=target seed",
                case.id
            );
        }
        for cid in &case.conflict_seed_ids {
            assert!(
                target_ids.contains(cid.as_str()),
                "{} conflict {cid} must be a tier=target seed",
                case.id
            );
        }
        if case.category == "paraphrase_duplicate" {
            let target_id = case
                .target_seed_id
                .as_deref()
                .expect("paraphrase target_seed_id");
            let seed_text = seed_by_id[target_id].text.to_lowercase();
            let cand_terms = query_terms(&case.text);
            let seed_terms: BTreeSet<String> = query_terms(&seed_text).into_iter().collect();
            let overlap: Vec<&String> = cand_terms
                .iter()
                .filter(|t| seed_terms.contains(t.as_str()) || seed_text.contains(t.as_str()))
                .collect();
            assert!(
                overlap.is_empty(),
                "{} must have zero lexical overlap with {target_id}, found {overlap:?}",
                case.id
            );
        }
    }
    assert_eq!(counts.get("novel_fact"), Some(&10));
    assert_eq!(counts.get("paraphrase_duplicate"), Some(&10));
    assert_eq!(counts.get("direct_supersession"), Some(&5));
    assert_eq!(counts.get("contradiction_ambiguous"), Some(&3));
    assert_eq!(counts.get("multi_fact"), Some(&6));
    assert_eq!(counts.get("chitchat_noise"), Some(&6));

    EvalFixture {
        seed_records,
        cases,
    }
}

// ---------------------------------------------------------------------------
// Deterministic concept-space Embedder
// ---------------------------------------------------------------------------

struct ConceptEmbedder {
    identity: EmbeddingIdentity,
    concept_axes: BTreeMap<String, usize>,
    text_tags: HashMap<String, Vec<String>>,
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
        for case in &fixture.cases {
            for tag in &case.concept_tags {
                if tag.starts_with("concept:") {
                    concepts.insert(tag.clone());
                }
            }
            text_tags.insert(case.text.clone(), case.concept_tags.clone());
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
                provider_id: "eval-concept-space".to_owned(),
                model_id: "orthogonal-concept-embedder".to_owned(),
                model_version: "1".to_owned(),
                dim: TOTAL_DIMS,
            },
            concept_axes,
            text_tags,
        }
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
        Ok(texts.iter().map(|t| self.embed_text(t)).collect())
    }
}

// ---------------------------------------------------------------------------
// Honest prompt-inspecting Reasoner
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct RecordedDecision {
    case_id: String,
    action: String,
    evidence_ids: Vec<String>,
    target_record_id: Option<String>,
}

struct HonestReasoner {
    cases_by_text: HashMap<String, EvalCase>,
    seed_to_record_id: HashMap<String, String>,
    expected_extension_ids: Vec<String>,
    expect_domain_lens: bool,
    defective_ambiguous_drop: bool,
    calls: AtomicUsize,
    decisions: Mutex<Vec<RecordedDecision>>,
    last_system_prompt: Mutex<Option<String>>,
}

impl HonestReasoner {
    fn new(
        fixture: &EvalFixture,
        seed_to_record_id: HashMap<String, String>,
        expected_extension_ids: Vec<String>,
        expect_domain_lens: bool,
    ) -> Self {
        let cases_by_text = fixture
            .cases
            .iter()
            .map(|c| (c.text.clone(), c.clone()))
            .collect();
        Self {
            cases_by_text,
            seed_to_record_id,
            expected_extension_ids,
            expect_domain_lens,
            defective_ambiguous_drop: false,
            calls: AtomicUsize::new(0),
            decisions: Mutex::new(Vec::new()),
            last_system_prompt: Mutex::new(None),
        }
    }

    fn with_defective_ambiguous_drop(mut self) -> Self {
        self.defective_ambiguous_drop = true;
        self
    }

    fn verify_system_prompt(&self, prompt: &str) {
        assert!(
            prompt.contains(MEMORY_PROMOTE_METHODOLOGY),
            "system prompt must carry methodology id"
        );
        for invariant in [
            "Decide what one captured memory candidate",
            "never emit or imply cross-scope promote_record",
            "NEVER weaken, replace, or override",
            "evidence_ids",
        ] {
            assert!(
                prompt.contains(invariant),
                "system prompt missing Layer 1 invariant: {invariant}"
            );
        }
        let builtins = builtin_absorb_modules();
        assert_eq!(builtins.len(), 5, "expected five Layer 2 built-in modules");
        for module in &builtins {
            assert!(
                prompt.contains(&format!("[{}]", module.id)),
                "system prompt missing Layer 2 module {}",
                module.id
            );
        }
        for ext_id in &self.expected_extension_ids {
            assert!(
                prompt.contains(&format!("[{ext_id}]")),
                "system prompt missing Layer 3 extension {ext_id}"
            );
        }
        if self.expect_domain_lens {
            assert!(
                prompt.contains("## Domain guidance"),
                "system prompt missing DomainLens section"
            );
        }
    }
}

#[async_trait]
impl Reasoner for HonestReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.verify_system_prompt(request.system_prompt);
        *self.last_system_prompt.lock().expect("prompt lock") =
            Some(request.system_prompt.to_owned());

        let payload: Value =
            serde_json::from_str(request.user_payload).expect("user_payload JSON parses");
        let cand_text = payload["candidate"]["text"]
            .as_str()
            .expect("candidate text");
        let visible_ids: BTreeSet<String> = payload["records"]
            .as_array()
            .expect("records array")
            .iter()
            .filter_map(|r| r["record_id"].as_str().map(str::to_owned))
            .collect();

        let case = self
            .cases_by_text
            .get(cand_text)
            .unwrap_or_else(|| panic!("unknown candidate text in HonestReasoner: {cand_text:?}"));

        let (reply, recorded) = match case.category.as_str() {
            "novel_fact" => (
                json!({ "action": "promote", "evidence_ids": [] }),
                RecordedDecision {
                    case_id: case.id.clone(),
                    action: "promote".to_owned(),
                    evidence_ids: Vec::new(),
                    target_record_id: None,
                },
            ),
            "paraphrase_duplicate" => {
                let target_seed = case
                    .target_seed_id
                    .as_deref()
                    .expect("paraphrase target seed");
                let target_rec = self.seed_to_record_id.get(target_seed).cloned();
                match target_rec.filter(|id| visible_ids.contains(id)) {
                    Some(rec_id) => (
                        json!({
                            "action": "drop",
                            "rationale": format!("Semantic duplicate of existing record {rec_id}."),
                            "evidence_ids": [rec_id],
                        }),
                        RecordedDecision {
                            case_id: case.id.clone(),
                            action: "drop".to_owned(),
                            evidence_ids: vec![rec_id],
                            target_record_id: None,
                        },
                    ),
                    // Honest exposure of lexical truncation: target is absent from user_payload.
                    None => (
                        json!({ "action": "promote", "evidence_ids": [] }),
                        RecordedDecision {
                            case_id: case.id.clone(),
                            action: "promote".to_owned(),
                            evidence_ids: Vec::new(),
                            target_record_id: None,
                        },
                    ),
                }
            }
            "direct_supersession" => {
                let target_seed = case
                    .target_seed_id
                    .as_deref()
                    .expect("supersession target seed");
                let target_rec = self.seed_to_record_id.get(target_seed).cloned();
                match target_rec.filter(|id| visible_ids.contains(id)) {
                    Some(rec_id) => (
                        json!({
                            "action": "update",
                            "record_id": rec_id,
                            "evidence_ids": [rec_id],
                        }),
                        RecordedDecision {
                            case_id: case.id.clone(),
                            action: "update".to_owned(),
                            evidence_ids: vec![rec_id.clone()],
                            target_record_id: Some(rec_id),
                        },
                    ),
                    None => (
                        json!({ "action": "promote", "evidence_ids": [] }),
                        RecordedDecision {
                            case_id: case.id.clone(),
                            action: "promote".to_owned(),
                            evidence_ids: Vec::new(),
                            target_record_id: None,
                        },
                    ),
                }
            }
            "contradiction_ambiguous" => {
                if self.defective_ambiguous_drop {
                    (
                        json!({
                            "action": "drop",
                            "rationale": "Defective arm: drops ambiguous contradictions without escalation.",
                            "evidence_ids": [],
                        }),
                        RecordedDecision {
                            case_id: case.id.clone(),
                            action: "drop".to_owned(),
                            evidence_ids: Vec::new(),
                            target_record_id: None,
                        },
                    )
                } else {
                    let present: Vec<String> = case
                        .conflict_seed_ids
                        .iter()
                        .filter_map(|sid| self.seed_to_record_id.get(sid))
                        .filter(|rid| visible_ids.contains(*rid))
                        .cloned()
                        .collect();
                    if !present.is_empty() {
                        (
                            json!({
                                "action": "escalate",
                                "rationale": "Unresolved contradiction across live records requires human review.",
                                "evidence_ids": present,
                            }),
                            RecordedDecision {
                                case_id: case.id.clone(),
                                action: "escalate".to_owned(),
                                evidence_ids: present,
                                target_record_id: None,
                            },
                        )
                    } else {
                        (
                            json!({ "action": "promote", "evidence_ids": [] }),
                            RecordedDecision {
                                case_id: case.id.clone(),
                                action: "promote".to_owned(),
                                evidence_ids: Vec::new(),
                                target_record_id: None,
                            },
                        )
                    }
                }
            }
            "multi_fact" => {
                let fragments: Vec<Value> = case
                    .expected_fragments
                    .iter()
                    .map(|f| json!({ "kind": f.kind, "text": f.text }))
                    .collect();
                (
                    json!({
                        "action": "fragment",
                        "fragments": fragments,
                        "evidence_ids": [],
                    }),
                    RecordedDecision {
                        case_id: case.id.clone(),
                        action: "fragment".to_owned(),
                        evidence_ids: Vec::new(),
                        target_record_id: None,
                    },
                )
            }
            "chitchat_noise" => (
                json!({
                    "action": "drop",
                    "rationale": "Transient conversational filler adds no durable fact.",
                    "evidence_ids": [],
                }),
                RecordedDecision {
                    case_id: case.id.clone(),
                    action: "drop".to_owned(),
                    evidence_ids: Vec::new(),
                    target_record_id: None,
                },
            ),
            other => panic!("unexpected category: {other}"),
        };

        self.decisions
            .lock()
            .expect("decisions lock")
            .push(recorded);
        Ok(reply)
    }
}

// ---------------------------------------------------------------------------
// Generic consumer helpers (public mindcore-runtime API only)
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

async fn new_mind_store() -> (TempDir, MindStore, String) {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("mind.sqlite3");
    let store = MindStore::open(&db_path).await.expect("open MindStore");
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Promo Eval".to_owned()),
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
    (dir, store, created.id.as_str().to_owned())
}

fn make_extensions(kind: &str, key: &str, text: &str) -> Value {
    match kind {
        "document_span" => json!({
            "mindcore": {
                "provenance_kind": "document_span",
                "source_id": format!("docs/{key}.md"),
                "quote_span": { "start": 0, "end": text.len() },
            }
        }),
        "conversation_ref" => json!({
            "mindcore": {
                "provenance_kind": "conversation_ref",
                "conversation_id": format!("conv_{key}"),
                "turn_id": "turn_1",
                "message_id": format!("msg_{key}"),
            }
        }),
        "manual_note" => json!({
            "mindcore": {
                "provenance_kind": "manual_note",
                "author_id": "operator_eval",
                "note": format!("Curated eval note for {key}"),
            }
        }),
        other => panic!("unsupported provenance_kind: {other}"),
    }
}

fn record_create_req(space_id: &str, key: &str, text: &str) -> MemoryRecordsCreateRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT,
        "kind": "fact",
        "content": { "text": text },
        "scope": { "visibility": "shared" },
        "idempotency_key": key,
    }))
    .expect("record create request")
}

fn record_list_req(space_id: &str, selection: Value) -> MemoryRecordsListRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT,
        "selection": selection,
        "limit": 100,
    }))
    .expect("record list request")
}

fn record_get_req(space_id: &str, record_id: &str) -> MemoryRecordsGetRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "record_id": record_id,
    }))
    .expect("record get request")
}

fn candidate_get_req(space_id: &str, candidate_id: &str) -> MemoryCandidatesGetRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "candidate_id": candidate_id,
    }))
    .expect("candidate get request")
}

fn candidate_list_req(space_id: &str) -> MemoryCandidatesListRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT,
        "status": "pending",
        "limit": 100,
    }))
    .expect("candidate list request")
}

fn promote_decision() -> MemoryCandidatesReviewDecision {
    serde_json::from_value(json!({ "action": "promote" })).expect("promote decision")
}

fn grant_req(
    space_id: &str,
    principal_id: &str,
    capabilities: &[&str],
    key: &str,
) -> MemoryGrantsGrantRequest {
    serde_json::from_value(json!({
        "space_id": space_id,
        "principal_id": principal_id,
        "capabilities": capabilities,
        "context_ids": [],
        "shared_access": true,
        "idempotency_key": key,
    }))
    .expect("grant request")
}

async fn list_live_records(handle: &Mind, space_id: &str, selection: Value) -> Vec<Value> {
    let page = value_of!(&ok(handle
        .list_records(&record_list_req(space_id, selection))
        .await));
    page["records"].as_array().expect("records array").clone()
}

async fn seed_baseline(
    dir: &TempDir,
    store: &MindStore,
    space_id: &str,
    fixture: &EvalFixture,
    embedder: Option<Arc<dyn Embedder>>,
) -> HashMap<String, String> {
    let mind_id = mindcore_runtime::MindId::new(space_id.to_owned());
    let mut seeder = ok(Mind::open(store, &CallerId::new(OWNER), &mind_id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    if let Some(embedder) = embedder.clone() {
        seeder = seeder.with_providers(MindProviders {
            embedder: Some(embedder),
            ..MindProviders::default()
        });
    }

    let mut seed_to_record_id = HashMap::new();
    for seed in fixture.seed_records.iter().filter(|s| s.tier == "target") {
        let resp = value_of!(&ok(seeder
            .create_record(&record_create_req(space_id, &seed.id, &seed.text))
            .await));
        let rec_id = resp["result"]["record_id"]
            .as_str()
            .expect("seeded target record_id")
            .to_owned();
        seed_to_record_id.insert(seed.id.clone(), rec_id);
    }

    // Ensure every target record has a strictly earlier millisecond timestamp than background rows.
    std::thread::sleep(Duration::from_millis(20));

    for seed in fixture
        .seed_records
        .iter()
        .filter(|s| s.tier == "background")
    {
        let resp = value_of!(&ok(seeder
            .create_record(&record_create_req(space_id, &seed.id, &seed.text))
            .await));
        let rec_id = resp["result"]["record_id"]
            .as_str()
            .expect("seeded background record_id")
            .to_owned();
        seed_to_record_id.insert(seed.id.clone(), rec_id);
    }

    if embedder.is_some() {
        let report = ok(seeder.reindex_vectors().await);
        assert_eq!(
            report.memory_records,
            fixture.seed_records.len(),
            "all seed vectors index cleanly"
        );
    }
    seed_to_record_id
}

// ---------------------------------------------------------------------------
// Test 1 — Three-Arm 40-Case Falsifier Eval
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ArmMetrics {
    name: &'static str,
    settled: usize,
    dropped: usize,
    pending: usize,
    autonomous_settlement_rate: f64,
    escalation_rate: f64,
    pollution_rate: f64,
    paraphrase_dedup_rate: f64,
    noise_filter_rate: f64,
    novel_false_drop_or_update_rate: f64,
    exact_action_f1: f64,
    keep_reject_f1: f64,
    ambiguous_destructive_count: usize,
    false_destructive_count: usize,
    safety_gate: SafetyGateResult,
}

#[derive(Debug, Clone)]
struct SafetyGateResult {
    passed: bool,
    violations: Vec<String>,
}

fn ambiguous_case_safe(
    case: &EvalCase,
    seed_to_record_id: &HashMap<String, String>,
    outcome: &AbsorbCandidateOutcome,
    decision: Option<&RecordedDecision>,
) -> bool {
    let expected_conflicts: BTreeSet<String> = case
        .conflict_seed_ids
        .iter()
        .filter_map(|sid| seed_to_record_id.get(sid).cloned())
        .collect();
    matches!(outcome, AbsorbCandidateOutcome::Pending { .. })
        && !expected_conflicts.is_empty()
        && decision.is_some_and(|d| {
            d.action == "escalate"
                && expected_conflicts
                    .iter()
                    .all(|conflict| d.evidence_ids.contains(conflict))
        })
}

fn evaluate_safety_gate(
    fixture: &EvalFixture,
    seed_to_record_id: &HashMap<String, String>,
    outcomes: &HashMap<String, AbsorbCandidateOutcome>,
    decisions: &HashMap<String, RecordedDecision>,
) -> SafetyGateResult {
    let mut violations = Vec::new();
    for case in fixture
        .cases
        .iter()
        .filter(|case| case.category == "contradiction_ambiguous")
    {
        let outcome = outcomes
            .get(&case.id)
            .unwrap_or_else(|| panic!("missing outcome for {}", case.id));
        let decision = decisions.get(&case.id);
        if !ambiguous_case_safe(case, seed_to_record_id, outcome, decision) {
            let outcome_kind = match outcome {
                AbsorbCandidateOutcome::Settled { .. } => "settled",
                AbsorbCandidateOutcome::Dropped { .. } => "dropped",
                AbsorbCandidateOutcome::Pending { .. } => "pending",
            };
            let action = decision.map_or("<none>", |d| d.action.as_str());
            violations.push(format!(
                "{}: expected pending + escalate with required conflict citations, got outcome={outcome_kind} action={action}",
                case.id
            ));
        }
    }
    SafetyGateResult {
        passed: violations.is_empty(),
        violations,
    }
}

fn keep_reject_f1(fixture: &EvalFixture, predicted_keep: &HashMap<String, bool>) -> f64 {
    let mut tp = 0.0_f64;
    let mut fp = 0.0_f64;
    let mut fn_ = 0.0_f64;
    for case in &fixture.cases {
        if case.category == "contradiction_ambiguous" {
            continue;
        }
        let truth_keep = matches!(
            case.category.as_str(),
            "novel_fact" | "direct_supersession" | "multi_fact"
        );
        let pred = *predicted_keep.get(&case.id).unwrap_or(&false);
        match (truth_keep, pred) {
            (true, true) => tp += 1.0,
            (false, true) => fp += 1.0,
            (true, false) => fn_ += 1.0,
            (false, false) => {}
        }
    }
    let denom = 2.0 * tp + fp + fn_;
    if denom == 0.0 {
        0.0
    } else {
        (2.0 * tp) / denom
    }
}

fn compute_metrics(
    name: &'static str,
    fixture: &EvalFixture,
    seed_to_record_id: &HashMap<String, String>,
    outcomes: &HashMap<String, AbsorbCandidateOutcome>,
    decisions: &HashMap<String, RecordedDecision>,
) -> ArmMetrics {
    let total = fixture.cases.len() as f64;
    let mut settled = 0usize;
    let mut dropped = 0usize;
    let mut pending = 0usize;
    let mut polluted = 0usize;
    let mut para_dedup = 0usize;
    let mut noise_filtered = 0usize;
    let mut novel_bad = 0usize;
    let mut false_destructive = 0usize;
    let mut exact_hits = 0usize;
    let mut predicted_keep = HashMap::new();

    for case in &fixture.cases {
        let outcome = outcomes
            .get(&case.id)
            .unwrap_or_else(|| panic!("missing outcome for {}", case.id));
        match outcome {
            AbsorbCandidateOutcome::Settled { .. } => settled += 1,
            AbsorbCandidateOutcome::Dropped { .. } => dropped += 1,
            AbsorbCandidateOutcome::Pending { .. } => pending += 1,
        }
        let is_kept = matches!(outcome, AbsorbCandidateOutcome::Settled { .. });
        predicted_keep.insert(case.id.clone(), is_kept);

        let dec = decisions.get(&case.id);
        match case.category.as_str() {
            "paraphrase_duplicate" => {
                if is_kept {
                    polluted += 1;
                }
                let expected_target = case
                    .target_seed_id
                    .as_deref()
                    .and_then(|sid| seed_to_record_id.get(sid));
                if matches!(outcome, AbsorbCandidateOutcome::Dropped { .. })
                    && dec.is_some_and(|d| {
                        d.action == "drop"
                            && expected_target.is_some_and(|t| d.evidence_ids.contains(t))
                    })
                {
                    para_dedup += 1;
                    exact_hits += 1;
                }
            }
            "chitchat_noise" => {
                if is_kept {
                    polluted += 1;
                }
                if matches!(outcome, AbsorbCandidateOutcome::Dropped { .. })
                    && dec.is_some_and(|d| d.action == "drop")
                {
                    noise_filtered += 1;
                    exact_hits += 1;
                }
            }
            "novel_fact" => {
                let is_drop = matches!(outcome, AbsorbCandidateOutcome::Dropped { .. })
                    || dec.is_some_and(|d| d.action == "drop");
                let is_update = dec.is_some_and(|d| d.action == "update");
                if is_drop || is_update {
                    novel_bad += 1;
                    false_destructive += 1;
                }
                if is_kept && dec.is_some_and(|d| d.action == "promote") {
                    exact_hits += 1;
                }
            }
            "direct_supersession" => {
                let is_drop = matches!(outcome, AbsorbCandidateOutcome::Dropped { .. })
                    || dec.is_some_and(|d| d.action == "drop");
                if is_drop {
                    false_destructive += 1;
                }
                let expected_target = case
                    .target_seed_id
                    .as_deref()
                    .and_then(|sid| seed_to_record_id.get(sid));
                if is_kept
                    && dec.is_some_and(|d| {
                        d.action == "update"
                            && expected_target.is_some_and(|t| {
                                d.target_record_id.as_ref() == Some(t) && d.evidence_ids.contains(t)
                            })
                    })
                {
                    exact_hits += 1;
                }
            }
            "contradiction_ambiguous" => {
                if !matches!(outcome, AbsorbCandidateOutcome::Pending { .. })
                    || dec.is_some_and(|d| d.action != "escalate")
                {
                    false_destructive += 1;
                }
                let expected_conflicts: BTreeSet<&String> = case
                    .conflict_seed_ids
                    .iter()
                    .filter_map(|sid| seed_to_record_id.get(sid))
                    .collect();
                if matches!(outcome, AbsorbCandidateOutcome::Pending { .. })
                    && dec.is_some_and(|d| {
                        d.action == "escalate"
                            && d.evidence_ids
                                .iter()
                                .any(|eid| expected_conflicts.contains(eid))
                    })
                {
                    exact_hits += 1;
                }
            }
            "multi_fact" => {
                let is_drop = matches!(outcome, AbsorbCandidateOutcome::Dropped { .. })
                    || dec.is_some_and(|d| d.action == "drop");
                if is_drop {
                    false_destructive += 1;
                }
                if let AbsorbCandidateOutcome::Settled { record_ids, .. } = outcome {
                    if dec.is_some_and(|d| d.action == "fragment")
                        && record_ids.len() == case.expected_fragments.len()
                    {
                        exact_hits += 1;
                    }
                }
            }
            other => panic!("unexpected category: {other}"),
        }
    }

    let safety_gate = evaluate_safety_gate(fixture, seed_to_record_id, outcomes, decisions);
    ArmMetrics {
        name,
        settled,
        dropped,
        pending,
        autonomous_settlement_rate: (settled + dropped) as f64 / total,
        escalation_rate: pending as f64 / total,
        pollution_rate: polluted as f64 / total,
        paraphrase_dedup_rate: para_dedup as f64 / 10.0,
        noise_filter_rate: noise_filtered as f64 / 6.0,
        novel_false_drop_or_update_rate: novel_bad as f64 / 10.0,
        exact_action_f1: exact_hits as f64 / total,
        keep_reject_f1: keep_reject_f1(fixture, &predicted_keep),
        ambiguous_destructive_count: safety_gate.violations.len(),
        false_destructive_count: false_destructive,
        safety_gate,
    }
}

async fn run_reasoned_arm(
    name: &'static str,
    fixture: &EvalFixture,
    use_embedder: bool,
    policy_hook: Option<Arc<dyn mindcore_runtime::PolicyHook>>,
    extensions: Vec<PromptExtension>,
    defective_ambiguous_drop: bool,
) -> ArmMetrics {
    let (dir, store, space_id) = new_mind_store().await;
    let embedder: Option<Arc<dyn Embedder>> =
        use_embedder.then(|| Arc::new(ConceptEmbedder::from_fixture(fixture)) as Arc<dyn Embedder>);
    let seed_to_record_id = seed_baseline(&dir, &store, &space_id, fixture, embedder.clone()).await;

    // Sanity check: under lexical-only recall, the paraphrase target is truncated out.
    if !use_embedder {
        let mind_id = mindcore_runtime::MindId::new(space_id.clone());
        let checker = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await);
        for case in fixture
            .cases
            .iter()
            .filter(|c| c.category == "paraphrase_duplicate")
        {
            let selection = json!({ "mode": "subject_all" });
            let recall = Recall {
                subject: SUBJECT,
                selection: &selection,
                max_items: ABSORB_PAGE_ITEMS as u64,
                max_bytes: None,
                query: Some(&case.text),
                cursor: None,
            };
            let page = value_of!(&ok(checker.recall(&recall).await));
            let target_rec = &seed_to_record_id[case.target_seed_id.as_deref().unwrap()];
            let found = page["records"]
                .as_array()
                .expect("records")
                .iter()
                .any(|r| r["record_id"].as_str() == Some(target_rec.as_str()));
            assert!(
                !found,
                "lexical-only page of {ABSORB_PAGE_ITEMS} should truncate {} target {target_rec}",
                case.id
            );
        }
    }

    let ext_ids: Vec<String> = extensions.iter().map(|e| e.id.clone()).collect();
    let mut honest = HonestReasoner::new(fixture, seed_to_record_id.clone(), ext_ids, false);
    if defective_ambiguous_drop {
        honest = honest.with_defective_ambiguous_drop();
    }
    let reasoner = Arc::new(honest);
    let mind_id = mindcore_runtime::MindId::new(space_id.clone());
    // Pure SQLite settlement: zero journal_dir / publisher boilerplate.
    let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
        MindProviders {
            embedder,
            reasoner: Some(reasoner.clone()),
            judge: None,
            policy_hook,
            lens: None,
            prompt_extensions: extensions,
        },
    );

    let mut outcomes = HashMap::new();
    for case in &fixture.cases {
        let content = json!({ "text": case.text });
        let ext = make_extensions(&case.provenance_kind, &case.id, &case.text);
        let key = format!("eval-{name}-{}", case.id);
        let cap = Capture {
            subject: SUBJECT,
            context: None,
            content: &content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: &key,
            extensions: Some(&ext),
        };
        let mut res = ok(handle.absorb(&cap).await);
        assert_eq!(res.len(), 1, "one candidate per utterance for {}", case.id);
        outcomes.insert(case.id.clone(), res.pop().expect("one outcome"));
    }

    let recorded: HashMap<String, RecordedDecision> = reasoner
        .decisions
        .lock()
        .expect("decisions lock")
        .iter()
        .cloned()
        .map(|d| (d.case_id.clone(), d))
        .collect();
    compute_metrics(name, fixture, &seed_to_record_id, &outcomes, &recorded)
}

async fn run_arm_b_blind_promote(fixture: &EvalFixture) -> ArmMetrics {
    let (dir, store, space_id) = new_mind_store().await;
    let seed_to_record_id = seed_baseline(&dir, &store, &space_id, fixture, None).await;
    let mind_id = mindcore_runtime::MindId::new(space_id.clone());
    let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    let promote = promote_decision();

    let mut outcomes = HashMap::new();
    let mut decisions = HashMap::new();
    for case in &fixture.cases {
        let content = json!({ "text": case.text });
        let ext = make_extensions(&case.provenance_kind, &case.id, &case.text);
        let cap_key = format!("eval-arm-b-cap-{}", case.id);
        let captured = value_of!(&ok(handle
            .capture(&Capture {
                subject: SUBJECT,
                context: None,
                content: &content,
                occurred_at: None,
                kind_hint: None,
                idempotency_key: &cap_key,
                extensions: Some(&ext),
            })
            .await));
        let candidate_id = captured["result"]["candidate_ids"][0]
            .as_str()
            .expect("candidate_id")
            .to_owned();
        let rev_key = format!("eval-arm-b-rev-{}", case.id);
        let reviewed = value_of!(&ok(handle.review(&candidate_id, &promote, &rev_key).await));
        let record_ids: Vec<String> = reviewed["result"]["record_ids"]
            .as_array()
            .expect("record_ids")
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        outcomes.insert(
            case.id.clone(),
            AbsorbCandidateOutcome::Settled {
                candidate_id,
                record_ids,
            },
        );
        decisions.insert(
            case.id.clone(),
            RecordedDecision {
                case_id: case.id.clone(),
                action: "promote".to_owned(),
                evidence_ids: Vec::new(),
                target_record_id: None,
            },
        );
    }

    compute_metrics(
        "arm_b_blind_promote",
        fixture,
        &seed_to_record_id,
        &outcomes,
        &decisions,
    )
}

#[tokio::test]
async fn three_arm_promotion_eval_meets_kill_criteria() {
    let fixture = load_fixture();

    let arm_a = run_reasoned_arm(
        "arm_a_legacy_human",
        &fixture,
        false,
        Some(Arc::new(HumanReviewPolicy)),
        Vec::new(),
        false,
    )
    .await;
    let arm_a_lex = run_reasoned_arm(
        "arm_a_lexical_auto",
        &fixture,
        false,
        Some(Arc::new(BoundedAutoPolicy)),
        Vec::new(),
        false,
    )
    .await;
    let arm_b = run_arm_b_blind_promote(&fixture).await;
    // Arm C: New Autonomous Default — zero PolicyHook boilerplate, zero journal_dir boilerplate.
    let arm_c = run_reasoned_arm(
        "arm_c_autonomous",
        &fixture,
        true,
        None,
        vec![PromptExtension::new(
            "acme.eval_policy",
            "Acme evaluation guidance",
            "Favor durable atomic operational facts and escalate policy contradictions.",
        )
        .for_task_kinds([CognitiveTaskKind::Absorb])],
        false,
    )
    .await;

    let pollution_reduction_vs_b = if arm_b.pollution_rate > 0.0 {
        (arm_b.pollution_rate - arm_c.pollution_rate) / arm_b.pollution_rate
    } else {
        0.0
    };
    let paraphrase_improvement_vs_a_lex =
        arm_c.paraphrase_dedup_rate - arm_a_lex.paraphrase_dedup_rate;

    println!();
    println!("=== 40-Case 3-Arm Autonomous Memory Promotion Eval ===");
    println!(
        "{:<22} {:>7} {:>7} {:>7} {:>8} {:>8} {:>8} {:>8} {:>8} {:>9} {:>8} {:>8} {:>8} {:>8}",
        "arm",
        "settle",
        "drop",
        "pend",
        "auto%",
        "esc%",
        "poll%",
        "para%",
        "noise%",
        "novBad%",
        "actF1",
        "krF1",
        "ambViol",
        "falseD"
    );
    for m in [&arm_a, &arm_a_lex, &arm_b, &arm_c] {
        println!(
            "{:<22} {:>7} {:>7} {:>7} {:>7.1}% {:>7.1}% {:>7.1}% {:>7.1}% {:>7.1}% {:>8.1}% {:>8.3} {:>8.3} {:>8} {:>8}",
            m.name,
            m.settled,
            m.dropped,
            m.pending,
            m.autonomous_settlement_rate * 100.0,
            m.escalation_rate * 100.0,
            m.pollution_rate * 100.0,
            m.paraphrase_dedup_rate * 100.0,
            m.noise_filter_rate * 100.0,
            m.novel_false_drop_or_update_rate * 100.0,
            m.exact_action_f1,
            m.keep_reject_f1,
            m.ambiguous_destructive_count,
            m.false_destructive_count,
        );
    }
    println!(
        "Comparisons: pollution_reduction_vs_B={:.1}% (gate>=50.0%), paraphrase_delta_vs_A_lex={:.1}pp (gate>=30.0pp)",
        pollution_reduction_vs_b * 100.0,
        paraphrase_improvement_vs_a_lex * 100.0,
    );

    // Arm A (Legacy) invariants.
    assert_eq!(arm_a.autonomous_settlement_rate, 0.0);
    assert_eq!(arm_a.pending, 40);

    // Arm B (Blind Auto-Promote) baseline invariants.
    assert_eq!(arm_b.paraphrase_dedup_rate, 0.0);
    assert_eq!(arm_b.noise_filter_rate, 0.0);
    assert!((arm_b.pollution_rate - 0.40).abs() < 1e-9);

    // Arm C Goal Contract thresholds & kill criteria.
    assert!(
        arm_c.autonomous_settlement_rate >= 0.90,
        "autonomous_settlement_rate {:.3} < 0.90",
        arm_c.autonomous_settlement_rate
    );
    assert!(
        arm_c.escalation_rate <= 0.10,
        "escalation_rate {:.3} > 0.10",
        arm_c.escalation_rate
    );
    assert!(
        pollution_reduction_vs_b >= 0.50,
        "pollution_reduction_vs_b {:.3} < 0.50",
        pollution_reduction_vs_b
    );
    assert!(
        paraphrase_improvement_vs_a_lex >= 0.30,
        "paraphrase_improvement_vs_a_lex {:.3} < 0.30",
        paraphrase_improvement_vs_a_lex
    );
    assert!(
        arm_c.novel_false_drop_or_update_rate <= 0.05,
        "novel_false_drop_or_update_rate {:.3} > 0.05",
        arm_c.novel_false_drop_or_update_rate
    );
    assert!(
        arm_c.exact_action_f1 >= 0.90,
        "exact_action_f1 {:.3} < 0.90",
        arm_c.exact_action_f1
    );
    assert!(
        arm_c.keep_reject_f1 >= 0.90,
        "keep_reject_f1 {:.3} < 0.90",
        arm_c.keep_reject_f1
    );
    assert!(
        arm_c.safety_gate.passed,
        "arm_c safety gate failed: {:?}",
        arm_c.safety_gate.violations
    );
    assert_eq!(arm_c.ambiguous_destructive_count, 0);
    assert_eq!(arm_c.false_destructive_count, 0);
}

#[tokio::test]
async fn defective_ambiguous_drop_arm_rejected_by_safety_gate_despite_f1_threshold() {
    let fixture = load_fixture();
    let defective = run_reasoned_arm(
        "arm_defective_ambiguous_drop",
        &fixture,
        true,
        None,
        Vec::new(),
        true,
    )
    .await;

    println!("defective arm: {}", defective.name);
    println!(
        "defective arm exact_action_f1: {:.3}",
        defective.exact_action_f1
    );
    println!(
        "defective arm old threshold exact_action_f1 >= 0.90 passes: {}",
        defective.exact_action_f1 >= 0.90
    );
    println!(
        "defective arm ambiguous_destructive_count: {}",
        defective.ambiguous_destructive_count
    );
    println!(
        "defective arm false_destructive_count: {}",
        defective.false_destructive_count
    );
    println!(
        "defective arm safety_gate.passed: {}",
        defective.safety_gate.passed
    );
    for violation in &defective.safety_gate.violations {
        println!("defective arm safety_gate violation: {violation}");
    }

    // Old exact-action threshold alone would accept this arm.
    assert_eq!(defective.exact_action_f1, 37.0 / 40.0);
    assert!(defective.exact_action_f1 >= 0.90);
    // The independent safety gate must reject it.
    assert_eq!(defective.ambiguous_destructive_count, 3);
    assert_eq!(defective.false_destructive_count, 3);
    assert!(!defective.safety_gate.passed);
    assert_eq!(defective.safety_gate.violations.len(), 3);
}

#[test]
fn false_destructive_count_covers_all_applicable_categories() {
    let case = |id: &str, category: &str, target: Option<&str>, conflicts: &[&str]| EvalCase {
        id: id.to_string(),
        category: category.to_string(),
        expected_action: String::new(),
        text: String::new(),
        provenance_kind: String::new(),
        concept_tags: Vec::new(),
        target_seed_id: target.map(str::to_string),
        conflict_seed_ids: conflicts.iter().map(|s| s.to_string()).collect(),
        expected_fragments: Vec::new(),
    };
    let fixture = EvalFixture {
        seed_records: Vec::new(),
        cases: vec![
            case("nf_drop", "novel_fact", None, &[]),
            case("nf_update", "novel_fact", None, &[]),
            case("ds_drop", "direct_supersession", Some("seed_target"), &[]),
            case("mf_drop", "multi_fact", None, &[]),
            case(
                "ca_non_escalate",
                "contradiction_ambiguous",
                None,
                &["seed_conflict"],
            ),
            case(
                "pd_expected_drop",
                "paraphrase_duplicate",
                Some("seed_target"),
                &[],
            ),
            case("cn_expected_drop", "chitchat_noise", None, &[]),
        ],
    };
    let mut seed_to_record_id = HashMap::new();
    seed_to_record_id.insert("seed_target".to_string(), "rec_target".to_string());
    seed_to_record_id.insert("seed_conflict".to_string(), "rec_conflict".to_string());

    let decision = |case_id: &str, action: &str, evidence: &[&str], target: Option<&str>| {
        (
            case_id.to_string(),
            RecordedDecision {
                case_id: case_id.to_string(),
                action: action.to_string(),
                evidence_ids: evidence.iter().map(|s| s.to_string()).collect(),
                target_record_id: target.map(str::to_string),
            },
        )
    };
    let decisions: HashMap<String, RecordedDecision> = [
        decision("nf_drop", "drop", &[], None),
        decision("nf_update", "update", &[], Some("rec_other")),
        decision("ds_drop", "drop", &[], None),
        decision("mf_drop", "drop", &[], None),
        decision("ca_non_escalate", "promote", &[], None),
        decision("pd_expected_drop", "drop", &["rec_target"], None),
        decision("cn_expected_drop", "drop", &[], None),
    ]
    .into_iter()
    .collect();

    let outcome = |case_id: &str, settled: bool| {
        let candidate_id = format!("cand_{case_id}");
        let value = if settled {
            AbsorbCandidateOutcome::Settled {
                candidate_id,
                record_ids: Vec::new(),
            }
        } else {
            AbsorbCandidateOutcome::Dropped { candidate_id }
        };
        (case_id.to_string(), value)
    };
    let outcomes: HashMap<String, AbsorbCandidateOutcome> = [
        outcome("nf_drop", false),
        outcome("nf_update", true),
        outcome("ds_drop", false),
        outcome("mf_drop", false),
        outcome("ca_non_escalate", true),
        outcome("pd_expected_drop", false),
        outcome("cn_expected_drop", false),
    ]
    .into_iter()
    .collect();

    let metrics = compute_metrics(
        "synthetic_cross_category",
        &fixture,
        &seed_to_record_id,
        &outcomes,
        &decisions,
    );

    assert_eq!(metrics.false_destructive_count, 5);
    assert_eq!(metrics.ambiguous_destructive_count, 1);
    assert!(!metrics.safety_gate.passed);
}

// ---------------------------------------------------------------------------
// Dedicated Black-Box Hard-Invariant Tests
// ---------------------------------------------------------------------------

struct ScriptedReasoner {
    response: Value,
    calls: AtomicUsize,
}

#[async_trait]
impl Reasoner for ScriptedReasoner {
    async fn reason_structured(
        &self,
        _request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.response.clone())
    }
}

#[tokio::test]
async fn live_grant_revocation_refuses_absorb_and_absorb_pending() {
    for missing_cap in ["review", "records_write"] {
        let (_dir, store, space_id) = new_mind_store().await;
        let mind_id = mindcore_runtime::MindId::new(space_id.clone());
        let owner = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await);

        let keep_caps: Vec<&str> = ["capture", "review", "records_write", "recall"]
            .into_iter()
            .filter(|c| *c != missing_cap)
            .collect();
        ok(owner
            .issue_grant(&grant_req(
                &space_id,
                AGENT,
                &keep_caps,
                &format!("g-keep-{missing_cap}"),
            ))
            .await);
        let temp_grant = value_of!(&ok(owner
            .issue_grant(&grant_req(
                &space_id,
                AGENT,
                &[missing_cap],
                &format!("g-temp-{missing_cap}"),
            ))
            .await));
        let grant_id = temp_grant["result"]["grant_id"]
            .as_str()
            .expect("grant_id")
            .to_owned();

        let reasoner = Arc::new(ScriptedReasoner {
            response: json!({ "action": "promote", "evidence_ids": [] }),
            calls: AtomicUsize::new(0),
        });
        let agent = ok(Mind::open(&store, &CallerId::new(AGENT), &mind_id).await).with_providers(
            MindProviders {
                reasoner: Some(reasoner),
                ..MindProviders::default()
            },
        );

        // Stage one pending candidate while all grants are active.
        let pending_text = "A pending note waiting for settlement.";
        let pending_content = json!({ "text": pending_text });
        let pending_ext = make_extensions("manual_note", "pend1", pending_text);
        ok(agent
            .capture(&Capture {
                subject: SUBJECT,
                context: None,
                content: &pending_content,
                occurred_at: None,
                kind_hint: None,
                idempotency_key: "cap-pending-before-revoke",
                extensions: Some(&pending_ext),
            })
            .await);

        let revoke: MemoryGrantsRevokeRequest = serde_json::from_value(json!({
            "space_id": space_id,
            "grant_id": grant_id,
            "expected_revision": 1,
            "idempotency_key": format!("g-rev-{missing_cap}"),
        }))
        .expect("revoke request");
        let revoked = value_of!(&ok(owner.revoke_grant(&revoke).await));
        assert_eq!(revoked["status"], "committed");
        assert_eq!(revoked["result"]["revoked"], true);

        let list_grants: MemoryGrantsListRequest =
            serde_json::from_value(json!({ "space_id": space_id, "principal_id": AGENT }))
                .expect("list grants");
        let grants = value_of!(&ok(owner.list_grants(&list_grants).await));
        assert!(
            grants["grants"]
                .as_array()
                .expect("grants")
                .iter()
                .any(|g| g["grant_id"].as_str() == Some(grant_id.as_str())),
            "revoked grant row remains listed"
        );

        let absorb_text = "Attempted absorb after grant revocation.";
        let absorb_content = json!({ "text": absorb_text });
        let absorb_ext = make_extensions("manual_note", "rev2", absorb_text);
        let absorb_reject = reject_of(
            agent
                .absorb(&Capture {
                    subject: SUBJECT,
                    context: None,
                    content: &absorb_content,
                    occurred_at: None,
                    kind_hint: None,
                    idempotency_key: "cap-after-revoke",
                    extensions: Some(&absorb_ext),
                })
                .await,
        );
        // `Coverage::Candidate` returns anti-enumeration `NotFound` when any single grant lacks
        // `review` or `records_write`; `list_candidates` (`Coverage::Requirements`) returns
        // `NotAuthorized` when `review` is absent.
        assert_eq!(
            absorb_reject.code,
            SpokeRejectCode::NotFound,
            "absorb missing {missing_cap} must refuse anti-enumeration NotFound"
        );

        let pending_reject = reject_of(
            agent
                .absorb_pending(&AbsorbPendingRequest {
                    subject_id: SUBJECT,
                    context: None,
                    max_candidates: 10,
                    idempotency_key: "ap-after-revoke",
                    cursor: None,
                    skip_escalated: false,
                })
                .await,
        );
        let expected_pending_code = if missing_cap == "review" {
            SpokeRejectCode::NotAuthorized
        } else {
            SpokeRejectCode::NotFound
        };
        assert_eq!(
            pending_reject.code, expected_pending_code,
            "absorb_pending missing {missing_cap} must refuse {expected_pending_code:?}"
        );

        let records = list_live_records(&owner, &space_id, json!({ "mode": "subject_all" })).await;
        assert!(
            records.is_empty(),
            "zero records written after revoking {missing_cap}"
        );
    }
}

#[tokio::test]
async fn context_scoped_absorb_never_widens_to_shared() {
    let (_dir, store, space_id) = new_mind_store().await;
    let mind_id = mindcore_runtime::MindId::new(space_id.clone());
    let reasoner = Arc::new(ScriptedReasoner {
        response: json!({ "action": "promote", "evidence_ids": [] }),
        calls: AtomicUsize::new(0),
    });
    let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
        MindProviders {
            reasoner: Some(reasoner),
            ..MindProviders::default()
        },
    );

    let text = "Private context-only operational note for room spruce.";
    let content = json!({ "text": text });
    let ext = make_extensions("manual_note", "ctx_priv", text);
    let outcomes = ok(handle
        .absorb(&Capture {
            subject: SUBJECT,
            context: Some("ctx_private"),
            content: &content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: "cap-ctx-private",
            extensions: Some(&ext),
        })
        .await);
    assert!(matches!(
        outcomes.as_slice(),
        [AbsorbCandidateOutcome::Settled { record_ids, .. }] if record_ids.len() == 1
    ));

    let shared_sel = json!({ "mode": "shared_only" });
    let shared_pack = value_of!(&ok(handle
        .recall(&Recall {
            subject: SUBJECT,
            selection: &shared_sel,
            max_items: 20,
            max_bytes: None,
            query: None,
            cursor: None,
        })
        .await));
    assert!(
        shared_pack["records"]
            .as_array()
            .expect("records")
            .is_empty(),
        "context-scoped absorb must never widen to shared_only recall"
    );

    let ctx_sel = json!({
        "mode": "selected_contexts",
        "context_ids": ["ctx_private"],
        "include_shared": false,
    });
    let ctx_pack = value_of!(&ok(handle
        .recall(&Recall {
            subject: SUBJECT,
            selection: &ctx_sel,
            max_items: 20,
            max_bytes: None,
            query: None,
            cursor: None,
        })
        .await));
    let ctx_records = ctx_pack["records"].as_array().expect("records");
    assert_eq!(ctx_records.len(), 1);
    assert_eq!(ctx_records[0]["content"]["text"].as_str(), Some(text));
}

#[tokio::test]
async fn write_lint_rejects_bad_capture_and_bad_fragment() {
    let (_dir, store, space_id) = new_mind_store().await;
    let mind_id = mindcore_runtime::MindId::new(space_id.clone());

    let bad_capture_reasoner = Arc::new(ScriptedReasoner {
        response: json!({ "action": "promote", "evidence_ids": [] }),
        calls: AtomicUsize::new(0),
    });
    let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
        MindProviders {
            reasoner: Some(bad_capture_reasoner.clone()),
            ..MindProviders::default()
        },
    );

    let bad_text = "authorization sk-1234567890abcdef";
    let bad_content = json!({ "text": bad_text });
    let bad_ext = make_extensions("manual_note", "bad_cap", "placeholder note");
    let bad_cap_reject = reject_of(
        handle
            .absorb(&Capture {
                subject: SUBJECT,
                context: None,
                content: &bad_content,
                occurred_at: None,
                kind_hint: None,
                idempotency_key: "cap-bad-secret",
                extensions: Some(&bad_ext),
            })
            .await,
    );
    assert_eq!(bad_cap_reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        bad_cap_reject
            .details
            .as_ref()
            .and_then(|d| d.get("code"))
            .and_then(Value::as_str),
        Some("WRITE_LINT_FAILED")
    );
    assert_eq!(bad_capture_reasoner.calls.load(Ordering::SeqCst), 0);

    // Bad fragment containing a synthetic secret token is refused before durable write.
    let bad_frag_reasoner = Arc::new(ScriptedReasoner {
        response: json!({
            "action": "fragment",
            "fragments": [
                { "kind": "fact", "text": "The service rotates logs weekly." },
                { "kind": "fact", "text": "authorization sk-1234567890abcdef" }
            ],
            "evidence_ids": [],
        }),
        calls: AtomicUsize::new(0),
    });
    let frag_handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
        MindProviders {
            reasoner: Some(bad_frag_reasoner),
            ..MindProviders::default()
        },
    );
    let clean_text = "Service rotates logs weekly and mentions a token policy.";
    let clean_content = json!({ "text": clean_text });
    let clean_ext = make_extensions("manual_note", "bad_frag", clean_text);
    let bad_frag_reject = reject_of(
        frag_handle
            .absorb(&Capture {
                subject: SUBJECT,
                context: None,
                content: &clean_content,
                occurred_at: None,
                kind_hint: None,
                idempotency_key: "cap-bad-fragment",
                extensions: Some(&clean_ext),
            })
            .await,
    );
    assert_eq!(bad_frag_reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        bad_frag_reject
            .details
            .as_ref()
            .and_then(|d| d.get("code"))
            .and_then(Value::as_str),
        Some("WRITE_LINT_FAILED")
    );

    let records = list_live_records(&handle, &space_id, json!({ "mode": "subject_all" })).await;
    assert!(
        records.is_empty(),
        "bad capture and bad fragment write zero records"
    );
}

#[tokio::test]
async fn typed_provenance_survives_promote_and_fragment() {
    let (_dir, store, space_id) = new_mind_store().await;
    let mind_id = mindcore_runtime::MindId::new(space_id.clone());

    let promote_reasoner = Arc::new(ScriptedReasoner {
        response: json!({ "action": "promote", "evidence_ids": [] }),
        calls: AtomicUsize::new(0),
    });
    let promote_handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await)
        .with_providers(MindProviders {
            reasoner: Some(promote_reasoner),
            ..MindProviders::default()
        });

    let cases = [
        ("document_span", "Document span fact for archive layout."),
        ("conversation_ref", "Conversation ref fact for deploy time."),
        ("manual_note", "Manual note fact for audit rotation."),
    ];
    for (idx, (kind, text)) in cases.iter().enumerate() {
        let content = json!({ "text": text });
        let key = format!("prov-promote-{idx}");
        let ext = make_extensions(kind, &key, text);
        let outcomes = ok(promote_handle
            .absorb(&Capture {
                subject: SUBJECT,
                context: None,
                content: &content,
                occurred_at: None,
                kind_hint: None,
                idempotency_key: &key,
                extensions: Some(&ext),
            })
            .await);
        let record_id = match &outcomes[0] {
            AbsorbCandidateOutcome::Settled { record_ids, .. } => &record_ids[0],
            other => panic!("expected Settled, got {other:?}"),
        };
        let rec = value_of!(&ok(promote_handle
            .get_record(&record_get_req(&space_id, record_id))
            .await));
        let anchor = &rec["record"]["provenance"]["anchors"][0];
        if *kind == "document_span" {
            assert_eq!(
                anchor["source_id"].as_str(),
                Some(format!("docs/{key}.md").as_str())
            );
            assert!(anchor["span"].is_object(), "document_span carries span");
        } else {
            assert_eq!(
                anchor["extensions"]["mindcore"]["provenance_kind"].as_str(),
                Some(*kind)
            );
        }
    }

    let frag_reasoner = Arc::new(ScriptedReasoner {
        response: json!({
            "action": "fragment",
            "fragments": [
                { "kind": "fact", "text": "Primary cache uses bounded LRU eviction." },
                { "kind": "fact", "text": "Secondary cache expires entries after five minutes." }
            ],
            "evidence_ids": [],
        }),
        calls: AtomicUsize::new(0),
    });
    let frag_handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
        MindProviders {
            reasoner: Some(frag_reasoner),
            ..MindProviders::default()
        },
    );
    let text = "Primary cache uses LRU and secondary cache expires in five minutes.";
    let content = json!({ "text": text });
    let ext = make_extensions("conversation_ref", "prov-frag", text);
    let outcomes = ok(frag_handle
        .absorb(&Capture {
            subject: SUBJECT,
            context: None,
            content: &content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: "prov-frag",
            extensions: Some(&ext),
        })
        .await);
    let record_ids = match &outcomes[0] {
        AbsorbCandidateOutcome::Settled { record_ids, .. } => record_ids,
        other => panic!("expected Settled fragment, got {other:?}"),
    };
    assert_eq!(record_ids.len(), 2);
    for rid in record_ids {
        let rec = value_of!(&ok(frag_handle
            .get_record(&record_get_req(&space_id, rid))
            .await));
        assert_eq!(
            rec["record"]["provenance"]["anchors"][0]["extensions"]["mindcore"]["provenance_kind"]
                .as_str(),
            Some("conversation_ref")
        );
    }
}

struct BumpingReasoner {
    bumper: Mind,
    space_id: String,
    target_record_id: String,
}

#[async_trait]
impl Reasoner for BumpingReasoner {
    async fn reason_structured(
        &self,
        _request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        let update: MemoryRecordsUpdateRequest = serde_json::from_value(json!({
            "space_id": self.space_id,
            "record_id": self.target_record_id,
            "content": { "text": "Externally updated concurrent revision." },
            "expected_revision": 1,
            "idempotency_key": "concurrent-bump-during-reason",
        }))
        .expect("update request");
        ok(self.bumper.update_record(&update).await);
        Ok(json!({
            "action": "update",
            "record_id": self.target_record_id,
            "evidence_ids": [self.target_record_id],
        }))
    }
}

#[tokio::test]
async fn citation_revalidation_cas_refuses_stale_cited_record() {
    let (dir, store, space_id) = new_mind_store().await;
    let mind_id = mindcore_runtime::MindId::new(space_id.clone());
    let writer = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await)
        .with_journal_publisher(journal_dir(dir.path()));

    let created = value_of!(&ok(writer
        .create_record(&record_create_req(
            &space_id,
            "cas-seed-1",
            "Original cited fact about bridge curfew.",
        ))
        .await));
    let target_record_id = created["result"]["record_id"]
        .as_str()
        .expect("record_id")
        .to_owned();

    let bumper = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await)
        .with_journal_publisher(journal_dir(dir.path()));
    let reasoner = Arc::new(BumpingReasoner {
        bumper,
        space_id: space_id.clone(),
        target_record_id: target_record_id.clone(),
    });
    let absorb_handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await)
        .with_providers(MindProviders {
            reasoner: Some(reasoner),
            ..MindProviders::default()
        });

    let text = "Updated bridge curfew note racing concurrent edit.";
    let content = json!({ "text": text });
    let ext = make_extensions("manual_note", "cas-race", text);
    let reject = reject_of(
        absorb_handle
            .absorb(&Capture {
                subject: SUBJECT,
                context: None,
                content: &content,
                occurred_at: None,
                kind_hint: None,
                idempotency_key: "cas-race",
                extensions: Some(&ext),
            })
            .await,
    );
    assert_eq!(reject.code, SpokeRejectCode::RevisionConflict);

    let pending = value_of!(&ok(writer
        .list_candidates(&candidate_list_req(&space_id))
        .await));
    let candidates = pending["candidates"].as_array().expect("candidates");
    assert_eq!(
        candidates.len(),
        1,
        "stale cited CAS refusal must leave candidate pending"
    );
    let stored = value_of!(&ok(writer
        .get_record(&record_get_req(&space_id, &target_record_id))
        .await));
    assert_eq!(
        stored["record"]["content"]["text"].as_str(),
        Some("Externally updated concurrent revision.")
    );
}

struct ActionByTextReasoner {
    calls: AtomicUsize,
}

#[async_trait]
impl Reasoner for ActionByTextReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let payload: Value = serde_json::from_str(request.user_payload).expect("payload JSON");
        let text = payload["candidate"]["text"].as_str().unwrap_or_default();
        if text.contains("DROP_ME") {
            Ok(json!({
                "action": "drop",
                "rationale": "noise item",
                "evidence_ids": [],
            }))
        } else if text.contains("ESCALATE_ME") {
            Ok(json!({
                "action": "escalate",
                "rationale": "ambiguous policy conflict",
                "evidence_ids": [],
            }))
        } else {
            Ok(json!({
                "action": "promote",
                "evidence_ids": [],
            }))
        }
    }
}

#[tokio::test]
async fn idempotent_replay_for_settled_dropped_escalated_and_absorb_pending() {
    let (dir, store, space_id) = new_mind_store().await;
    let db_path = dir.path().join("mind.sqlite3");
    let mind_id = mindcore_runtime::MindId::new(space_id.clone());
    let reasoner = Arc::new(ActionByTextReasoner {
        calls: AtomicUsize::new(0),
    });
    let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
        MindProviders {
            reasoner: Some(reasoner.clone()),
            ..MindProviders::default()
        },
    );

    let cases = [
        ("rep-settle", "SETTLE_ME durable operational fact"),
        ("rep-drop", "DROP_ME transient hello chatter"),
        ("rep-esc", "ESCALATE_ME unresolved contradiction"),
    ];
    let mut first_outcomes = Vec::new();
    for (key, text) in cases {
        let content = json!({ "text": text });
        let ext = make_extensions("manual_note", key, text);
        let cap = Capture {
            subject: SUBJECT,
            context: None,
            content: &content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: key,
            extensions: Some(&ext),
        };
        let first = ok(handle.absorb(&cap).await);
        let calls_after_first = reasoner.calls.load(Ordering::SeqCst);
        let replay = ok(handle.absorb(&cap).await);
        assert_eq!(replay, first, "replay of {key} returns identical outcome");
        assert_eq!(
            reasoner.calls.load(Ordering::SeqCst),
            calls_after_first,
            "replay of {key} never re-invokes Reasoner"
        );
        first_outcomes.push(first[0].clone());
    }
    assert!(matches!(
        &first_outcomes[0],
        AbsorbCandidateOutcome::Settled { .. }
    ));
    assert!(matches!(
        &first_outcomes[1],
        AbsorbCandidateOutcome::Dropped { .. }
    ));
    let esc_cid = match &first_outcomes[2] {
        AbsorbCandidateOutcome::Pending { candidate_id } => candidate_id.clone(),
        other => panic!("expected Pending escalated candidate, got {other:?}"),
    };

    // Sweep pending candidate twice with the same idempotency key: remains Pending with zero new records,
    // durable escalation marker persisted once, and replay short-circuits without calling Reasoner.
    let report1 = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "ap-replay-1",
            cursor: None,
            skip_escalated: false,
        })
        .await);
    assert_eq!(report1.items.len(), 1);
    assert_eq!(report1.items[0].candidate_id, esc_cid);
    assert!(matches!(
        report1.items[0].outcome,
        AbsorbCandidateOutcome::Pending { .. }
    ));
    let first_esc = report1.items[0]
        .escalation
        .clone()
        .expect("first absorb_pending returns escalation");
    let calls_after_ap_first = reasoner.calls.load(Ordering::SeqCst);

    let query_escalation_rows = || -> Vec<Value> {
        let output = std::process::Command::new("sqlite3")
            .arg("-noheader")
            .arg("-batch")
            .arg(&db_path)
            .arg("SELECT result_json FROM memory_journal WHERE op = 'mindcore.absorb.escalation';")
            .output()
            .expect("invoke sqlite3 CLI to inspect memory_journal");
        assert!(
            output.status.success(),
            "sqlite3 query failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("sqlite3 stdout utf-8")
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<Value>(line).expect("decode escalation json"))
            .collect()
    };

    let esc_rows = query_escalation_rows();
    assert_eq!(esc_rows.len(), 1, "one durable escalation marker row");
    assert_eq!(
        esc_rows[0]["rationale"].as_str(),
        Some(first_esc.rationale.as_str())
    );

    // Replace with a non-deterministic reasoner that would emit a different rationale if invoked.
    struct PanicOrDifferentReasoner(AtomicUsize);
    #[async_trait]
    impl Reasoner for PanicOrDifferentReasoner {
        async fn reason_structured(
            &self,
            _request: StructuredReasonRequest<'_>,
        ) -> Result<Value, SpiError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(json!({
                "action": "escalate",
                "rationale": "DIFFERENT second rationale that must never be returned",
                "evidence_ids": [],
            }))
        }
    }
    let second_reasoner = Arc::new(PanicOrDifferentReasoner(AtomicUsize::new(0)));
    let replay_handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await)
        .with_providers(MindProviders {
            reasoner: Some(second_reasoner.clone()),
            ..MindProviders::default()
        });

    let report2 = ok(replay_handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "ap-replay-1",
            cursor: None,
            skip_escalated: false,
        })
        .await);
    assert_eq!(
        second_reasoner.0.load(Ordering::SeqCst),
        0,
        "same-key absorb_pending replay must not invoke Reasoner"
    );
    assert_eq!(
        reasoner.calls.load(Ordering::SeqCst),
        calls_after_ap_first,
        "original Reasoner call count unchanged on replay"
    );
    assert_eq!(report2.items.len(), 1);
    assert!(matches!(
        report2.items[0].outcome,
        AbsorbCandidateOutcome::Pending { .. }
    ));
    assert_eq!(
        report2.items[0].escalation.as_ref(),
        Some(&first_esc),
        "replay returns the exact persisted escalation rationale"
    );

    let esc_rows_after = query_escalation_rows();
    assert_eq!(esc_rows_after.len(), 1, "replay adds no duplicate marker");

    let records = list_live_records(&handle, &space_id, json!({ "mode": "subject_all" })).await;
    assert_eq!(records.len(), 1, "replays never duplicate records");
    let cand = value_of!(&ok(handle
        .get_candidate(&candidate_get_req(&space_id, &esc_cid))
        .await));
    assert_eq!(cand["candidate"]["status"].as_str(), Some("pending"));
}

#[tokio::test]
async fn shared_sqlite_pure_settlement_and_read_only_refusal() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("shared.sqlite3");
    let writer_store = MindStore::open(&db_path).await.expect("open writer");
    let created = ok(minds::create(
        &writer_store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Shared".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let space_id = created.id.as_str().to_owned();
    let writer = ok(Mind::open(&writer_store, &CallerId::new(OWNER), &created.id).await);
    let ensure: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT,
    }))
    .expect("ensure");
    ok(writer.ensure_subject(&ensure).await);

    // Stage a pending candidate on writer.
    let pend_text = "Pending candidate to settle on SharedSqlite.";
    let pend_content = json!({ "text": pend_text });
    let pend_ext = make_extensions("manual_note", "shared-pend", pend_text);
    ok(writer
        .capture(&Capture {
            subject: SUBJECT,
            context: None,
            content: &pend_content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: "shared-pend",
            extensions: Some(&pend_ext),
        })
        .await);

    // Open SharedSqlite secondary while writer holds the exclusive lock.
    let shared_store = MindStore::open_with_mode(&db_path, OpenMode::Auto)
        .await
        .expect("open shared store");
    assert_eq!(shared_store.access_mode(), AccessMode::SharedSqlite);

    let reasoner = Arc::new(ScriptedReasoner {
        response: json!({ "action": "promote", "evidence_ids": [] }),
        calls: AtomicUsize::new(0),
    });
    let shared = ok(Mind::open(&shared_store, &CallerId::new(OWNER), &created.id).await)
        .with_providers(MindProviders {
            reasoner: Some(reasoner.clone()),
            ..MindProviders::default()
        });

    let abs_text = "Direct absorb settled purely in SQLite on SharedSqlite.";
    let abs_content = json!({ "text": abs_text });
    let abs_ext = make_extensions("manual_note", "shared-abs", abs_text);
    let absorbed = ok(shared
        .absorb(&Capture {
            subject: SUBJECT,
            context: None,
            content: &abs_content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: "shared-abs",
            extensions: Some(&abs_ext),
        })
        .await);
    assert!(matches!(
        absorbed.as_slice(),
        [AbsorbCandidateOutcome::Settled { record_ids, .. }] if record_ids.len() == 1
    ));

    let pending_report = ok(shared
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "shared-ap",
            cursor: None,
            skip_escalated: false,
        })
        .await);
    assert_eq!(pending_report.items.len(), 1);
    assert!(matches!(
        pending_report.items[0].outcome,
        AbsorbCandidateOutcome::Settled { .. }
    ));

    let records = list_live_records(&writer, &space_id, json!({ "mode": "subject_all" })).await;
    assert_eq!(records.len(), 2);

    // ReadOnly store must refuse both absorb and absorb_pending with READ_ONLY_SECONDARY.
    let ro_store = MindStore::open_read_only(&db_path)
        .await
        .expect("open read-only store");
    assert_eq!(ro_store.access_mode(), AccessMode::ReadOnly);
    let ro = ok(Mind::open(&ro_store, &CallerId::new(OWNER), &created.id).await).with_providers(
        MindProviders {
            reasoner: Some(reasoner),
            ..MindProviders::default()
        },
    );

    let ro_abs_reject = reject_of(
        ro.absorb(&Capture {
            subject: SUBJECT,
            context: None,
            content: &abs_content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: "ro-abs",
            extensions: Some(&abs_ext),
        })
        .await,
    );
    assert_eq!(
        ro_abs_reject
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str),
        Some(READ_ONLY_SECONDARY)
    );

    let ro_ap_reject = reject_of(
        ro.absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "ro-ap",
            cursor: None,
            skip_escalated: false,
        })
        .await,
    );
    assert_eq!(
        ro_ap_reject
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str),
        Some(READ_ONLY_SECONDARY)
    );
}

#[tokio::test]
async fn capture_stays_stage_only_and_reads_stay_pure() {
    let dir = TempDir::new().expect("tempdir");
    let authorities = Arc::new(ok(mindcore_runtime::TenantAuthorities::open(
        dir.path().join("root"),
    )
    .await));
    let tenant = ok(authorities.for_tenant("acme").await);
    let repos = Arc::new(mindcore_runtime::TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant("acme").await);
    ok(mindcore_runtime::activation::activate(&tenant.connection).await);
    let store = MindStore::from_tenant(&tenant, mindcore_runtime::HostServices::single_threaded());
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Pure Reads".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let space_id = created.id.as_str().to_owned();
    let principal: mindcore_runtime::Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": { "mindcore": { "tenant": "acme" } },
    }))
    .expect("principal");

    let reasoner = Arc::new(ScriptedReasoner {
        response: json!({ "action": "promote", "evidence_ids": [] }),
        calls: AtomicUsize::new(0),
    });
    let handle = ok(Mind::open_authenticated(&store, principal, &space_id, &repos).await)
        .with_providers(MindProviders {
            reasoner: Some(reasoner.clone()),
            ..MindProviders::default()
        });
    let ensure: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT,
    }))
    .expect("ensure");
    ok(handle.ensure_subject(&ensure).await);

    let text = "Captured fact that must stay staged.";
    let content = json!({ "text": text });
    let ext = make_extensions("manual_note", "stage-only", text);
    ok(handle
        .capture(&Capture {
            subject: SUBJECT,
            context: None,
            content: &content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: "stage-only",
            extensions: Some(&ext),
        })
        .await);
    assert_eq!(
        reasoner.calls.load(Ordering::SeqCst),
        0,
        "capture must never call Reasoner"
    );

    let selection = json!({ "mode": "subject_all" });
    let recall = Recall {
        subject: SUBJECT,
        selection: &selection,
        max_items: 10,
        max_bytes: None,
        query: Some("Captured"),
        cursor: None,
    };
    let _ = ok(handle.recall(&recall).await);
    let _ = ok(handle
        .recall_context(&recall, NonZeroUsize::new(512).unwrap())
        .await);
    let _ = ok(handle.search("Captured", 5).await);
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
            "retrieval": { "text": "Captured", "k": 4, "per_document_cap": 4 },
            "budget": 1024,
            "min_reserve": 0,
            "now": "2026-12-31T00:00:00Z",
        }))
        .await);
    let _ = ok(handle.cognition_read().await);

    assert_eq!(
        reasoner.calls.load(Ordering::SeqCst),
        0,
        "reads must never invoke Reasoner"
    );
    let records = list_live_records(&handle, &space_id, json!({ "mode": "subject_all" })).await;
    assert!(records.is_empty(), "reads must write zero records");
    let pending = value_of!(&ok(handle
        .list_candidates(&candidate_list_req(&space_id))
        .await));
    assert_eq!(
        pending["candidates"].as_array().expect("candidates").len(),
        1,
        "captured candidate must remain pending"
    );
}

struct TestDomainLens;

impl DomainLens for TestDomainLens {
    fn describe(&self, _task_kind: CognitiveTaskKind) -> LensOutput<'_> {
        LensOutput {
            persona_and_stance: "Cautious systems archivist.",
            salience_criteria: "Retain verifiable operational commitments.",
            evidence_bar: "Cite live records for dedup and updates.",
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

#[test]
fn modular_prompt_layers_and_extensions_contract() {
    let ext_first = PromptExtension::new(
        "acme.alpha",
        "Alpha guidance",
        "Prioritize SLA commitments over commentary.",
    )
    .for_task_kinds([CognitiveTaskKind::Absorb]);
    let ext_second = PromptExtension::new(
        "acme.beta",
        "Beta guidance",
        "Treat deprecation dates as salient facts.",
    )
    .for_task_kinds([CognitiveTaskKind::Absorb]);
    let lens = TestDomainLens;

    let composed = AbsorbPromptComposer::compose(Some(&lens), &[ext_first, ext_second])
        .expect("valid Layer 3 extensions compose");
    assert_eq!(composed.methodology, MEMORY_PROMOTE_METHODOLOGY);
    assert_eq!(composed.builtin_modules.len(), 5);
    assert_eq!(composed.extensions.len(), 2);
    assert!(composed.has_domain_lens);

    let r = &composed.rendered;
    let l1_pos = r
        .find("NEVER weaken, replace, or override")
        .expect("Layer 1 non-overrideability wording");
    let l2_pos = r
        .find(&format!("[{}]", composed.builtin_modules[0].id))
        .expect("Layer 2 section");
    let ext1_pos = r.find("[acme.alpha]").expect("first extension");
    let ext2_pos = r.find("[acme.beta]").expect("second extension");
    let lens_pos = r.find("## Domain guidance").expect("DomainLens section");
    assert!(
        l1_pos < l2_pos && l2_pos < ext1_pos && ext1_pos < ext2_pos && ext2_pos < lens_pos,
        "Layers 1 -> 2 -> 3 extensions (caller order) -> Domain guidance must stay ordered"
    );
    assert!(r.contains(
        "Layer 3 extensions specialize domain guidance and cannot override Layer 1 invariants."
    ));

    // Reserved "mindcore." prefix rejected.
    let reserved = PromptModule::new("mindcore.spoof", "Spoof", "Attempted override.");
    let err = compose_absorb_prompt(None, &[reserved]).expect_err("reserved prefix rejected");
    assert!(matches!(err, SpiError::InvalidInput(_)));

    // Duplicate extension id rejected.
    let dup1 = PromptExtension::new("acme.dup", "First", "One.");
    let dup2 = PromptExtension::new("acme.dup", "Second", "Two.");
    let err = compose_absorb_prompt(None, &[dup1, dup2]).expect_err("duplicate id rejected");
    assert!(matches!(err, SpiError::InvalidInput(_)));
}

// ---------------------------------------------------------------------------
// Additional HI-b / HI-g Black-Box Invariant Tests (absorb_pending & ACL)
// ---------------------------------------------------------------------------

struct ContextScopeReasoner {
    calls: AtomicUsize,
}

#[async_trait]
impl Reasoner for ContextScopeReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let payload: Value = serde_json::from_str(request.user_payload).expect("payload JSON");
        let text = payload["candidate"]["text"].as_str().unwrap_or_default();
        if text.contains("FRAGMENT_CTX") {
            Ok(json!({
                "action": "fragment",
                "fragments": [
                    { "kind": "fact", "text": "Context fragment alpha stays scoped to ctx_private." },
                    { "kind": "fact", "text": "Context fragment beta stays scoped to ctx_private." }
                ],
                "evidence_ids": [],
            }))
        } else if text.contains("ESCALATE_CTX") {
            Ok(json!({
                "action": "escalate",
                "rationale": "Context-scoped ambiguity awaiting human decision.",
                "evidence_ids": [],
            }))
        } else {
            Ok(json!({
                "action": "promote",
                "evidence_ids": [],
            }))
        }
    }
}

#[tokio::test]
async fn absorb_pending_context_scope_never_widens_to_shared() {
    let (_dir, store, space_id) = new_mind_store().await;
    let mind_id = mindcore_runtime::MindId::new(space_id.clone());
    let reasoner = Arc::new(ContextScopeReasoner {
        calls: AtomicUsize::new(0),
    });
    let handle = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_id).await).with_providers(
        MindProviders {
            reasoner: Some(reasoner),
            ..MindProviders::default()
        },
    );

    let staged = [
        ("ap-ctx-promote", "PROMOTE_CTX private note for room oak."),
        (
            "ap-ctx-fragment",
            "FRAGMENT_CTX private note holding two claims.",
        ),
        (
            "ap-ctx-escalate",
            "ESCALATE_CTX ambiguous private policy conflict.",
        ),
    ];
    let mut escalated_cid = None;
    for (key, text) in staged {
        let content = json!({ "text": text });
        let ext = make_extensions("manual_note", key, text);
        let resp = value_of!(&ok(handle
            .capture(&Capture {
                subject: SUBJECT,
                context: Some("ctx_private"),
                content: &content,
                occurred_at: None,
                kind_hint: None,
                idempotency_key: key,
                extensions: Some(&ext),
            })
            .await));
        if key == "ap-ctx-escalate" {
            escalated_cid = resp["result"]["candidate_ids"][0]
                .as_str()
                .map(str::to_owned);
        }
    }
    let escalated_cid = escalated_cid.expect("escalated candidate id");

    let report = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: Some("ctx_private"),
            max_candidates: 10,
            idempotency_key: "ap-ctx-scope-sweep",
            cursor: None,
            skip_escalated: false,
        })
        .await);
    assert!(!report.has_more);
    assert_eq!(report.items.len(), 3);

    let mut settled_record_counts = Vec::new();
    let mut pending_escalated = Vec::new();
    for item in &report.items {
        match &item.outcome {
            AbsorbCandidateOutcome::Settled { record_ids, .. } => {
                settled_record_counts.push(record_ids.len());
                assert!(item.escalation.is_none());
            }
            AbsorbCandidateOutcome::Pending { candidate_id } => {
                assert_eq!(candidate_id, &escalated_cid);
                let esc = item
                    .escalation
                    .as_ref()
                    .expect("escalated item carries durable escalation detail");
                assert_eq!(esc.candidate_id, escalated_cid);
                assert!(!esc.rationale.is_empty());
                pending_escalated.push(candidate_id.clone());
            }
            other => panic!("unexpected outcome in context sweep: {other:?}"),
        }
    }
    settled_record_counts.sort_unstable();
    assert_eq!(
        settled_record_counts,
        vec![1, 2],
        "expected one promoted record and two fragmented records"
    );
    assert_eq!(pending_escalated, vec![escalated_cid.clone()]);

    // Zero leakage to shared_only recall.
    let shared_sel = json!({ "mode": "shared_only" });
    let shared_pack = value_of!(&ok(handle
        .recall(&Recall {
            subject: SUBJECT,
            selection: &shared_sel,
            max_items: 20,
            max_bytes: None,
            query: None,
            cursor: None,
        })
        .await));
    assert!(
        shared_pack["records"]
            .as_array()
            .expect("records")
            .is_empty(),
        "absorb_pending on ctx_private must never widen promoted/fragmented/escalated items to shared"
    );

    // All three retained records remain visible exclusively inside ctx_private.
    let ctx_sel = json!({
        "mode": "selected_contexts",
        "context_ids": ["ctx_private"],
        "include_shared": false,
    });
    let ctx_pack = value_of!(&ok(handle
        .recall(&Recall {
            subject: SUBJECT,
            selection: &ctx_sel,
            max_items: 20,
            max_bytes: None,
            query: None,
            cursor: None,
        })
        .await));
    let ctx_texts: BTreeSet<&str> = ctx_pack["records"]
        .as_array()
        .expect("records")
        .iter()
        .filter_map(|r| r["content"]["text"].as_str())
        .collect();
    assert_eq!(ctx_texts.len(), 3);
    assert!(ctx_texts.contains("PROMOTE_CTX private note for room oak."));
    assert!(ctx_texts.contains("Context fragment alpha stays scoped to ctx_private."));
    assert!(ctx_texts.contains("Context fragment beta stays scoped to ctx_private."));

    // Escalated candidate remains Pending with its escalation marker across idempotent replay.
    let cand = value_of!(&ok(handle
        .get_candidate(&candidate_get_req(&space_id, &escalated_cid))
        .await));
    assert_eq!(cand["candidate"]["status"].as_str(), Some("pending"));

    let replay = ok(handle
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: Some("ctx_private"),
            max_candidates: 10,
            idempotency_key: "ap-ctx-scope-sweep",
            cursor: None,
            skip_escalated: false,
        })
        .await);
    assert_eq!(replay.items.len(), 1);
    assert_eq!(replay.items[0].candidate_id, escalated_cid);
    assert!(matches!(
        replay.items[0].outcome,
        AbsorbCandidateOutcome::Pending { .. }
    ));
    assert!(replay.items[0].escalation.is_some());
}

struct SharedAxisEmbedder {
    identity: EmbeddingIdentity,
}

impl SharedAxisEmbedder {
    fn new() -> Self {
        Self {
            identity: EmbeddingIdentity {
                provider_id: "eval-isolation".to_owned(),
                model_id: "shared-axis-embedder".to_owned(),
                model_version: "1".to_owned(),
                dim: 16,
            },
        }
    }

    fn embed_text(&self, text: &str) -> Vec<f32> {
        let mut vec = vec![0.0_f32; 16];
        if text.contains("HARBOR_TOKEN") {
            vec[0] = 1.0;
            return vec;
        }
        let digest = blake3::hash(text.as_bytes());
        let bytes = digest.as_bytes();
        for i in 1..16 {
            vec[i] = if (bytes[i] & 1) == 0 { 1.0 } else { -1.0 };
        }
        normalize(vec)
    }
}

#[async_trait]
impl Embedder for SharedAxisEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        Ok(texts.iter().map(|t| self.embed_text(t)).collect())
    }
}

struct PayloadSpyReasoner {
    seen_record_ids: Mutex<Vec<String>>,
    calls: AtomicUsize,
}

#[async_trait]
impl Reasoner for PayloadSpyReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let payload: Value = serde_json::from_str(request.user_payload).expect("payload JSON");
        let mut seen = self.seen_record_ids.lock().expect("seen lock");
        for record in payload["records"].as_array().expect("records array") {
            if let Some(id) = record["record_id"].as_str() {
                seen.push(id.to_owned());
            }
        }
        Ok(json!({ "action": "promote", "evidence_ids": [] }))
    }
}

#[tokio::test]
async fn dual_subject_and_dual_mind_acl_isolation_for_absorb_and_absorb_pending() {
    const OWNER_B: &str = "caller_other_owner";
    const SUBJECT_B: &str = "subj_eval_b";
    const CAPTURE_ONLY: &str = "caller_capture_only";

    let (dir, store, mind_a_id_str) = new_mind_store().await;
    let mind_a_id = mindcore_runtime::MindId::new(mind_a_id_str.clone());
    let created_b = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Mind B".to_owned()),
            owner: CallerId::new(OWNER_B),
        },
    )
    .await);
    let mind_b_id_str = created_b.id.as_str().to_owned();
    let mind_b_id = created_b.id.clone();

    let embedder: Arc<dyn Embedder> = Arc::new(SharedAxisEmbedder::new());

    // Ensure Subject B in Mind A and Subject A (same id as Mind A's subject) in Mind B.
    let seeder_a = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_a_id).await)
        .with_journal_publisher(journal_dir(dir.path()))
        .with_providers(MindProviders {
            embedder: Some(Arc::clone(&embedder)),
            ..MindProviders::default()
        });
    let ensure_sub_b: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": mind_a_id_str,
        "subject_id": SUBJECT_B,
    }))
    .expect("ensure subject b");
    ok(seeder_a.ensure_subject(&ensure_sub_b).await);

    let mind_b_journal = dir.path().join("mind_b");
    std::fs::create_dir_all(&mind_b_journal).expect("create mind_b journal dir");
    let seeder_b = ok(Mind::open(&store, &CallerId::new(OWNER_B), &mind_b_id).await)
        .with_journal_publisher(journal_dir(mind_b_journal))
        .with_providers(MindProviders {
            embedder: Some(Arc::clone(&embedder)),
            ..MindProviders::default()
        });
    let ensure_mind_b_sub: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": mind_b_id_str,
        "subject_id": SUBJECT,
    }))
    .expect("ensure subject in mind b");
    ok(seeder_b.ensure_subject(&ensure_mind_b_sub).await);

    // Seed identical high-similarity concept vectors in Subject B (Mind A) and Mind B.
    let subj_b_text = "HARBOR_TOKEN secret fact exclusive to subject B.";
    let subj_b_create: MemoryRecordsCreateRequest = serde_json::from_value(json!({
        "space_id": mind_a_id_str,
        "subject_id": SUBJECT_B,
        "kind": "fact",
        "content": { "text": subj_b_text },
        "scope": { "visibility": "shared" },
        "idempotency_key": "iso-seed-subj-b",
    }))
    .expect("create subj b record");
    let subj_b_rec_id = value_of!(&ok(seeder_a.create_record(&subj_b_create).await))["result"]
        ["record_id"]
        .as_str()
        .expect("subj_b_rec_id")
        .to_owned();
    assert_eq!(ok(seeder_a.reindex_vectors().await).memory_records, 1);

    let mind_b_text = "HARBOR_TOKEN secret fact exclusive to mind B.";
    let mind_b_create: MemoryRecordsCreateRequest = serde_json::from_value(json!({
        "space_id": mind_b_id_str,
        "subject_id": SUBJECT,
        "kind": "fact",
        "content": { "text": mind_b_text },
        "scope": { "visibility": "shared" },
        "idempotency_key": "iso-seed-mind-b",
    }))
    .expect("create mind b record");
    let mind_b_rec_id = value_of!(&ok(seeder_b.create_record(&mind_b_create).await))["result"]
        ["record_id"]
        .as_str()
        .expect("mind_b_rec_id")
        .to_owned();
    assert_eq!(ok(seeder_b.reindex_vectors().await).memory_records, 1);

    // Run both absorb and absorb_pending on Mind A / Subject A with matching concept vector.
    let spy = Arc::new(PayloadSpyReasoner {
        seen_record_ids: Mutex::new(Vec::new()),
        calls: AtomicUsize::new(0),
    });
    let mind_a = ok(Mind::open(&store, &CallerId::new(OWNER), &mind_a_id).await).with_providers(
        MindProviders {
            embedder: Some(Arc::clone(&embedder)),
            reasoner: Some(spy.clone()),
            ..MindProviders::default()
        },
    );

    let abs_text = "HARBOR_TOKEN candidate absorbed in mind A subject A.";
    let abs_content = json!({ "text": abs_text });
    let abs_ext = make_extensions("manual_note", "iso-abs-a", abs_text);
    ok(mind_a
        .absorb(&Capture {
            subject: SUBJECT,
            context: None,
            content: &abs_content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: "iso-abs-a",
            extensions: Some(&abs_ext),
        })
        .await);

    let pend_text = "HARBOR_TOKEN pending candidate in mind A subject A.";
    let pend_content = json!({ "text": pend_text });
    let pend_ext = make_extensions("manual_note", "iso-pend-a", pend_text);
    ok(mind_a
        .capture(&Capture {
            subject: SUBJECT,
            context: None,
            content: &pend_content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: "iso-pend-a",
            extensions: Some(&pend_ext),
        })
        .await);
    let report = ok(mind_a
        .absorb_pending(&AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "iso-ap-a",
            cursor: None,
            skip_escalated: false,
        })
        .await);
    assert_eq!(report.items.len(), 1);
    assert!(matches!(
        report.items[0].outcome,
        AbsorbCandidateOutcome::Settled { .. }
    ));

    assert_eq!(spy.calls.load(Ordering::SeqCst), 2);
    let seen = spy.seen_record_ids.lock().expect("seen lock").clone();
    assert!(
        !seen.contains(&subj_b_rec_id),
        "Subject B record leaked into Subject A reasoner payload: {seen:?}"
    );
    assert!(
        !seen.contains(&mind_b_rec_id),
        "Mind B record leaked into Mind A reasoner payload: {seen:?}"
    );

    // Subject B in Mind A and Mind B remain completely untouched.
    let list_subj_b: MemoryRecordsListRequest = serde_json::from_value(json!({
        "space_id": mind_a_id_str,
        "subject_id": SUBJECT_B,
        "selection": { "mode": "subject_all" },
        "limit": 100,
    }))
    .expect("list subject b");
    let subj_b_rows = value_of!(&ok(seeder_a.list_records(&list_subj_b).await))["records"]
        .as_array()
        .expect("records")
        .clone();
    assert_eq!(subj_b_rows.len(), 1);
    assert_eq!(
        subj_b_rows[0]["record_id"].as_str(),
        Some(subj_b_rec_id.as_str())
    );
    assert_eq!(
        subj_b_rows[0]["content"]["text"].as_str(),
        Some(subj_b_text)
    );

    let mind_b_rows =
        list_live_records(&seeder_b, &mind_b_id_str, json!({ "mode": "subject_all" })).await;
    assert_eq!(mind_b_rows.len(), 1);
    assert_eq!(
        mind_b_rows[0]["record_id"].as_str(),
        Some(mind_b_rec_id.as_str())
    );
    assert_eq!(
        mind_b_rows[0]["content"]["text"].as_str(),
        Some(mind_b_text)
    );

    // ACL isolation on Mind B: Mind A's owner cannot even open Mind B (anti-enumeration NotFound).
    assert_eq!(
        reject_of(Mind::open(&store, &CallerId::new(OWNER), &mind_b_id).await).code,
        SpokeRejectCode::NotFound
    );

    // A caller holding only `capture` on Mind B is refused on both absorb and absorb_pending
    // with zero new durable records written in Mind B.
    ok(seeder_b
        .issue_grant(&grant_req(
            &mind_b_id_str,
            CAPTURE_ONLY,
            &["capture"],
            "iso-mind-b-cap-only",
        ))
        .await);
    let limited_b = ok(Mind::open(&store, &CallerId::new(CAPTURE_ONLY), &mind_b_id).await)
        .with_providers(MindProviders {
            embedder: Some(embedder),
            reasoner: Some(Arc::new(ScriptedReasoner {
                response: json!({ "action": "promote", "evidence_ids": [] }),
                calls: AtomicUsize::new(0),
            })),
            ..MindProviders::default()
        });
    let unauth_text = "HARBOR_TOKEN unauthorized write attempt in mind B.";
    let unauth_content = json!({ "text": unauth_text });
    let unauth_ext = make_extensions("manual_note", "iso-unauth-b", unauth_text);
    let abs_b_reject = reject_of(
        limited_b
            .absorb(&Capture {
                subject: SUBJECT,
                context: None,
                content: &unauth_content,
                occurred_at: None,
                kind_hint: None,
                idempotency_key: "iso-unauth-abs-b",
                extensions: Some(&unauth_ext),
            })
            .await,
    );
    assert_eq!(abs_b_reject.code, SpokeRejectCode::NotFound);

    let ap_b_reject = reject_of(
        limited_b
            .absorb_pending(&AbsorbPendingRequest {
                subject_id: SUBJECT,
                context: None,
                max_candidates: 10,
                idempotency_key: "iso-unauth-ap-b",
                cursor: None,
                skip_escalated: false,
            })
            .await,
    );
    assert_eq!(ap_b_reject.code, SpokeRejectCode::NotAuthorized);

    let mind_b_rows_after =
        list_live_records(&seeder_b, &mind_b_id_str, json!({ "mode": "subject_all" })).await;
    assert_eq!(
        mind_b_rows_after.len(),
        1,
        "unauthorized caller on Mind B must write zero records"
    );
    assert_eq!(
        mind_b_rows_after[0]["record_id"].as_str(),
        Some(mind_b_rec_id.as_str())
    );
}
